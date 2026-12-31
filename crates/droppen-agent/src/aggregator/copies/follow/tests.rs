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
use crate::aggregator::live::{Outbox, Subscription};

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

impl TaskOpts {
    fn fresh() -> Self {
        Self {
            retired: Vec::new(),
            start: Start::Fresh { floor: None },
            pages: dummy_pages(),
        }
    }

    fn with_floor(floor: Floor) -> Self {
        Self {
            start: Start::Fresh { floor: Some(floor) },
            ..Self::fresh()
        }
    }

    fn with_pages(pages: PageSource) -> Self {
        Self { pages, ..Self::fresh() }
    }

    fn resume(head: SignedHead, state: String, head_key: [u8; 32], retired: Vec<[u8; 32]>) -> Self {
        Self {
            retired,
            start: Start::Resume { head, state, head_key },
            pages: dummy_pages(),
        }
    }

    fn into_task(self, want: Want, machine_key: [u8; 32], link: Arc<Link>, tx: mpsc::UnboundedSender<Report>, live: Arc<LiveCopies>) -> Task {
        Task {
            want,
            machine_key,
            retired: self.retired,
            keys: Keys(vec![(0, MK)]),
            start: self.start,
            link,
            pages: self.pages,
            tx,
            live,
        }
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
    Missing([u8; 32], StreamId),
    Failed([u8; 32], StreamId, String, bool),
    TooLarge([u8; 32], StreamId),
    Fresh([u8; 32], StreamId, u64, u64, Option<u64>),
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
        Update::Missing { want } => ObservedUpdate::Missing(signer, want.stream),
        Update::Failed { want, error, unauthorized } => ObservedUpdate::Failed(signer, want.stream, error, unauthorized),
        Update::TooLarge { want } => ObservedUpdate::TooLarge(signer, want.stream),
        Update::Fresh { want, head, at_ms } => ObservedUpdate::Fresh(signer, want.stream, head.head.next_seq, head.head.time_ms, at_ms),
    }
}

fn feed_state(items: Value) -> Value {
    let end = items.as_array().map_or(0, Vec::len);
    json!({"started": end > 0, "start": 0, "end": end, "items": items, "base": null, "before": null, "fp": null, "prefixFp": null})
}

fn state_update(signer: [u8; 32], stream: StreamId, seq: u64, time_ms: u64, state: Value) -> ObservedUpdate {
    ObservedUpdate::State {
        signer,
        stream,
        head_seq: Some(seq),
        head_time_ms: Some(time_ms),
        head_key: Some(signer),
        at_ms: Some(time_ms),
        state,
        index_rows: None,
    }
}

fn failed_update(signer: [u8; 32], stream: StreamId, error: &str, unauthorized: bool) -> ObservedUpdate {
    ObservedUpdate::Failed(signer, stream, error.into(), unauthorized)
}

fn assert_missing_frame(frame: &Value) {
    assert_eq!((frame["t"].as_str(), frame["s"].as_u64()), (Some("missing"), Some(1)));
}

fn assert_failed_matching(updates: &[ObservedUpdate], signer: [u8; 32], stream: StreamId, check: impl FnOnce(&str)) {
    assert_eq!(updates.len(), 1);
    match &updates[0] {
        ObservedUpdate::Failed(got_signer, got_stream, error, unauthorized) => {
            assert_eq!((*got_signer, *got_stream, *unauthorized), (signer, stream, false));
            check(error);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

fn drain_updates(rx: &mut mpsc::UnboundedReceiver<Report>) -> Vec<ObservedUpdate> {
    let mut out = Vec::new();
    while let Ok(report) = rx.try_recv() {
        out.push(observe(report));
    }
    out
}

fn drain_gateway(rx: &mut mpsc::Receiver<String>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(raw) = rx.try_recv() {
        out.push(serde_json::from_str(&raw).expect("gateway frame json"));
    }
    out
}

async fn yield_loop() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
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
    fn spawn(fail_outbound: bool) -> (Arc<Link>, Self) {
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let link = Link::spawn(
            ChannelSink {
                tx: out_tx,
                fail: fail_outbound,
            },
            ChannelStream { rx: in_rx },
            "/v1/client",
        );
        (
            Arc::new(link),
            Self {
                inbound: Some(in_tx),
                outbound: out_rx,
            },
        )
    }

    fn new() -> (Arc<Link>, Self) {
        Self::spawn(false)
    }

    async fn with_closed_outbound() -> (Arc<Link>, Self) {
        let (link, hub) = Self::spawn(true);
        while link.send(Frame::Ping { nonce: 0 }).is_ok() {
            tokio::task::yield_now().await;
        }
        (link, hub)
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
            .expect("hub open")
            .send(Message::Binary(encoded.into()))
            .expect("send frame");
    }

    fn send_control(&self, value: Value) {
        self.inbound
            .as_ref()
            .expect("hub open")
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

    async fn collect_unsubs(&mut self) -> Vec<u32> {
        let mut unsubs = Vec::new();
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

/// Spawned `follow_stream` test rig with a gateway subscription and in-memory hub link.
struct Rig {
    want: Want,
    machine_key: [u8; 32],
    live: Arc<LiveCopies>,
    out: Arc<Outbox>,
    _gw: Subscription,
    gw_rx: mpsc::Receiver<String>,
    link: Arc<Link>,
    hub: FakeHub,
    rx: mpsc::UnboundedReceiver<Report>,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
    ch: u32,
    from_seq: u64,
}

impl Rig {
    async fn start(want: Want, machine_key: [u8; 32], opts: TaskOpts) -> Self {
        Self::start_with_live(want, machine_key, opts, make_live(machine_key)).await
    }

    async fn fresh_with_writer(seed: u8, kind: Kind, name: &str) -> (Self, TestWriter) {
        let signer = signing_key(seed);
        let key = signer.verifying_key().to_bytes();
        let want = want_for(kind, name);
        let writer = TestWriter::new(signer, want.stream);
        (Self::start(want, key, TaskOpts::fresh()).await, writer)
    }

    async fn start_with_live(want: Want, machine_key: [u8; 32], opts: TaskOpts, live: Arc<LiveCopies>) -> Self {
        let (out, gw_rx) = Outbox::new(16, 32 * 1024 * 1024);
        let gw = live.subscribe(Key::new(HOST, want.kind, &want.name), 1, &out, None, true).unwrap();
        let (link, mut hub) = FakeHub::new();
        let (tx, rx) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();
        let task = tokio::spawn(follow_stream(
            opts.into_task(want.clone(), machine_key, link.clone(), tx, live.clone()),
            stop.clone(),
        ));
        let (ch, stream, from_seq) = hub.recv_sub().await;
        assert_eq!(stream, want.stream);
        Self {
            want,
            machine_key,
            live,
            out,
            _gw: gw,
            gw_rx,
            link,
            hub,
            rx,
            stop,
            task,
            ch,
            from_seq,
        }
    }

    fn send_recs(&self, records: Vec<SealedRecord>) {
        self.hub.send_frame(Frame::Recs {
            ch: self.ch,
            stream: self.want.stream,
            records,
        });
    }

    fn send_head(&self, head: &SignedHead) {
        self.hub.send_frame(Frame::Head {
            ch: self.ch,
            head: head.encode(),
        });
    }

    fn send_batch(&self, records: Vec<SealedRecord>, head: &SignedHead) {
        self.send_recs(records);
        self.send_head(head);
    }

    fn send_feed(&self, writer: &mut TestWriter, from_index: usize, items: Value, time_ms: u64) {
        let rec = writer.append_feed(from_index, items);
        self.send_batch(vec![rec], &writer.head(time_ms));
    }

    fn send_synced(&self, exists: bool) {
        self.hub.send_synced(self.ch, exists);
    }

    fn send_checkpoint(&self, upto_seq: u64, manifest: &Manifest) {
        self.hub.send_frame(Frame::Checkpoint {
            ch: self.ch,
            stream: self.want.stream,
            upto_seq,
            manifest: manifest.encode(),
        });
    }

    fn send_gone(&self, first_seq: u64) {
        self.hub.send_frame(Frame::Gone {
            ch: self.ch,
            stream: self.want.stream,
            first_seq,
        });
    }

    async fn sync_initial_feed(&mut self, writer: &mut TestWriter, text: &str, time_ms: u64) -> (ObservedUpdate, Value) {
        self.send_feed(writer, 0, json!([{"text": text}]), time_ms);
        self.send_synced(true);
        (self.recv_update().await, self.recv_gateway().await)
    }

    async fn recv_update(&mut self) -> ObservedUpdate {
        tokio::time::timeout(Duration::from_secs(5), self.rx.recv())
            .await
            .expect("timed out waiting for update")
            .map(observe)
            .expect("update channel closed")
    }

    fn drain_updates(&mut self) -> Vec<ObservedUpdate> {
        drain_updates(&mut self.rx)
    }

    async fn recv_gateway(&mut self) -> Value {
        let raw = tokio::time::timeout(Duration::from_secs(5), self.gw_rx.recv())
            .await
            .expect("timed out waiting for gateway frame")
            .expect("gateway outbox closed");
        serde_json::from_str(&raw).expect("gateway frame json")
    }

    fn drain_gateway(&mut self) -> Vec<Value> {
        drain_gateway(&mut self.gw_rx)
    }

    async fn join(&mut self, secs: u64) {
        tokio::time::timeout(Duration::from_secs(secs), &mut self.task).await.unwrap().unwrap();
    }

    async fn stop_and_verify_clean(mut self) {
        self.stop.cancel();
        self.join(5).await;
        assert_eq!(self.drain_updates(), vec![]);
        assert_eq!(self.hub.collect_unsubs().await, vec![self.ch]);
        self.hub.assert_channel_released(&self.link, self.ch).await;
    }

    async fn finish_and_verify_unsub(mut self) -> Vec<ObservedUpdate> {
        self.join(10).await;
        let updates = self.drain_updates();
        assert_eq!(self.hub.collect_unsubs().await, vec![self.ch]);
        self.hub.assert_channel_released(&self.link, self.ch).await;
        updates
    }

    fn state_update(&self, seq: u64, time_ms: u64, state: Value) -> ObservedUpdate {
        state_update(self.machine_key, self.want.stream, seq, time_ms, state)
    }

    fn fresh_update(&self, seq: u64, time_ms: u64) -> ObservedUpdate {
        ObservedUpdate::Fresh(self.machine_key, self.want.stream, seq, time_ms, Some(time_ms))
    }

    fn missing_update(&self) -> ObservedUpdate {
        ObservedUpdate::Missing(self.machine_key, self.want.stream)
    }

    async fn finish_expect_failed(self, error: &str, unauthorized: bool) {
        let (key, stream, live) = (self.machine_key, self.want.stream, self.live.clone());
        let updates = self.finish_and_verify_unsub().await;
        assert_eq!(updates, vec![failed_update(key, stream, error, unauthorized)]);
        assert_eq!(live.held(), 0);
    }

    async fn finish_expect_too_large(mut self) {
        self.join(10).await;
        assert_eq!(self.drain_updates(), vec![ObservedUpdate::TooLarge(self.machine_key, self.want.stream)]);
        let gw_frames = self.drain_gateway();
        assert_eq!(gw_frames.len(), 1);
        assert_eq!(
            (gw_frames[0]["t"].as_str(), gw_frames[0]["code"].as_str()),
            (Some("copy_error"), Some("too_large"))
        );
        assert_eq!(self.out.take_ended(), vec![1]);
        assert_eq!(self.live.held(), 0);
        assert_eq!(self.hub.collect_unsubs().await, vec![self.ch]);
        self.hub.assert_channel_released(&self.link, self.ch).await;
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
        let body = json!({"fromIndex": from_index, "items": items, "endIndex": from_index + len}).to_string();
        self.append(FMT_FEED_V1, body.as_bytes())
    }

    fn append_index(&mut self, id: &str, as_of: u64) -> SealedRecord {
        let body = json!({"upserts": [{"source": "claude", "id": id}], "removed": [], "asOf": as_of}).to_string();
        self.append(FMT_INDEX_V1, body.as_bytes())
    }

    fn append_status(&mut self, as_of: u64, name: &str) -> SealedRecord {
        let body = json!({"asOf": as_of, "displayName": name}).to_string();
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

impl PageReply {
    fn delayed(started: &Arc<Notify>, gate: oneshot::Receiver<PageReply>) -> Self {
        Self::Delayed {
            started: started.clone(),
            gate,
        }
    }

    fn notify_bytes(served: &Arc<Notify>, bytes: Vec<u8>) -> Self {
        Self::NotifyAndBytes {
            served: served.clone(),
            bytes,
        }
    }
}

struct PageServerState {
    replies: Mutex<HashMap<String, PageReply>>,
}

async fn serve_page(Path((_stream, hash)): Path<(String, String)>, State(state): State<Arc<PageServerState>>) -> impl IntoResponse {
    let mut reply = state.replies.lock().unwrap().remove(&hash);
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

/// Shared cursor + saved two-item feed state for resume tests.
fn two_item_cursor(old: &SigningKey, stream: StreamId) -> (TestWriter, SignedHead, String) {
    let mut writer = TestWriter::new(old.clone(), stream);
    let _ = writer.append_feed(0, json!([{"text": "one"}]));
    let _ = writer.append_feed(1, json!([{"text": "two"}]));
    let cursor = writer.head(10_000);
    let mut fold = Fold::empty(Kind::Session);
    fold.apply(&(
        FMT_FEED_V1,
        br#"{"fromIndex":0,"items":[{"text":"one"},{"text":"two"}],"endIndex":2}"#.to_vec(),
    ))
    .unwrap();
    (writer, cursor, fold.to_json())
}

/// Run a single-page status checkpoint where the server answers `hash` with `reply`.
async fn run_single_page_checkpoint(seed: u8, hash: [u8; 32], reply: PageReply) -> ([u8; 32], Want, Vec<ObservedUpdate>, usize) {
    let signer = signing_key(seed);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Status, "");
    let mut writer = TestWriter::new(signer, want.stream);
    let _ = writer.append_status(1, "box");
    let manifest = writer.manifest(60_000, vec![hash]);
    let (pages, server) = spawn_page_server(HashMap::from([(hash, reply)])).await;

    let rig = Rig::start(want.clone(), machine_key, TaskOpts::with_pages(pages)).await;
    let live = rig.live.clone();
    rig.send_checkpoint(1, &manifest);
    let updates = rig.finish_and_verify_unsub().await;
    server.abort();
    (machine_key, want, updates, live.held())
}

// --- entry & cursor resume ---

#[tokio::test]
async fn sub_send_failure_releases_channel_without_unsub_or_updates() {
    let machine_key = signing_key(1).verifying_key().to_bytes();
    let want = want_for(Kind::Status, "");
    let live = make_live(machine_key);
    let (out, mut gw_rx) = Outbox::new(16, 1 << 20);
    let _sub = live.subscribe(Key::new(HOST, Kind::Status, ""), 1, &out, None, true).unwrap();
    let (link, mut hub) = FakeHub::with_closed_outbound().await;
    let (tx, mut rx) = mpsc::unbounded_channel();

    follow_stream(
        TaskOpts::fresh().into_task(want, machine_key, link.clone(), tx, live.clone()),
        CancellationToken::new(),
    )
    .await;

    assert_eq!(drain_updates(&mut rx), vec![]);
    assert_eq!(hub.collect_unsubs().await, Vec::<u32>::new());
    assert_eq!(drain_gateway(&mut gw_rx), Vec::<Value>::new());
    assert_eq!(live.held(), 0);
    hub.assert_channel_released(&link, 1).await;
}

#[tokio::test]
async fn resume_valid_cursor_signed_by_retired_key_keeps_head_key_and_delivers_live() {
    let (old, new) = (signing_key(10), signing_key(11));
    let (old_key, new_key) = (old.verifying_key().to_bytes(), new.verifying_key().to_bytes());
    let want = want_for(Kind::Session, "s-resume");
    let (mut writer, cursor, saved_state) = two_item_cursor(&old, want.stream);

    let mut rig = Rig::start(
        want.clone(),
        new_key,
        TaskOpts::resume(cursor, saved_state.clone(), old_key, vec![old_key]),
    )
    .await;
    assert_eq!(rig.from_seq, 2);

    rig.send_synced(true);
    assert_eq!(
        rig.recv_update().await,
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
    let gw1 = rig.recv_gateway().await;
    assert_eq!(
        (
            gw1["t"].as_str(),
            gw1["reset"].as_bool(),
            gw1["headSeq"].as_u64(),
            gw1["headTimeMs"].as_u64()
        ),
        (Some("copy"), Some(true), Some(2), Some(10_000))
    );
    assert_eq!(gw1["bodies"][0]["items"], json!([{"text": "one"}, {"text": "two"}]));

    let rec2 = writer.append_feed(2, json!([{"text": "three"}]));
    rig.send_batch(vec![rec2], &writer.head_signed_by(&new, 20_000));
    let gw2 = rig.recv_gateway().await;
    assert_eq!(
        (gw2["headSeq"].as_u64(), gw2["headTimeMs"].as_u64(), gw2["bodies"][0]["items"].clone()),
        (Some(3), Some(20_000), json!([{"text": "three"}]))
    );
    rig.stop_and_verify_clean().await;
}

#[tokio::test]
async fn resume_wrong_head_key_falls_back_to_fresh_without_floor() {
    let (old, new) = (signing_key(10), signing_key(11));
    let (old_key, new_key) = (old.verifying_key().to_bytes(), new.verifying_key().to_bytes());
    let want = want_for(Kind::Session, "s-wrong-key");
    let (_, cursor, saved_state) = two_item_cursor(&old, want.stream);

    let mut rig = Rig::start(want.clone(), new_key, TaskOpts::resume(cursor, saved_state, new_key, vec![old_key])).await;
    assert_eq!(rig.from_seq, 0);

    // Older head (seq < 2, time_ms < 10_000) succeeds because no floor was set.
    let mut fresh = TestWriter::new(new, want.stream);
    rig.send_feed(&mut fresh, 0, json!([{"text": "fresh"}]), 500);
    rig.send_synced(true);
    assert_eq!(rig.recv_update().await, rig.state_update(1, 500, feed_state(json!([{"text": "fresh"}]))));
    rig.stop_and_verify_clean().await;
}

#[tokio::test]
async fn resume_corrupt_state_falls_back_to_fresh_with_cursor_floor() {
    let (old, new) = (signing_key(10), signing_key(11));
    let (old_key, new_key) = (old.verifying_key().to_bytes(), new.verifying_key().to_bytes());
    let want = want_for(Kind::Session, "s-corrupt-state");
    let (_, cursor, _) = two_item_cursor(&old, want.stream);

    let rig = Rig::start(
        want.clone(),
        new_key,
        TaskOpts::resume(cursor, "not-valid-json".into(), old_key, vec![old_key]),
    )
    .await;
    assert_eq!(rig.from_seq, 0);

    let mut fresh = TestWriter::new(new, want.stream);
    rig.send_feed(&mut fresh, 0, json!([{"text": "older"}]), 500);
    rig.send_synced(true);
    rig.finish_expect_failed("the hub's newest is behind the copy (seq 2): withheld or rolled back, refused", false)
        .await;
}

#[tokio::test]
async fn fresh_with_explicit_floor_rejects_older_synced_stream() {
    let new_key = signing_key(11).verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-floor");
    let rig = Rig::start(want, new_key, TaskOpts::with_floor(Floor { next_seq: 5, time_ms: 9_000 })).await;
    assert_eq!(rig.from_seq, 0);

    rig.send_synced(true);
    rig.finish_expect_failed("the hub's newest is behind the copy (seq 5): withheld or rolled back, refused", false)
        .await;
}

// --- frame errors & channel close ---

#[tokio::test]
async fn frame_refused_reports_prefixed_failure_and_unsubs() {
    let (rig, _) = Rig::fresh_with_writer(2, Kind::Status, "").await;
    rig.hub.send_refused(rig.ch, "limit");
    rig.finish_expect_failed("refused: limit", false).await;
}

#[tokio::test]
async fn frame_broken_reports_raw_error_and_unsubs() {
    let (rig, mut writer) = Rig::fresh_with_writer(2, Kind::Status, "").await;
    let (key, stream, live) = (rig.machine_key, rig.want.stream, rig.live.clone());
    let mut rec = writer.append_status(1, "box");
    rec.ct[0] ^= 0xff;
    rig.send_recs(vec![rec]);

    let updates = rig.finish_and_verify_unsub().await;
    assert_failed_matching(&updates, key, stream, |error| {
        assert!(error.starts_with("record 0: "), "expected raw Broken error, got: {error}");
        assert!(!error.starts_with("refused: "));
    });
    assert_eq!(live.held(), 0);
}

#[tokio::test]
async fn channel_closed_exits_cleanly_and_unsubs() {
    let (mut rig, _) = Rig::fresh_with_writer(2, Kind::Status, "").await;
    rig.hub.close();
    rig.join(5).await;
    assert_eq!(rig.drain_updates(), vec![]);
    assert_eq!(rig.live.held(), 0);
    assert_eq!(rig.hub.collect_unsubs().await, vec![rig.ch]);
}

// --- checkpoint paging ---

#[tokio::test]
async fn checkpoint_assembles_out_of_order_pages_in_manifest_order() {
    let signer = signing_key(3);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-pages");
    let mut writer = TestWriter::new(signer, want.stream);
    for (i, label) in [(0, "a"), (1, "b"), (2, "c")] {
        let _ = writer.append_feed(i, json!([{"text": label}]));
    }
    let p0 = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":0,"items":[{"text":"a"}],"endIndex":1}"#);
    let p1 = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":1,"items":[{"text":"b"}],"endIndex":2}"#);
    let p2 = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":2,"items":[{"text":"c"}],"endIndex":3}"#);
    let (h0, h1, h2) = (page_hash(&p0), page_hash(&p1), page_hash(&p2));
    let manifest = writer.manifest(33_000, vec![h0, h1, h2]);

    let (p0_started, p1_served, p2_served) = (Arc::new(Notify::new()), Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (p0_tx, p0_rx) = oneshot::channel();
    let replies = HashMap::from([
        (h0, PageReply::delayed(&p0_started, p0_rx)),
        (h1, PageReply::notify_bytes(&p1_served, p1)),
        (h2, PageReply::notify_bytes(&p2_served, p2)),
    ]);
    let (pages, server) = spawn_page_server(replies).await;

    let mut rig = Rig::start(want.clone(), machine_key, TaskOpts::with_pages(pages)).await;
    rig.send_checkpoint(3, &manifest);
    rig.send_synced(true);

    // Hold page 0 until pages 1 and 2 have finished over HTTP.
    tokio::time::timeout(Duration::from_secs(5), p0_started.notified()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), p1_served.notified()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), p2_served.notified()).await.unwrap();
    p0_tx.send(PageReply::Bytes(p0)).ok().unwrap();

    let items = json!([{"text": "a"}, {"text": "b"}, {"text": "c"}]);
    assert_eq!(rig.recv_update().await, rig.state_update(3, 33_000, feed_state(items.clone())));
    let gw1 = rig.recv_gateway().await;
    assert_eq!(
        (
            gw1["reset"].as_bool(),
            gw1["headSeq"].as_u64(),
            gw1["headTimeMs"].as_u64(),
            gw1["bodies"][0]["items"].clone()
        ),
        (Some(true), Some(3), Some(33_000), items)
    );
    rig.stop_and_verify_clean().await;
    server.abort();
}

#[tokio::test]
async fn checkpoint_stopped_mid_fetch_emits_nothing_and_unsubs() {
    let signer = signing_key(4);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-stop-fetch");
    let mut writer = TestWriter::new(signer, want.stream);
    let _ = writer.append_feed(0, json!([{"text": "a"}]));

    let p0 = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":0,"items":[{"text":"a"}],"endIndex":1}"#);
    let p1 = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":1,"items":[{"text":"b"}],"endIndex":2}"#);
    let (h0, h1) = (page_hash(&p0), page_hash(&p1));
    let manifest = writer.manifest(44_000, vec![h0, h1]);

    let (p0_served, p1_started) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (_p1_tx, p1_rx) = oneshot::channel::<PageReply>();
    let replies = HashMap::from([
        (h0, PageReply::notify_bytes(&p0_served, p0)),
        (h1, PageReply::delayed(&p1_started, p1_rx)),
    ]);
    let (pages, server) = spawn_page_server(replies).await;

    let mut rig = Rig::start(want, machine_key, TaskOpts::with_pages(pages)).await;
    rig.send_checkpoint(1, &manifest);

    tokio::time::timeout(Duration::from_secs(5), p0_served.notified()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), p1_started.notified()).await.unwrap();

    rig.stop.cancel();
    rig.join(5).await;
    server.abort();
    assert_eq!(rig.drain_updates(), vec![]);
    assert_eq!(rig.drain_gateway(), Vec::<Value>::new());
    assert_eq!(rig.live.held(), 0);
    assert_eq!(rig.hub.collect_unsubs().await, vec![rig.ch]);
    rig.hub.assert_channel_released(&rig.link, rig.ch).await;
}

#[tokio::test]
async fn checkpoint_session_size_cap_stops_after_crossing_page() {
    let signer = signing_key(5);
    let machine_key = signer.verifying_key().to_bytes();
    let pages_over_cap = (MAX_SESSION_BYTES / MAX_PAGE_LEN) + 1;
    assert!(pages_over_cap * MAX_PAGE_LEN > MAX_SESSION_BYTES);

    let want = want_for(Kind::Session, "s-huge-cp");
    let mut writer = TestWriter::new(signer, want.stream);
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
    // Tail page blocks forever: proves the cap is checked after each page rather than after all pages complete.
    let tail_hash = page_hash(b"tail-never-returns");
    hashes.push(tail_hash);
    let (_tail_tx, tail_rx) = oneshot::channel::<PageReply>();
    replies.insert(tail_hash, PageReply::delayed(&Arc::new(Notify::new()), tail_rx));

    let manifest = writer.manifest(50_000, hashes);
    let (pages, server) = spawn_page_server(replies).await;
    let rig = Rig::start(want, machine_key, TaskOpts::with_pages(pages)).await;
    rig.send_checkpoint(1, &manifest);

    rig.finish_expect_too_large().await;
    server.abort();
}

#[tokio::test]
async fn checkpoint_non_session_index_exceeding_session_cap_is_allowed() {
    let signer = signing_key(5);
    let machine_key = signer.verifying_key().to_bytes();
    let pages_over_cap = (MAX_SESSION_BYTES / MAX_PAGE_LEN) + 1;
    let want = want_for(Kind::Index, "");
    let mut writer = TestWriter::new(signer, want.stream);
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
    let mut rig = Rig::start(want.clone(), machine_key, TaskOpts::with_pages(pages)).await;
    rig.send_checkpoint(1, &manifest);
    rig.send_synced(true);

    assert_eq!(
        rig.recv_update().await,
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
    let gw1 = rig.recv_gateway().await;
    assert_eq!((gw1["t"].as_str(), gw1["headSeq"].as_u64()), (Some("copy"), Some(1)));
    assert_eq!(rig.live.held(), 1);
    rig.stop_and_verify_clean().await;
    server.abort();
}

#[tokio::test]
async fn checkpoint_fetch_401_marks_unauthorized() {
    let (key, want, updates, held) = run_single_page_checkpoint(6, page_hash(b"unauth"), PageReply::Status(StatusCode::UNAUTHORIZED)).await;
    assert_eq!(updates, vec![failed_update(key, want.stream, "GET page: 401 Unauthorized", true)]);
    assert_eq!(held, 0);
}

#[tokio::test]
async fn checkpoint_fetch_non_401_errors_are_not_unauthorized() {
    for (status, expected_err) in [
        (StatusCode::INTERNAL_SERVER_ERROR, "GET page: 500 Internal Server Error"),
        (StatusCode::FORBIDDEN, "GET page: 403 Forbidden"),
    ] {
        let (key, want, updates, held) = run_single_page_checkpoint(6, page_hash(b"err"), PageReply::Status(status)).await;
        assert_eq!(updates, vec![failed_update(key, want.stream, expected_err, false)]);
        assert_eq!(held, 0);
    }
}

#[tokio::test]
async fn checkpoint_bad_page_hash_fails_without_unauthorized() {
    let signer = signing_key(7);
    let want = want_for(Kind::Status, "");
    let good = TestWriter::new(signer, want.stream).seal_page(FMT_STATUS_V1, br#"{"asOf":1}"#);
    let hash = page_hash(&good);
    let mut bad = good;
    *bad.last_mut().unwrap() ^= 1;

    let (key, want, updates, _) = run_single_page_checkpoint(7, hash, PageReply::Bytes(bad)).await;
    assert_eq!(
        updates,
        vec![failed_update(key, want.stream, "a page that is not the one the manifest names", false)]
    );
}

#[tokio::test]
async fn checkpoint_bad_page_fails_before_later_pages_arrive() {
    let signer = signing_key(26);
    let key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Status, "");
    let mut writer = TestWriter::new(signer, want.stream);
    let _ = writer.append_status(1, "box");
    let (h0, h1) = (page_hash(b"named"), page_hash(b"never"));
    let (_tx, gate) = oneshot::channel();
    let (pages, server) = spawn_page_server(HashMap::from([
        (h0, PageReply::Bytes(b"other".to_vec())),
        (h1, PageReply::delayed(&Arc::new(Notify::new()), gate)),
    ]))
    .await;

    let rig = Rig::start(want, key, TaskOpts::with_pages(pages)).await;
    rig.send_checkpoint(1, &writer.manifest(1_000, vec![h0, h1]));
    rig.finish_expect_failed("a page that is not the one the manifest names", false).await;
    server.abort();
}

#[tokio::test]
async fn checkpoint_undecodable_page_fails_after_hash_check() {
    let garbage = b"not-a-sealed-page".to_vec();
    let hash = page_hash(&garbage);
    let (key, want, updates, _) = run_single_page_checkpoint(7, hash, PageReply::Bytes(garbage)).await;
    assert_failed_matching(&updates, key, want.stream, |error| {
        assert!(!error.is_empty());
        assert_ne!(error, "a page that is not the one the manifest names");
    });
}

// --- Missing & Synced ---

#[tokio::test(start_paused = true)]
async fn missing_then_batch_publishes_and_emits_index() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(8, Kind::Index, "").await;
    let (key, stream) = (rig.machine_key, rig.want.stream);

    rig.send_synced(false);
    assert_eq!(rig.recv_update().await, rig.missing_update());
    assert_missing_frame(&rig.recv_gateway().await);
    assert_eq!(rig.live.held(), 0);

    let rec0 = writer.append_index("s0", 8_000);
    rig.send_batch(vec![rec0], &writer.head(8_000));
    assert_eq!(
        rig.recv_update().await,
        ObservedUpdate::State {
            signer: key,
            stream,
            head_seq: Some(1),
            head_time_ms: Some(8_000),
            head_key: Some(key),
            at_ms: Some(8_000),
            state: json!({"rows": {"claude/s0": {"source": "claude", "id": "s0"}}, "asOf": 8_000}),
            index_rows: Some(vec!["claude/s0".into()]),
        }
    );
    let gw_pub = rig.recv_gateway().await;
    assert_eq!(
        (
            gw_pub["t"].as_str(),
            gw_pub["reset"].as_bool(),
            gw_pub["headSeq"].as_u64(),
            gw_pub["headTimeMs"].as_u64()
        ),
        (Some("copy"), Some(true), Some(1), Some(8_000))
    );
    assert_eq!(rig.live.held(), 1);
    assert_eq!(rig.live.dir().borrow()[0].copy_as_of_ms, Some(8_000));
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn synced_clears_dirty_and_suppresses_pending_timer_emit() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(8, Kind::Session, "s-sync-dirty").await;

    let (u1, gw1) = rig.sync_initial_feed(&mut writer, "init", 1_000).await;
    assert_eq!(u1, rig.state_update(1, 1_000, feed_state(json!([{"text": "init"}]))));
    assert_eq!(
        (gw1["reset"].as_bool(), gw1["headSeq"].as_u64(), gw1["headTimeMs"].as_u64()),
        (Some(true), Some(1), Some(1_000))
    );

    tokio::time::advance(Duration::from_secs(1)).await;
    rig.send_feed(&mut writer, 1, json!([{"text": "queued"}]), 2_000);
    assert_eq!(rig.recv_gateway().await["headSeq"], 2);
    assert_eq!(rig.drain_updates(), vec![]);

    // Second Synced clears dirty and emits immediately.
    rig.send_synced(true);
    assert_eq!(
        rig.recv_update().await,
        rig.state_update(2, 2_000, feed_state(json!([{"text": "init"}, {"text": "queued"}])))
    );
    let _gw_repub = rig.recv_gateway().await;

    // Advancing past SESSION_WRITE_EVERY must not emit again.
    tokio::time::advance(SESSION_WRITE_EVERY + Duration::from_secs(5)).await;
    tokio::task::yield_now().await;
    assert_eq!(rig.drain_updates(), vec![]);
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn synced_session_over_cap_marks_too_large_without_publishing() {
    let signer = signing_key(8);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-sync-huge");
    let cursor = StreamHead {
        stream: want.stream,
        next_seq: 1,
        epoch: 0,
        link: [3; 32],
        time_ms: 9_000,
    }
    .sign(&signer);
    let huge_state = feed_state(json!([{"text": "z".repeat(MAX_SESSION_BYTES)}])).to_string();
    assert!(huge_state.len() > MAX_SESSION_BYTES);

    let rig = Rig::start(want, machine_key, TaskOpts::resume(cursor, huge_state, machine_key, Vec::new())).await;
    rig.send_synced(true);
    // Gateway must receive only copy_error(too_large), never a snapshot before it.
    rig.finish_expect_too_large().await;
}

#[tokio::test(start_paused = true)]
async fn synced_publishes_under_want_epoch() {
    let key = signing_key(24).verifying_key().to_bytes();
    let want = Want {
        epoch: 3,
        ..want_for(Kind::Status, "")
    };
    let mut rig = Rig::start(want, key, TaskOpts::fresh()).await;
    rig.send_synced(true);
    assert!(matches!(rig.recv_update().await, ObservedUpdate::State { .. }));
    assert_eq!(rig.recv_gateway().await["epoch"], 3);
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn renewed_host_key_task_hides_batches_missing_and_too_large_from_gateway() {
    // Batch / Synced snapshot under a superseded host key.
    let (mut rig, mut writer) = Rig::fresh_with_writer(22, Kind::Status, "").await;
    rig.live.set_signers(&[(HOST.to_string(), [9; 32])]);
    let rec = writer.append_status(1, "box");
    rig.send_batch(vec![rec], &writer.head(1_000));
    rig.send_synced(true);
    assert!(matches!(rig.recv_update().await, ObservedUpdate::State { .. }));
    yield_loop().await;
    assert_eq!(rig.drain_gateway(), Vec::<Value>::new());
    assert_eq!(rig.live.held(), 0);
    rig.stop_and_verify_clean().await;

    // Missing report under a superseded host key.
    let (mut rig, _) = Rig::fresh_with_writer(22, Kind::Status, "").await;
    rig.live.set_signers(&[(HOST.to_string(), [9; 32])]);
    rig.send_synced(false);
    assert_eq!(rig.recv_update().await, rig.missing_update());
    assert_eq!(rig.drain_gateway(), Vec::<Value>::new());
    rig.stop_and_verify_clean().await;

    // TooLarge report under a superseded host key.
    let signer = signing_key(22);
    let key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-renewed");
    let mut writer = TestWriter::new(signer, want.stream);
    let _ = writer.append_feed(0, json!([]));
    let huge = feed_state(json!([{"text": "z".repeat(MAX_SESSION_BYTES)}])).to_string();
    let mut rig = Rig::start(want.clone(), key, TaskOpts::resume(writer.head(1_000), huge, key, Vec::new())).await;
    rig.live.set_signers(&[(HOST.to_string(), [9; 32])]);
    rig.send_synced(true);
    assert_eq!(rig.recv_update().await, ObservedUpdate::TooLarge(key, want.stream));
    assert_eq!(rig.drain_gateway(), Vec::<Value>::new());
    assert_eq!(rig.finish_and_verify_unsub().await, vec![]);
}

// --- empty heartbeats ---

#[tokio::test(start_paused = true)]
async fn heartbeat_before_sync_does_nothing() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(9, Kind::Status, "").await;
    let rec0 = writer.append_status(1, "pre");
    rig.send_batch(vec![rec0], &writer.head(1_000));
    // Second head at the same seq before Synced -> Step::Released { reset: false, bodies: [] }.
    rig.send_head(&writer.head(2_000));
    yield_loop().await;

    assert_eq!(rig.drain_updates(), vec![]);
    assert_eq!(rig.drain_gateway(), Vec::<Value>::new());
    assert_eq!(rig.live.held(), 0);
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn heartbeat_when_synced_unpublished_publishes_and_emits_fresh() {
    let signer = signing_key(9);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Status, "");
    let mut writer = TestWriter::new(signer, want.stream);
    let _ = writer.append_status(1, "box");
    let cursor = writer.head(10_000);

    let mut rig = Rig::start(
        want.clone(),
        machine_key,
        TaskOpts::resume(cursor, r#"{"asOf":1,"displayName":"box"}"#.into(), machine_key, Vec::new()),
    )
    .await;
    assert_eq!(rig.from_seq, 1);

    // Missing sets synced=true while leaving published=false.
    rig.send_synced(false);
    assert_eq!(rig.recv_update().await, rig.missing_update());
    assert_missing_frame(&rig.recv_gateway().await);
    assert_eq!(rig.live.held(), 0);

    // Heartbeat must drop the slot lock before live.publish, publish the slot, and emit Fresh.
    rig.send_head(&writer.head(20_000));
    assert_eq!(rig.recv_update().await, rig.fresh_update(1, 20_000));
    let gw_pub = rig.recv_gateway().await;
    assert_eq!(
        (
            gw_pub["t"].as_str(),
            gw_pub["reset"].as_bool(),
            gw_pub["headSeq"].as_u64(),
            gw_pub["headTimeMs"].as_u64()
        ),
        (Some("copy"), Some(true), Some(1), Some(20_000))
    );
    assert_eq!(rig.live.held(), 1);
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn heartbeat_when_published_delivers_always_and_throttles_fresh_by_interval() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(9, Kind::Status, "").await;

    let rec0 = writer.append_status(1, "box");
    rig.send_batch(vec![rec0], &writer.head(10_000));
    rig.send_synced(true);
    let (_u_sync, _gw_sync) = (rig.recv_update().await, rig.recv_gateway().await);

    // First heartbeat emits Fresh immediately and delivers to gateway.
    rig.send_head(&writer.head(20_000));
    assert_eq!(rig.recv_update().await, rig.fresh_update(1, 20_000));
    let gw1 = rig.recv_gateway().await;
    assert_eq!(
        (
            gw1["t"].as_str(),
            gw1["reset"].is_null(),
            gw1["bodies"].clone(),
            gw1["headTimeMs"].as_u64()
        ),
        (Some("copy"), true, json!([]), Some(20_000))
    );

    // Within FRESH_EVERY: delivers to gateway at once, suppresses Fresh.
    tokio::time::advance(FRESH_EVERY - Duration::from_secs(1)).await;
    rig.send_head(&writer.head(30_000));
    let gw2 = rig.recv_gateway().await;
    assert_eq!(
        (
            gw2["t"].as_str(),
            gw2["reset"].is_null(),
            gw2["bodies"].clone(),
            gw2["headTimeMs"].as_u64()
        ),
        (Some("copy"), true, json!([]), Some(30_000))
    );
    assert_eq!(rig.drain_updates(), vec![]);

    // Once FRESH_EVERY elapses: delivers to gateway and emits Fresh again.
    tokio::time::advance(Duration::from_secs(1)).await;
    rig.send_head(&writer.head(40_000));
    assert_eq!(rig.recv_update().await, rig.fresh_update(1, 40_000));
    let gw3 = rig.recv_gateway().await;
    assert_eq!((gw3["bodies"].clone(), gw3["headTimeMs"].as_u64()), (json!([]), Some(40_000)));
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn heartbeat_while_dirty_delivers_to_gateway_without_fresh() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(9, Kind::Session, "s-dirty-hb").await;
    let _ = rig.sync_initial_feed(&mut writer, "a", 1_000).await;

    tokio::time::advance(Duration::from_secs(1)).await;
    rig.send_feed(&mut writer, 1, json!([{"text": "b"}]), 2_000);
    assert_eq!(rig.recv_gateway().await["headSeq"], 2);
    assert_eq!(rig.drain_updates(), vec![]);

    // Even with last_fresh == None, dirty=true suppresses Update::Fresh while gateway still gets the heartbeat.
    rig.send_head(&writer.head(3_000));
    let gw_hb = rig.recv_gateway().await;
    assert_eq!(
        (gw_hb["bodies"].clone(), gw_hb["headSeq"].as_u64(), gw_hb["headTimeMs"].as_u64()),
        (json!([]), Some(2), Some(3_000))
    );
    assert_eq!(rig.drain_updates(), vec![]);
    rig.stop_and_verify_clean().await;
}

// --- released batches, reset & throttling ---

#[tokio::test(start_paused = true)]
async fn pre_sync_batch_folds_silently_until_synced() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(12, Kind::Session, "s-presync").await;

    rig.send_feed(&mut writer, 0, json!([{"text": "old"}]), 1_000);
    yield_loop().await;
    assert_eq!(rig.drain_updates(), vec![]);
    assert_eq!(rig.drain_gateway(), Vec::<Value>::new());
    assert_eq!(rig.live.held(), 0);

    rig.send_synced(true);
    assert_eq!(rig.recv_update().await, rig.state_update(1, 1_000, feed_state(json!([{"text": "old"}]))));
    assert_eq!(rig.recv_gateway().await["bodies"][0]["items"], json!([{"text": "old"}]));
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn session_batches_deliver_immediately_and_throttle_state_until_timer() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(12, Kind::Session, "s-throttle").await;
    let _ = rig.sync_initial_feed(&mut writer, "old", 1_000).await;

    tokio::time::advance(Duration::from_secs(2)).await;
    rig.send_feed(&mut writer, 1, json!([{"text": "m1"}]), 2_000);
    let gw1 = rig.recv_gateway().await;
    assert_eq!(
        (gw1["reset"].is_null(), gw1["headSeq"].as_u64(), gw1["bodies"][0]["items"].clone()),
        (true, Some(2), json!([{"text": "m1"}]))
    );
    assert_eq!(rig.drain_updates(), vec![]);

    tokio::time::advance(Duration::from_secs(3)).await;
    rig.send_feed(&mut writer, 2, json!([{"text": "m2"}]), 3_000);
    assert_eq!(rig.recv_gateway().await["headSeq"], 3);
    assert_eq!(rig.drain_updates(), vec![]);

    tokio::time::advance(SESSION_WRITE_EVERY - Duration::from_secs(5)).await;
    assert_eq!(
        rig.recv_update().await,
        rig.state_update(3, 3_000, feed_state(json!([{"text": "old"}, {"text": "m1"}, {"text": "m2"}])))
    );
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn immediate_session_emit_starts_new_write_window() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(21, Kind::Session, "s-window").await;
    let _ = rig.sync_initial_feed(&mut writer, "0", 1_000).await;
    for (i, wait, sent) in [(1, 1, false), (2, 10, true), (3, 1, false), (4, 20, true), (5, 1, false)] {
        // Batches 1 and 3 flush via the timer; 2 and 4 arrive past SESSION_WRITE_EVERY
        // and emit immediately, each opening a new throttle window for the next batch.
        tokio::time::advance(Duration::from_secs(wait)).await;
        yield_loop().await;
        let _ = rig.drain_updates();
        if sent {
            tokio::time::advance(SESSION_WRITE_EVERY).await;
        }
        rig.send_feed(&mut writer, i, json!([{"text": "x"}]), 1_000 + i as u64);
        let _ = rig.recv_gateway().await;
        assert_eq!(rig.drain_updates().len(), usize::from(sent), "batch {i}");
    }
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn timer_flush_starts_new_write_window() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(21, Kind::Session, "s-window2").await;
    let _ = rig.sync_initial_feed(&mut writer, "0", 1_000).await;

    tokio::time::advance(Duration::from_secs(1)).await;
    rig.send_feed(&mut writer, 1, json!([{"text": "1"}]), 2_000);
    let _ = rig.recv_gateway().await;

    tokio::time::advance(SESSION_WRITE_EVERY - Duration::from_secs(1)).await;
    assert!(matches!(rig.recv_update().await, ObservedUpdate::State { .. }));

    tokio::time::advance(Duration::from_secs(1)).await;
    rig.send_feed(&mut writer, 2, json!([{"text": "2"}]), 3_000);
    let _ = rig.recv_gateway().await;
    assert_eq!(rig.drain_updates(), vec![]);
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn immediate_emit_after_a_long_fetch_currently_leaves_dirty_set() {
    // Pins current behaviour: a batch sent at once does not clear `dirty`, so
    // the timer sends the same copy once more. Waits on real HTTP have no
    // timeout: the paused clock would run past it.
    let signer = signing_key(27);
    let key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-dirty-fetch");
    let mut writer = TestWriter::new(signer, want.stream);
    let page = writer.seal_page(FMT_FEED_V1, br#"{"fromIndex":0,"items":[{"text":"page"}],"endIndex":1}"#);
    let (started, (open, gate)) = (Arc::new(Notify::new()), oneshot::channel());
    let (pages, server) = spawn_page_server(HashMap::from([(page_hash(&page), PageReply::delayed(&started, gate))])).await;
    let mut rig = Rig::start(want, key, TaskOpts::with_pages(pages)).await;
    let _ = rig.sync_initial_feed(&mut writer, "0", 1_000).await;
    rig.send_feed(&mut writer, 1, json!([{"text": "held back"}]), 2_000);
    let _ = rig.recv_gateway().await;

    let _ = writer.append_feed(2, json!([{"text": "only in the page"}]));
    rig.send_checkpoint(3, &writer.manifest(3_000, vec![page_hash(&page)]));
    started.notified().await;
    tokio::time::advance(SESSION_WRITE_EVERY).await;
    open.send(PageReply::Bytes(page)).ok().unwrap();

    let sent = observe(rig.rx.recv().await.unwrap());
    assert_eq!(sent, rig.state_update(3, 3_000, feed_state(json!([{"text": "page"}]))));
    tokio::time::advance(SESSION_WRITE_EVERY).await;
    yield_loop().await;
    assert_eq!(rig.drain_updates(), vec![sent]);
    rig.stop_and_verify_clean().await;
    server.abort();
}

#[tokio::test(start_paused = true)]
async fn published_without_synced_delivers_next_batch_instead_of_republishing() {
    for by_heartbeat in [false, true] {
        let (mut rig, mut writer) = Rig::fresh_with_writer(23, Kind::Status, "").await;
        if by_heartbeat {
            rig.send_head(&writer.head(500));
        }
        rig.send_synced(false);
        let _ = (rig.recv_update().await, rig.recv_gateway().await);

        if by_heartbeat {
            rig.send_head(&writer.head(900));
            assert_eq!(rig.recv_update().await, rig.fresh_update(0, 900));
        } else {
            let rec = writer.append_status(1, "a");
            rig.send_batch(vec![rec], &writer.head(1_000));
            assert_eq!(
                rig.recv_update().await,
                rig.state_update(1, 1_000, json!({"asOf": 1, "displayName": "a"}))
            );
        }
        assert_eq!(rig.recv_gateway().await["reset"], true);

        let rec = writer.append_status(2, "b");
        rig.send_batch(vec![rec], &writer.head(2_000));
        assert_eq!(
            rig.recv_update().await,
            rig.state_update(if by_heartbeat { 1 } else { 2 }, 2_000, json!({"asOf": 2, "displayName": "b"}))
        );
        assert!(rig.recv_gateway().await["reset"].is_null(), "by_heartbeat={by_heartbeat}");
        rig.stop_and_verify_clean().await;
    }
}

#[tokio::test(start_paused = true)]
async fn released_reset_and_empty_reset_replace_fold_and_deliver_reset_snapshot() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(12, Kind::Session, "s-reset").await;
    let (stream, signer) = (rig.want.stream, writer.signer.clone());
    let _ = rig.sync_initial_feed(&mut writer, "old", 1_000).await;

    // Gone + rebuilt stream triggers reset=true with replacement body.
    tokio::time::advance(SESSION_WRITE_EVERY).await;
    rig.send_gone(10);
    let mut rebuilt = TestWriter::new(signer.clone(), stream);
    rig.send_feed(&mut rebuilt, 0, json!([{"text": "rebuilt"}]), 4_000);
    assert_eq!(
        rig.recv_update().await,
        rig.state_update(1, 4_000, feed_state(json!([{"text": "rebuilt"}])))
    );
    let gw_reset = rig.recv_gateway().await;
    assert_eq!(
        (
            gw_reset["reset"].as_bool(),
            gw_reset["headSeq"].as_u64(),
            gw_reset["bodies"][0]["items"].clone()
        ),
        (Some(true), Some(1), json!([{"text": "rebuilt"}]))
    );

    // Empty reset (Gone + empty head at seq 0) is not a heartbeat: clears fold and emits empty reset snapshot.
    tokio::time::advance(SESSION_WRITE_EVERY).await;
    rig.send_gone(10);
    rig.send_head(&TestWriter::new(signer, stream).head(5_000));
    assert_eq!(rig.recv_update().await, rig.state_update(0, 5_000, feed_state(json!([]))));
    let gw_empty = rig.recv_gateway().await;
    assert_eq!((gw_empty["reset"].as_bool(), gw_empty["bodies"].clone()), (Some(true), json!([])));
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn non_session_status_batches_emit_immediately_without_throttling() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(12, Kind::Status, "").await;
    rig.send_synced(true);
    let (_u_sync, _gw_sync) = (rig.recv_update().await, rig.recv_gateway().await);

    for (i, label) in [(1u64, "first"), (2u64, "second")] {
        let rec = writer.append_status(i, label);
        rig.send_batch(vec![rec], &writer.head(i * 1_000));
        assert_eq!(
            rig.recv_update().await,
            rig.state_update(i, i * 1_000, json!({"asOf": i, "displayName": label}))
        );
        assert_eq!(rig.recv_gateway().await["headSeq"], i);
    }
    rig.stop_and_verify_clean().await;
}

// --- fold errors & emit size cap ---

#[tokio::test]
async fn batch_fold_bad_when_published_retracts_before_failing() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(13, Kind::Session, "s-retract").await;
    let (key, stream) = (rig.machine_key, rig.want.stream);
    let _ = rig.sync_initial_feed(&mut writer, "good0", 1_000).await;
    assert_eq!(rig.live.held(), 1);

    // Body 0 mutates the fold, body 1 fails Fold::apply -> retract under slot lock before Failed.
    let rec1 = writer.append_feed(1, json!([{"text": "half-applied"}]));
    let rec2 = writer.append_feed(99, json!([]));
    rig.send_batch(vec![rec1, rec2], &writer.head(2_000));

    let u_fail = rig.recv_update().await;
    assert_eq!(rig.live.held(), 0, "published slot must be retracted on FoldError::Bad");
    assert_failed_matching(&[u_fail], key, stream, |error| assert!(!error.is_empty()));

    rig.join(5).await;
    assert_eq!(rig.drain_updates(), vec![]);
    assert_eq!(rig.drain_gateway(), Vec::<Value>::new());

    // A new subscriber must not receive the half-applied fold.
    let (out2, mut gw_rx2) = Outbox::new(16, 1 << 20);
    let _gw2 = rig
        .live
        .subscribe(Key::new(HOST, Kind::Session, "s-retract"), 2, &out2, None, true)
        .unwrap();
    assert_eq!(drain_gateway(&mut gw_rx2), Vec::<Value>::new());
    assert_eq!(rig.hub.collect_unsubs().await, vec![rig.ch]);
    rig.hub.assert_channel_released(&rig.link, rig.ch).await;
}

#[tokio::test]
async fn batch_fold_bad_when_unpublished_keeps_preloaded_slot() {
    let signer = signing_key(13);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-no-retract");
    let live = make_live(machine_key);
    let preloaded = Arc::new(Mutex::new(Published::new(Fold::empty(Kind::Session), 0, 0)));
    assert!(live.preload(&Key::new(HOST, Kind::Session, "s-no-retract"), 0, &preloaded));
    assert_eq!(live.held(), 1);

    let rig = Rig::start_with_live(want.clone(), machine_key, TaskOpts::fresh(), live.clone()).await;
    let mut writer = TestWriter::new(signer, want.stream);
    let bad = writer.append_status(1, "wrong-kind");
    rig.send_batch(vec![bad], &writer.head(1_000));

    let updates = rig.finish_and_verify_unsub().await;
    assert_eq!(updates.len(), 1);
    assert!(matches!(updates[0], ObservedUpdate::Failed(_, _, _, false)));
    assert_eq!(live.held(), 1, "preloaded slot must remain published");
}

#[tokio::test(start_paused = true)]
async fn batch_fold_too_large_marks_gateway_and_emits_too_large() {
    let signer = signing_key(14);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-fold-huge");
    let mut writer = TestWriter::new(signer, want.stream);
    let _ = writer.append_feed(0, json!([{"text": "seed"}]));
    let near_state = feed_state(json!([{"text": "a".repeat(MAX_SESSION_BYTES - 200)}])).to_string();
    assert!(near_state.len() <= MAX_SESSION_BYTES);

    let mut rig = Rig::start(
        want,
        machine_key,
        TaskOpts::resume(writer.head(1_000), near_state, machine_key, Vec::new()),
    )
    .await;
    rig.send_synced(true);
    assert!(matches!(rig.recv_update().await, ObservedUpdate::State { .. }));
    let _gw_sync = rig.recv_gateway().await;

    rig.send_feed(&mut writer, 1, json!([{"text": "b".repeat(500)}]), 2_000);
    rig.finish_expect_too_large().await;
}

/// Shared setup where `Fold::apply` succeeds (`item_size` sum <= cap) while
/// `FeedCopy::to_json` exceeds `MAX_SESSION_BYTES`, exercising `emit().is_err()`.
async fn run_emit_too_large_case(name: &str, via_timer: bool) {
    let signer = signing_key(14);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, name);
    let mut writer = TestWriter::new(signer, want.stream);
    let _ = writer.append_feed(0, json!([{"text": "seed"}]));
    let initial_state = feed_state(json!([{"text": "a".repeat(MAX_SESSION_BYTES - 500)}])).to_string();
    assert!(initial_state.len() < MAX_SESSION_BYTES);

    let mut rig = Rig::start(
        want,
        machine_key,
        TaskOpts::resume(writer.head(1_000), initial_state, machine_key, Vec::new()),
    )
    .await;
    rig.send_synced(true);
    assert!(matches!(rig.recv_update().await, ObservedUpdate::State { .. }));
    let _gw_sync = rig.recv_gateway().await;

    tokio::time::advance(if via_timer { Duration::from_secs(1) } else { SESSION_WRITE_EVERY }).await;
    rig.send_feed(&mut writer, 1, json!([{"text": "b".repeat(440)}]), 2_000);
    assert_eq!(rig.recv_gateway().await["t"], "copy");

    if via_timer {
        assert_eq!(rig.drain_updates(), vec![]);
        tokio::time::advance(SESSION_WRITE_EVERY).await;
    }
    rig.finish_expect_too_large().await;
}

#[tokio::test(start_paused = true)]
async fn emit_too_large_on_immediate_post_sync_batch() {
    run_emit_too_large_case("s-emit-now", false).await;
}

#[tokio::test(start_paused = true)]
async fn emit_too_large_on_deferred_timer_flush() {
    run_emit_too_large_case("s-emit-timer", true).await;
}

#[tokio::test(start_paused = true)]
async fn non_session_status_over_session_cap_is_still_emitted() {
    let signer = signing_key(25);
    let key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Status, "");
    let mut writer = TestWriter::new(signer, want.stream);
    let _ = writer.append_status(1, "box");
    let huge = json!({"x": "z".repeat(MAX_SESSION_BYTES)}).to_string();
    assert!(huge.len() > MAX_SESSION_BYTES);

    let mut rig = Rig::start(want, key, TaskOpts::resume(writer.head(1_000), huge, key, Vec::new())).await;
    rig.send_synced(true);
    assert!(matches!(rig.recv_update().await, ObservedUpdate::State { .. }));
    assert_eq!(rig.recv_gateway().await["t"], "copy");
    rig.stop_and_verify_clean().await;
}

// --- epilogue dirty flush ---

async fn start_dirty_session_with(seed: u8, name: &str, pages: PageSource) -> (Rig, TestWriter) {
    let signer = signing_key(seed);
    let key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, name);
    let mut writer = TestWriter::new(signer, want.stream);
    let mut rig = Rig::start(want, key, TaskOpts::with_pages(pages)).await;
    let (u_sync, _) = rig.sync_initial_feed(&mut writer, "zero", 1_000).await;
    assert_eq!(u_sync, rig.state_update(1, 1_000, feed_state(json!([{"text": "zero"}]))));

    tokio::time::advance(Duration::from_secs(1)).await;
    rig.send_feed(&mut writer, 1, json!([{"text": "unsent"}]), 2_000);
    assert_eq!(rig.recv_gateway().await["headSeq"], 2);
    assert_eq!(rig.drain_updates(), vec![]);
    (rig, writer)
}

async fn start_dirty_session(name: &str) -> Rig {
    start_dirty_session_with(15, name, dummy_pages()).await.0
}

#[tokio::test(start_paused = true)]
async fn epilogue_flushes_dirty_state_on_link_close() {
    let mut rig = start_dirty_session("s-close").await;
    rig.hub.close();
    rig.join(5).await;

    assert_eq!(
        rig.drain_updates(),
        vec![rig.state_update(2, 2_000, feed_state(json!([{"text": "zero"}, {"text": "unsent"}])))],
        "link close with dirty=true must flush final state"
    );
    assert_eq!(rig.hub.collect_unsubs().await, vec![rig.ch]);
}

#[tokio::test(start_paused = true)]
async fn clean_link_close_with_head_skips_flush() {
    let (mut rig, mut writer) = Rig::fresh_with_writer(15, Kind::Session, "s-clean-close").await;
    let _ = rig.sync_initial_feed(&mut writer, "zero", 1_000).await;

    rig.hub.close();
    rig.join(5).await;
    assert_eq!(rig.drain_updates(), vec![]);
    assert_eq!(rig.hub.collect_unsubs().await, vec![rig.ch]);
}

#[tokio::test(start_paused = true)]
async fn epilogue_skips_dirty_flush_on_stop_cancel() {
    let rig = start_dirty_session("s-stop").await;
    // stop_and_verify_clean cancels stop, awaits task, asserts 0 extra updates, StreamUnsub, and channel release.
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn dirty_link_close_with_stop_cancelled_skips_flush() {
    // Repeat so `select!` hits the `rx.recv() => None` arm with `stop` already
    // cancelled (probability of never picking `None` across 32 runs is 2^-32).
    for i in 0..32 {
        let mut rig = start_dirty_session(&format!("s-close-stop-{i}")).await;
        rig.hub.close();
        rig.stop.cancel();
        rig.join(5).await;
        assert_eq!(rig.drain_updates(), vec![], "iteration {i}");
        assert_eq!(rig.hub.collect_unsubs().await, vec![rig.ch]);
    }
}

#[tokio::test(start_paused = true)]
async fn epilogue_skips_dirty_flush_after_failure() {
    let mut rig = start_dirty_session("s-dirty-refused").await;
    rig.hub.send_refused(rig.ch, "limit");
    rig.join(5).await;

    assert_eq!(
        rig.drain_updates(),
        vec![failed_update(rig.machine_key, rig.want.stream, "refused: limit", false)]
    );
    assert_eq!(rig.hub.collect_unsubs().await, vec![rig.ch]);
    rig.hub.assert_channel_released(&rig.link, rig.ch).await;
}

#[tokio::test(start_paused = true)]
async fn dirty_half_folded_batch_failure_emits_only_failed() {
    let (rig, mut writer) = start_dirty_session_with(15, "s-dirty-half-fold", dummy_pages()).await;
    let (key, stream) = (rig.machine_key, rig.want.stream);

    // Body 0 mutates the fold; body 1 fails `Fold::apply`, leaving a half-folded
    // slot past the bad batch's head that must never be emitted after `Failed`.
    let rec1 = writer.append_feed(2, json!([{"text": "half-applied"}]));
    let rec2 = writer.append_feed(99, json!([]));
    rig.send_batch(vec![rec1, rec2], &writer.head(3_000));

    let updates = rig.finish_and_verify_unsub().await;
    assert_failed_matching(&updates, key, stream, |error| assert!(!error.is_empty()));
}

#[tokio::test(start_paused = true)]
async fn dirty_batch_too_large_emits_too_large_once() {
    let signer = signing_key(15);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-dirty-huge");
    let mut writer = TestWriter::new(signer, want.stream);
    let _ = writer.append_feed(0, json!([{"text": "seed"}]));
    let near_state = feed_state(json!([{"text": "a".repeat(MAX_SESSION_BYTES - 500)}])).to_string();
    assert!(near_state.len() <= MAX_SESSION_BYTES);

    let mut rig = Rig::start(
        want,
        machine_key,
        TaskOpts::resume(writer.head(1_000), near_state, machine_key, Vec::new()),
    )
    .await;
    rig.send_synced(true);
    assert!(matches!(rig.recv_update().await, ObservedUpdate::State { .. }));
    let _ = rig.recv_gateway().await;

    // A small batch within the write window leaves `dirty = true`.
    tokio::time::advance(Duration::from_secs(1)).await;
    rig.send_feed(&mut writer, 1, json!([{"text": "small"}]), 2_000);
    assert_eq!(rig.recv_gateway().await["headSeq"], 2);
    assert_eq!(rig.drain_updates(), vec![]);

    // Next batch crosses `MAX_SESSION_BYTES`: must emit `TooLarge` exactly once.
    rig.send_feed(&mut writer, 2, json!([{"text": "b".repeat(800)}]), 3_000);
    rig.finish_expect_too_large().await;
}

// --- dirty + GONE without a cursor ---

#[tokio::test(start_paused = true)]
async fn dirty_gone_skips_timer_emit_without_head() {
    let mut rig = start_dirty_session("s-gone-timer").await;
    rig.send_gone(10);

    tokio::time::advance(SESSION_WRITE_EVERY + Duration::from_secs(5)).await;
    yield_loop().await;
    assert_eq!(rig.drain_updates(), vec![]);

    rig.hub.close();
    rig.join(5).await;
    assert_eq!(rig.drain_updates(), vec![]);
    assert_eq!(rig.hub.collect_unsubs().await, vec![rig.ch]);
}

#[tokio::test(start_paused = true)]
async fn dirty_gone_skips_link_close_flush_without_head() {
    let mut rig = start_dirty_session("s-gone-close").await;
    rig.send_gone(10);
    yield_loop().await;

    rig.hub.close();
    rig.join(5).await;
    assert_eq!(rig.drain_updates(), vec![]);
    assert_eq!(rig.hub.collect_unsubs().await, vec![rig.ch]);
}

#[tokio::test(start_paused = true)]
async fn dirty_gone_reread_via_records_emits_full_copy_with_head() {
    let (mut rig, writer) = start_dirty_session_with(16, "s-gone-recs", dummy_pages()).await;
    let (stream, signer) = (rig.want.stream, writer.signer.clone());

    rig.send_gone(10);
    tokio::time::advance(SESSION_WRITE_EVERY).await;
    yield_loop().await;
    assert_eq!(rig.drain_updates(), vec![]);

    let mut rebuilt = TestWriter::new(signer.clone(), stream);
    let r0 = rebuilt.append_feed(0, json!([{"text": "rebuilt-0"}]));
    let r1 = rebuilt.append_feed(1, json!([{"text": "rebuilt-1"}]));
    rig.send_batch(vec![r0, r1], &rebuilt.head(20_000));

    let items = json!([{"text": "rebuilt-0"}, {"text": "rebuilt-1"}]);
    assert_eq!(rig.recv_update().await, rig.state_update(2, 20_000, feed_state(items.clone())));
    let gw = rig.recv_gateway().await;
    assert_eq!(
        (gw["reset"].as_bool(), gw["headSeq"].as_u64(), gw["bodies"][0]["items"].clone()),
        (Some(true), Some(2), items)
    );

    // Re-reading within the write window holds back until the timer fires, then emits with the new head.
    tokio::time::advance(Duration::from_secs(1)).await;
    rig.send_gone(10);
    let mut rebuilt2 = TestWriter::new(signer, stream);
    rig.send_feed(&mut rebuilt2, 0, json!([{"text": "rebuilt-2"}]), 30_000);
    assert_eq!(rig.recv_gateway().await["reset"], true);
    assert_eq!(rig.drain_updates(), vec![]);

    tokio::time::advance(SESSION_WRITE_EVERY).await;
    assert_eq!(
        rig.recv_update().await,
        rig.state_update(1, 30_000, feed_state(json!([{"text": "rebuilt-2"}])))
    );
    rig.stop_and_verify_clean().await;
}

#[tokio::test(start_paused = true)]
async fn dirty_gone_reread_via_checkpoint_emits_full_copy_with_head() {
    let signer = signing_key(17);
    let want = want_for(Kind::Session, "s-gone-cp");
    let mut rebuilt = TestWriter::new(signer, want.stream);
    for (i, label) in [(0, "cp-0"), (1, "cp-1")] {
        let _ = rebuilt.append_feed(i, json!([{"text": label}]));
    }
    let p0 = rebuilt.seal_page(FMT_FEED_V1, br#"{"fromIndex":0,"items":[{"text":"cp-0"}],"endIndex":1}"#);
    let p1 = rebuilt.seal_page(FMT_FEED_V1, br#"{"fromIndex":1,"items":[{"text":"cp-1"}],"endIndex":2}"#);
    let (h0, h1) = (page_hash(&p0), page_hash(&p1));
    let manifest = rebuilt.manifest(20_000, vec![h0, h1]);
    let (pages, server) = spawn_page_server(HashMap::from([(h0, PageReply::Bytes(p0)), (h1, PageReply::Bytes(p1))])).await;

    let (mut rig, _) = start_dirty_session_with(17, "s-gone-cp", pages).await;
    rig.send_gone(10);
    tokio::time::advance(SESSION_WRITE_EVERY).await;
    yield_loop().await;
    assert_eq!(rig.drain_updates(), vec![]);

    rig.send_checkpoint(2, &manifest);
    // Waits on real HTTP have no timeout: the paused clock would run past it.
    let sent = observe(rig.rx.recv().await.unwrap());
    let items = json!([{"text": "cp-0"}, {"text": "cp-1"}]);
    assert_eq!(sent, rig.state_update(2, 20_000, feed_state(items)));
    let gw = serde_json::from_str::<Value>(&rig.gw_rx.recv().await.unwrap()).unwrap();
    assert_eq!((gw["reset"].as_bool(), gw["headSeq"].as_u64()), (Some(true), Some(2)));
    rig.stop_and_verify_clean().await;
    server.abort();
}

#[tokio::test(start_paused = true)]
async fn dirty_gone_keeps_stored_head_and_floor_in_copies_db() {
    use std::collections::{BTreeMap, HashSet};

    use droppen_base::backoff::Backoff;
    use droppen_instance::paths::Paths;
    use droppen_proto::chain::{ChainState, DeviceV3, Flags};
    use droppen_proto::identity::MachineIdentity;
    use tokio::sync::watch;

    use crate::aggregator::copies::live::Live;
    use crate::aggregator::copies::state::{Copies, Sub};
    use crate::aggregator::copies::{Env, Host, BACKOFF_MAX, BACKOFF_MIN, STABLE_AFTER};
    use crate::aggregator::store::CopyStore;
    use crate::aggregator::{Enrollment, TestSwitch, View};

    struct Unenrolled;
    impl Enrollment for Unenrolled {
        fn view(&self) -> Option<View> {
            None
        }
    }

    let signer = signing_key(18);
    let machine_key = signer.verifying_key().to_bytes();
    let want = want_for(Kind::Session, "s-gone-db");
    let mut writer = TestWriter::new(signer, want.stream);

    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "gone-db");
    let ak = signing_key(1);
    let admin = signing_key(2);
    let genesis = droppen_proto::chain::genesis3_draft(
        "a-1",
        ak.verifying_key().to_bytes(),
        DeviceV3 {
            id: "d-a".into(),
            sign_key: admin.verifying_key().to_bytes(),
            dh_key: [3; 32],
            flags: Flags { host: false, admin: true },
        },
        None,
        1,
    )
    .sign(&ak);
    let chain = ChainState::genesis(&genesis, None).unwrap();
    let env = Env {
        paths: paths.clone(),
        identity: Arc::new(MachineIdentity::from_seed(&[9; 32])),
        enrollment: Arc::new(Unenrolled),
        switch: TestSwitch::on(),
        chain: watch::channel(0).1,
        keys: watch::channel(None).1,
        nudge: Arc::default(),
        cancel: CancellationToken::new(),
        status: Arc::default(),
        live: make_live(machine_key),
        resync: None,
        may_sign_in: None,
    };
    let mut c = Copies {
        store: Some(CopyStore::open(&paths, "a-1", "m-me", Box::new(|| true)).unwrap()),
        interest: env.live.interest(),
        env,
        backoff: Backoff::new(BACKOFF_MIN, BACKOFF_MAX, STABLE_AFTER),
        quiet_until: None,
        parked: None,
        session: None,
        failures: HashMap::new(),
        too_large: HashSet::new(),
        http: None,
    };
    let (link, mut hub) = FakeHub::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let mut live = Live {
        view: View {
            hub: "ws://127.0.0.1:1".into(),
            account: "a-1".into(),
            me: "m-me".into(),
            chain,
        },
        hosts: vec![Host {
            id: HOST.into(),
            machine_key,
            retired: Vec::new(),
            first_key: machine_key,
            keys: Keys(vec![(0, MK)]),
        }],
        link: link.clone(),
        pages: dummy_pages(),
        tx: tx.clone(),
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
    let stop = CancellationToken::new();
    live.subs.insert(
        want.stream,
        Sub {
            want: want.clone(),
            stop: stop.clone(),
        },
    );
    let task = tokio::spawn(follow_stream(
        TaskOpts::fresh().into_task(want.clone(), machine_key, link, tx, c.env.live.clone()),
        stop.clone(),
    ));
    let (ch, _, _) = hub.recv_sub().await;

    // Initial sync writes the copy with `head1` into `copies.db`.
    let rec0 = writer.append_feed(0, json!([{"text": "zero"}]));
    let head1 = writer.head(1_000);
    hub.send_frame(Frame::Recs {
        ch,
        stream: want.stream,
        records: vec![rec0],
    });
    hub.send_frame(Frame::Head { ch, head: head1.encode() });
    hub.send_synced(ch, true);

    let (signer_key, update) = tokio::time::timeout(Duration::from_secs(5), live.rx.recv()).await.unwrap().unwrap();
    live.on_update_from(&mut c, Some(signer_key), update).ok().unwrap();
    live.flush(&mut c, false).ok().unwrap();

    let key = (HOST.to_string(), Kind::Session, "s-gone-db".to_string());
    let row = c.store.as_ref().unwrap().row(HOST, Kind::Session, "s-gone-db").unwrap().unwrap();
    assert_eq!(row.head.as_ref(), Some(&head1));
    assert_eq!(live.stored[&key].floor, Some(Floor::of(&head1)));

    // A deferred batch makes the follower dirty; `GONE` then clears its cursor.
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
    yield_loop().await;
    hub.send_frame(Frame::Gone {
        ch,
        stream: want.stream,
        first_seq: 10,
    });

    // Neither the 10 s timer nor link close may overwrite `copies.db` with `head = None`.
    tokio::time::advance(SESSION_WRITE_EVERY + Duration::from_secs(5)).await;
    yield_loop().await;
    while let Ok((signer_key, update)) = live.rx.try_recv() {
        live.on_update_from(&mut c, Some(signer_key), update).ok().unwrap();
    }
    live.flush(&mut c, true).ok().unwrap();
    let row = c.store.as_ref().unwrap().row(HOST, Kind::Session, "s-gone-db").unwrap().unwrap();
    assert_eq!(row.head.as_ref(), Some(&head1), "timer after GONE must not clear stored head");
    assert_eq!(live.stored[&key].floor, Some(Floor::of(&head1)));

    hub.close();
    tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
    while let Ok((signer_key, update)) = live.rx.try_recv() {
        live.on_update_from(&mut c, Some(signer_key), update).ok().unwrap();
    }
    live.flush(&mut c, true).ok().unwrap();
    let row = c.store.as_ref().unwrap().row(HOST, Kind::Session, "s-gone-db").unwrap().unwrap();
    assert_eq!(row.head.as_ref(), Some(&head1), "link close after GONE must not clear stored head");
    assert_eq!(live.stored[&key].floor, Some(Floor::of(&head1)));
}
