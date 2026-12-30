//! The global feed: one websocket carrying every session list change.
//!
//! Port of the former TypeScript server's `global-feed.ts` plus its socket in
//! `index.ts`. A client connects to `/api/events` once and receives
//! `settings`, then a `sessions:snapshot`, then a `sessions:delta` whenever the
//! list changes — which is what lets the sidebar stay live without polling
//! `/api/sessions` (`web/src/app/global-feed.tsx`). The same socket carries
//! `screens:changed` / `screens:list` after every screen write
//! ([`GlobalFeed::publish`]), so another device's open layout follows along.
//!
//! The watcher only runs while somebody is listening: it is started by the first
//! client and torn down by the last, so an idle server holds no recursive
//! filesystem watches. The 5 s poll alongside it is not redundant — a live CLI
//! process exiting changes a session's status without touching any file the
//! watcher can see.
//!
//! Unlike the TypeScript, the state is owned rather than module-level (the same
//! reasoning as `feed::FeedRegistry`): two servers in one test process must not
//! share, or tear down, each other's watcher.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{Sink, Stream, StreamExt};
use gotcha::axum::extract::ws::{Message, WebSocket};
use gotcha::axum::response::Response;
use gotcha::axum::extract::FromRef;
use gotcha::{GotchaRouter, State, WebSocketUpgrade};
use serde::Serialize;
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::mux::{encode_async, hello_frame, parse_client_message, MuxOptions, Subscriptions};
use droppen_base::watch;
use crate::Drive;
use droppen_http::extract::ApiQuery;
use droppen_http::refresh::RefreshSink;
use droppen_http::{close_within, send_within, CLOSE_LIMIT};
use droppen_instance::paths::Paths;
use droppen_sessions::{SessionSummary, Source};

/// Status changes (a live process exiting) touch no file; poll cheaply for them.
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// How long filesystem events are coalesced before re-listing.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(500);
/// A mutation asks for a much prompter refresh than a filesystem event does.
const REQUEST_DEBOUNCE: Duration = Duration::from_millis(50);
/// A newly spawned session takes a moment to write its first transcript line, so
/// a caller that named the session it expects gets these extra look-ups.
const DISCOVERY_RETRY: [Duration; 4] = [
    Duration::from_millis(250),
    Duration::from_millis(750),
    Duration::from_millis(1500),
    Duration::from_millis(3000),
];
/// How many frames a slow client may fall behind before it is resynchronised.
pub(crate) const CHANNEL_CAPACITY: usize = 64;

/// The feed's shared state, alive only while a client is attached.
struct Live {
    tx: broadcast::Sender<Arc<str>>,
    requests: mpsc::Sender<Option<String>>,
    cancel: CancellationToken,
    clients: usize,
    /// Whether the initial scan has populated `seen` and `list` (distinct from
    /// `list.is_empty()`, which stays true on an empty machine).
    initialized: bool,
    /// `source/id` -> serialized summary, for diffing.
    seen: HashMap<String, String>,
    /// The newest list, so a second client attaches without re-scanning.
    list: Vec<SessionSummary>,
}

/// Every client of the global feed, and the watcher they share.
#[derive(Default)]
pub struct GlobalFeed {
    live: Mutex<Option<Live>>,
    /// Serializes cold initial scans so concurrent attaching clients share one
    /// `collect_sessions` pass rather than stampeding.
    init_lock: tokio::sync::Mutex<()>,
}

impl GlobalFeed {
    /// An idle feed, ready to be shared by every handler.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Whether the watcher is running (i.e. at least one client is attached).
    pub fn is_running(&self) -> bool {
        self.live.lock().expect("global feed poisoned").is_some()
    }

    /// Ask for a prompt re-list, optionally naming a session the caller has just
    /// created and expects to appear.
    ///
    /// This is the hook every mutating route uses (`requestGlobalRefresh` in the
    /// TypeScript). With nobody listening there is nothing to refresh, so it is
    /// a no-op rather than an error.
    pub fn request_refresh(&self, expected: Option<(Source, &str)>) {
        self.send_request(|| expected.map(|(source, id)| format!("{source}/{id}")));
    }

    /// The one body behind both `request_refresh`s. The key is made only once
    /// a client is known to be attached, under the lock.
    fn send_request(&self, key: impl FnOnce() -> Option<String>) {
        let live = self.live.lock().expect("global feed poisoned");
        let Some(live) = live.as_ref() else { return };
        let key = key();
        // A full queue already means "a refresh is pending", so a drop here
        // loses nothing but the discovery retries, which only speed things up.
        let _ = live.requests.try_send(key);
    }

    /// Push a frame that is not about the session list to every attached client.
    ///
    /// For the stores that change by request rather than on disk — today the
    /// screens (`screens:changed`, `screens:list`). Nothing re-lists or diffs: the
    /// writer already knows exactly what moved, and the frame says so. With
    /// nobody listening there is nobody to tell, so it is a no-op; a client that
    /// attaches later reads the store itself. A client that falls behind is sent
    /// a `sessions:snapshot`, which the web also takes as its cue to re-read the
    /// screens it may have missed news of.
    pub fn publish(&self, frame: String) {
        let live = self.live.lock().expect("global feed poisoned");
        if let Some(live) = live.as_ref() {
            let _ = live.tx.send(Arc::from(frame.as_str()));
        }
    }

    /// A receiver on this feed with no watcher behind it, for tests that only
    /// want to see what [`Self::publish`] sends.
    #[cfg(test)]
    pub(crate) fn listen(&self) -> broadcast::Receiver<Arc<str>> {
        let mut guard = self.live.lock().expect("global feed poisoned");
        if let Some(live) = guard.as_mut() {
            live.clients += 1;
            return live.tx.subscribe();
        }
        let (tx, rx) = broadcast::channel(CHANNEL_CAPACITY);
        let (requests, _) = mpsc::channel(1);
        *guard = Some(Live {
            tx,
            requests,
            cancel: CancellationToken::new(),
            clients: 1,
            initialized: true,
            seen: HashMap::new(),
            list: Vec::new(),
        });
        rx
    }

    /// A receiver on this feed's refresh requests with no watcher behind it,
    /// for tests that want to assert [`Self::request_refresh`] calls.
    #[cfg(any(test, feature = "test-support"))]
    pub fn listen_refresh_requests(&self) -> mpsc::Receiver<Option<String>> {
        let mut guard = self.live.lock().unwrap_or_else(|error| error.into_inner());
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        let (requests, rx) = mpsc::channel(CHANNEL_CAPACITY);
        *guard = Some(Live {
            tx,
            requests,
            cancel: CancellationToken::new(),
            clients: 1,
            initialized: true,
            seen: HashMap::new(),
            list: Vec::new(),
        });
        rx
    }

    /// Stop the watcher and forget the list. Called when the last client leaves,
    /// and by the shutdown supervisor.
    pub fn shutdown(&self) {
        let mut live = self.live.lock().expect("global feed poisoned");
        if let Some(live) = live.take() {
            live.cancel.cancel();
        }
    }

    fn has_seen(&self, key: &str) -> bool {
        self.live
            .lock()
            .expect("global feed poisoned")
            .as_ref()
            .is_some_and(|live| live.seen.contains_key(key))
    }

    fn detach(&self) {
        let mut guard = self.live.lock().expect("global feed poisoned");
        let Some(live) = guard.as_mut() else { return };
        live.clients = live.clients.saturating_sub(1);
        if live.clients == 0 {
            if let Some(live) = guard.take() {
                live.cancel.cancel();
            }
        }
    }
}

/// The inputs the subsystems below the feed reach it through
/// ([`droppen_http::refresh::Refresh`]): the same two calls as the inherent
/// methods, under the same lock.
impl RefreshSink for GlobalFeed {
    fn request_refresh(&self, expected: Option<(&dyn std::fmt::Display, &str)>) {
        self.send_request(|| expected.map(|(source, id)| format!("{source}/{id}")));
    }

    fn publish(&self, frame: String) {
        GlobalFeed::publish(self, frame);
    }
}

/// A client's handle on the feed; dropping it may stop the watcher.
pub struct GlobalAttachment {
    feed: Arc<GlobalFeed>,
    rx: broadcast::Receiver<Arc<str>>,
}

impl Drop for GlobalAttachment {
    fn drop(&mut self) {
        self.feed.detach();
    }
}

impl GlobalAttachment {
    /// Wait for the next frame, or `None` once the feed has stopped.
    ///
    /// A client that fell so far behind that the buffer lapped it is given a
    /// fresh snapshot rather than being dropped: the deltas it missed are
    /// unrecoverable, but the current list is not.
    pub async fn next_frame(&mut self) -> Option<String> {
        match self.rx.recv().await {
            Ok(frame) => Some(frame.to_string()),
            Err(broadcast::error::RecvError::Closed) => None,
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let list = {
                    let live = self.feed.live.lock().expect("global feed poisoned");
                    live.as_ref().map(|live| live.list.clone())?
                };
                Some(snapshot_frame(&list))
            }
        }
    }
}

/// The opening frames plus the handle that yields every later one.
pub struct Attached {
    /// `settings` then `sessions:snapshot`, in that order.
    pub opening: Vec<String>,
    /// The live handle.
    pub attachment: GlobalAttachment,
}

/// Attach a client, starting the watcher if this is the first one.
///
/// [`Drive`] rather than [`Paths`] because a session row carries its account
/// binding, and the binding lives in the account store. `instance` is passed in
/// for the same reason `started_at` and `claude_dirs` are: it describes the
/// *server*, which a feed knows nothing about.
///
/// `plugins` is the instance's plugin list as of the attach; a later switch
/// arrives as its own `plugins` frame. A cloud subscriber is given an empty
/// list, the list being this computer's own (`docs/plugins/runtime.md` §5).
pub async fn attach(
    feed: &Arc<GlobalFeed>,
    drive: &Arc<Drive>,
    instance: &str,
    started_at: &str,
    claude_dirs: &ClaudeDirs,
    plugins: &[droppen_plugin_sdk::PluginStatus],
) -> Attached {
    let paths = drive.paths.as_ref();
    let rx = {
        let mut guard = feed.live.lock().expect("global feed poisoned");
        match guard.as_mut() {
            Some(live) => {
                live.clients += 1;
                live.tx.subscribe()
            }
            None => {
                let (tx, rx) = broadcast::channel(CHANNEL_CAPACITY);
                let (requests, request_rx) = mpsc::channel(CHANNEL_CAPACITY);
                let cancel = CancellationToken::new();
                *guard = Some(Live {
                    tx: tx.clone(),
                    requests,
                    cancel: cancel.clone(),
                    clients: 1,
                    initialized: false,
                    seen: HashMap::new(),
                    list: Vec::new(),
                });
                tokio::spawn(run(feed.clone(), drive.clone(), tx, cancel, request_rx));
                rx
            }
        }
    };
    // Construct the RAII handle immediately after incrementing `live.clients`
    // so cancelling `attach` during the initial scan still detaches and tears
    // down the watcher instead of leaking it permanently.
    let attachment = GlobalAttachment { feed: feed.clone(), rx };

    // First subscriber since the feed started: build the initial list.
    // Concurrent cold attachers coalesce on `init_lock` so only one full scan
    // runs.
    let needs_initial = feed
        .live
        .lock()
        .expect("global feed poisoned")
        .as_ref()
        .is_some_and(|live| !live.initialized);
    if needs_initial {
        let _init = feed.init_lock.lock().await;
        let still_needed = feed
            .live
            .lock()
            .expect("global feed poisoned")
            .as_ref()
            .is_some_and(|live| !live.initialized);
        if still_needed {
            let sessions = collect_sessions(drive).await;
            let mut guard = feed.live.lock().expect("global feed poisoned");
            if let Some(live) = guard.as_mut() {
                if !live.initialized {
                    live.seen = index(&sessions);
                    live.list = sessions;
                    live.initialized = true;
                }
            }
        }
    }

    let snapshot = {
        let guard = feed.live.lock().expect("global feed poisoned");
        snapshot_frame(guard.as_ref().map(|live| live.list.as_slice()).unwrap_or_default())
    };

    Attached {
        opening: vec![settings_frame(paths, instance, started_at, claude_dirs, plugins), snapshot],
        attachment,
    }
}

/// Every session both CLIs know about, newest first — the whole list, unfiltered,
/// because a feed client filters client-side.
///
/// One stream, both scopes. Splitting the feed in two would mean two watchers,
/// two diffs and a client that has to merge them to notice that adopting a
/// session moved it from one to the other; instead every row says which scope it
/// is in, and an adoption arrives as an ordinary upsert.
async fn collect_sessions(drive: &Arc<Drive>) -> Vec<SessionSummary> {
    let bindings = drive.accounts.session_account_map().await;
    // The sidebar is the one surface that shows every session at once, so it is
    // the one that most needs to be right about which of them are working.
    let drivers = drive.providers.driver_states();
    drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, droppen_sessions::ScopeFilter::All)
        .await
}

/// [`droppen_sessions::SessionRef::local_key`] -> serialized summary, the form
/// the diff compares.
fn index(sessions: &[SessionSummary]) -> HashMap<String, String> {
    sessions
        .iter()
        .map(|s| (key_of(s), serde_json::to_string(s).unwrap_or_default()))
        .collect()
}

/// The key a row is filed under, and the one the `removed:` array of a
/// `sessions:delta` frame carries — so it is a contract with the web client,
/// not an implementation detail. Server-free for that reason.
fn key_of(summary: &SessionSummary) -> String {
    droppen_sessions::reference::local_key(summary.source, &summary.id)
}

/// The one task per feed that watches, polls, and pushes deltas.
async fn run(
    feed: Arc<GlobalFeed>,
    drive: Arc<Drive>,
    tx: broadcast::Sender<Arc<str>>,
    cancel: CancellationToken,
    mut requests: mpsc::Receiver<Option<String>>,
) {
    let mut events = watch::watch_dirs(&drive.transcripts.watch_dirs(drive.paths.as_ref()).await, WATCH_DEBOUNCE);
    let mut poll = tokio::time::interval(REFRESH_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    poll.tick().await; // the first tick is immediate

    // A refresh a mutation asked for, and the look-ups that chase a session
    // which has not shown up on disk yet.
    let mut due: Option<Instant> = None;
    let mut retries: Vec<(Instant, String)> = Vec::new();

    loop {
        let idle = Instant::now() + Duration::from_secs(3600);
        let next_due = due.unwrap_or(idle);
        let next_retry = retries.iter().map(|(at, _)| *at).min().unwrap_or(idle);

        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = poll.tick() => refresh(&feed, &drive, &tx).await,
            _ = tokio::time::sleep_until(next_due) => {
                due = None;
                refresh(&feed, &drive, &tx).await;
            }
            _ = tokio::time::sleep_until(next_retry) => {
                let Some(index) = retries.iter().position(|(at, _)| *at == next_retry) else { continue };
                let (_, key) = retries.remove(index);
                if !feed.has_seen(&key) {
                    refresh(&feed, &drive, &tx).await;
                }
            }
            request = requests.recv() => match request {
                // Every sender is gone: the feed has been torn down.
                None => break,
                Some(expected) => {
                    due = Some(Instant::now() + REQUEST_DEBOUNCE);
                    if let Some(key) = expected {
                        retries.extend(DISCOVERY_RETRY.iter().map(|delay| (Instant::now() + *delay, key.clone())));
                    }
                }
            },
            event = events.recv() => {
                if event.is_none() {
                    // The watcher died; the poll backstop still refreshes.
                    events = watch::never();
                    continue;
                }
                // `watch_dirs` has already coalesced the burst.
                refresh(&feed, &drive, &tx).await;
            }
        }
    }

    tracing::debug!("global feed watcher stopped");
}

/// Re-list, diff against what clients hold, and push a delta if anything moved.
async fn refresh(feed: &Arc<GlobalFeed>, drive: &Arc<Drive>, tx: &broadcast::Sender<Arc<str>>) {
    let sessions = collect_sessions(drive).await;
    let next = index(&sessions);

    let mut guard = feed.live.lock().expect("global feed poisoned");
    let Some(live) = guard.as_mut() else { return };

    if let Some(frame) = delta_frame(&live.seen, &sessions, &next) {
        let _ = tx.send(Arc::from(frame.as_str()));
    }
    live.seen = next;
    live.list = sessions;
    live.initialized = true;
}

/// The `sessions:delta` a client holding `seen` needs to arrive at `sessions`,
/// or `None` when nothing it can see has moved.
///
/// A row is an upsert whenever its serialisation changed at all, so every field
/// of a summary — the unread count as much as the title — travels the moment it
/// moves, with no list of "fields worth pushing" to keep in step.
fn delta_frame(seen: &HashMap<String, String>, sessions: &[SessionSummary], next: &HashMap<String, String>) -> Option<String> {
    let upserts: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|s| {
            let key = key_of(s);
            seen.get(&key) != next.get(&key)
        })
        .collect();
    let mut removed: Vec<&String> = seen.keys().filter(|key| !next.contains_key(*key)).collect();
    removed.sort();
    if upserts.is_empty() && removed.is_empty() {
        return None;
    }
    Some(ListFrame::SessionsDelta { upserts, removed }.encode())
}

/// `{"type":"settings", …}` — the server description the sidebar shows.
///
/// Every field of the `/api/settings` body except the two session counts, which
/// would mean scanning both CLIs' corpora on every reconnect. That relationship
/// is the contract — a client reads whichever of the two it has — and
/// `the_settings_frame_carries_every_field_the_settings_route_does` pins it.
fn settings_frame(
    paths: &Paths,
    instance: &str,
    started_at: &str,
    claude_dirs: &ClaudeDirs,
    plugins: &[droppen_plugin_sdk::PluginStatus],
) -> String {
    ListFrame::Settings(SettingsFrame {
        instance,
        server_id: droppen_instance::identity::ServerId::local(paths).to_string(),
        hostname: droppen_http::hostname(),
        platform: droppen_http::node_platform(),
        node_version: droppen_http::RUNTIME_VERSION,
        server_version: droppen_http::SERVER_VERSION,
        home_dir: paths.home.to_string_lossy().into_owned(),
        temp_dirs: droppen_http::temp_dirs(&paths.home),
        claude_dir: &claude_dirs.local,
        claude_managed_dir: &claude_dirs.managed,
        codex_dir: paths.codex_sessions().to_string_lossy().into_owned(),
        server_started_at: started_at,
        plugins,
    })
    .encode()
}

fn snapshot_frame(sessions: &[SessionSummary]) -> String {
    ListFrame::SessionsSnapshot { sessions }.encode()
}

/// What the list socket tells a client, tagged `type`.
#[derive(Serialize)]
#[serde(tag = "type")]
enum ListFrame<'a> {
    /// The rows that changed, and the keys of those that went.
    #[serde(rename = "sessions:delta")]
    SessionsDelta { upserts: Vec<&'a SessionSummary>, removed: Vec<&'a String> },
    /// Every row.
    #[serde(rename = "sessions:snapshot")]
    SessionsSnapshot { sessions: &'a [SessionSummary] },
    /// The server description.
    #[serde(rename = "settings")]
    Settings(SettingsFrame<'a>),
}

impl ListFrame<'_> {
    fn encode(&self) -> String {
        serde_json::to_string(self).expect("list frames encode")
    }
}

/// The `settings` frame's fields: those of `GET /api/settings` but its two
/// session counts.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsFrame<'a> {
    /// Which of possibly several servers on this machine this socket reached.
    /// Everything that survives a restart is scoped to the instance, so a
    /// client watching the feed has to be able to say which one it is
    /// watching.
    instance: &'a str,
    /// The same name, as a session reference scopes it. See
    /// `droppen_sessions::Settings::server_id`.
    server_id: String,
    hostname: String,
    platform: &'static str,
    node_version: &'static str,
    /// The one field a client re-reads *for* its value rather than to
    /// display it: a reconnect that brings back a different build is how the
    /// web knows a self-upgrade happened underneath it.
    server_version: &'static str,
    home_dir: String,
    temp_dirs: Vec<String>,
    claude_dir: &'a str,
    claude_managed_dir: &'a str,
    codex_dir: String,
    server_started_at: &'a str,
    /// Which plugins are on decides which parts of the app exist, so it
    /// has to be here before anything renders; `plugins` frames follow it.
    plugins: &'a [droppen_plugin_sdk::PluginStatus],
}

/// Filter a broadcast plugin frame (`plugins` or `plugin-doc`) for a bridged
/// (`cloud:`) subscriber (`docs/plugins/cloud.md` §6):
/// - non-plugin frames pass through untouched;
/// - `plugins` frames are filtered to entries with `enabled && cloud`, with
///   `entry` set to `null` (never leaking the instance capability key);
/// - `plugin-doc` frames pass through only while that plugin is enabled and
///   switched on for droppen.app.
async fn filter_cloud_plugin_frame(frame: String, plugins: &dyn PluginStatuses) -> Option<String> {
    if !frame.contains("\"type\":\"plugins\"") && !frame.contains("\"type\":\"plugin-doc\"") {
        return Some(frame);
    }
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&frame) else {
        return Some(frame);
    };
    match value.get("type").and_then(serde_json::Value::as_str) {
        Some("plugins") => {
            let list = value
                .get("plugins")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            let filtered: Vec<serde_json::Value> = list
                .into_iter()
                .filter(|item| {
                    item.get("enabled").and_then(serde_json::Value::as_bool) == Some(true)
                        && item.get("cloud").and_then(serde_json::Value::as_bool) == Some(true)
                })
                .map(|mut item| {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert("entry".to_string(), serde_json::Value::Null);
                    }
                    item
                })
                .collect();
            if let Some(obj) = value.as_object_mut() {
                obj.insert("plugins".to_string(), serde_json::Value::Array(filtered));
            }
            serde_json::to_string(&value).ok()
        }
        Some("plugin-doc") => {
            let id = value.get("plugin").and_then(serde_json::Value::as_str)?;
            plugins.is_cloud_enabled(id).await.then_some(frame)
        }
        _ => Some(frame),
    }
}

/// The plugin host's status, which a local or cloud client's opening
/// `settings` frame carries. The host is not below the feed, so the entry
/// answers this from it.
pub trait PluginStatuses: Send + Sync {
    /// Every installed plugin as this instance sees it, read off the async
    /// runtime.
    fn status(&self) -> futures_util::future::BoxFuture<'_, Vec<droppen_plugin_sdk::PluginStatus>>;

    /// Installed plugins that droppen.app may show (`enabled && cloud`), with
    /// `entry: None`.
    fn cloud_status(&self) -> futures_util::future::BoxFuture<'_, Vec<droppen_plugin_sdk::PluginStatus>> {
        Box::pin(async { Vec::new() })
    }

    /// Whether `id` is installed, enabled, and switched on for droppen.app.
    fn is_cloud_enabled<'a>(&'a self, _id: &'a str) -> futures_util::future::BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

/// Where Claude Code keeps its projects, which the `settings` frame names.
/// Claude Code's roots are not below the feed, so the entry reads these from
/// them when a socket opens, as `/api/settings` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeDirs {
    /// `claudeDir`: where Claude Code keeps its transcripts.
    pub local: String,
    /// `claudeManagedDir`: where this instance keeps the transcripts of the
    /// sessions it owns.
    pub managed: String,
}

/// What the session-list socket uses of the server's state.
#[derive(Clone)]
pub struct EventsState {
    /// How long one frame may take to leave before the socket is given up on.
    pub send_limit: Duration,
    /// Cancelled by the shutdown supervisor; the socket closes on it.
    pub cancel: CancellationToken,
    /// The plugins, whose status a local client is sent.
    pub plugins: Arc<dyn PluginStatuses>,
    /// The shared session-list feed the socket attaches to.
    pub global: Arc<GlobalFeed>,
    /// The drivers a subscription follows, and the logins a socket rechecks.
    pub drive: Arc<Drive>,
    /// The instance whose name the `settings` frame carries.
    pub instance: Arc<droppen_instance::instance::InstanceDirs>,
    /// When this process started, ISO-8601, for the `settings` frame.
    pub started_at: Arc<str>,
    /// Claude Code's two project directories, for the `settings` frame.
    pub claude_dirs: ClaudeDirs,
    /// Every live session feed, which a subscription attaches to.
    pub feeds: Arc<super::FeedRegistry>,
}
droppen_http::substate!(EventsState);

/// The live session-list feed. Deliberately **not** annotated with `#[api]`:
/// `WebSocketUpgrade` is not a `ParameterProvider`, so the macro's generated
/// call fails to compile (`gotcha_macro-0.4.1/src/route.rs:88`). The TypeScript
/// server leaves this route out of its spec too — it is registered in
/// the former TypeScript server's `index.ts`, outside the OpenAPI app.
///
/// `?v=2` turns on the session subscriptions of [`super::mux`], and `&z=1`
/// compression of large frames; without them the socket is exactly what it
/// always was.
///
/// A socket opened by a login (a bearer token, or a ticket that names the
/// login that minted it) looks again every [`LOGIN_RECHECK`] at whether that
/// login is still signed in, and closes with 4401 once it is not: signing out
/// or revoking a login ends its live feed too, not only its next request.
pub async fn events_ws(
    State(state): State<EventsState>,
    who: droppen_auth::MaybeIdentity,
    ApiQuery(query): ApiQuery<EventsQuery>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let options = MuxOptions::from_query(query.v.as_deref(), query.z.as_deref());
    // A bridged device is droppen.app, and plugins are this computer's own
    // (`docs/plugins/runtime.md` §5): read the flag before `who` is consumed.
    let cloud = who.0.as_ref().is_some_and(|identity| identity.username.starts_with("cloud:"));
    let login = who.login();
    upgrade.on_upgrade(move |socket| run_socket(socket, state, options, login, cloud))
}

/// How often a feed socket opened by a login looks again at whether that
/// login is still signed in.
pub use droppen_auth::LOGIN_RECHECK;

/// Query for the global socket; see [`super::mux`]. Strings, read leniently,
/// for the reason the session socket's are: a socket a browser cannot open
/// looks like a network failure, so a bad value must cost a feature, never the
/// connection.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct EventsQuery {
    /// `2` for the subscription protocol.
    pub v: Option<String>,
    /// `1` to have large frames compressed.
    pub z: Option<String>,
}

/// `login`: the account and its login's digest, when a login opened it.
/// `cloud`: a bridged device (`cloud:<device>`), which hears nothing of the
/// plugins (`docs/plugins/runtime.md` §5) — no status in `settings`, and no
/// `plugins` / `plugin-doc` frame.
///
/// Every send is bounded ([`send_within`]), and so is the close
/// ([`CLOSE_LIMIT`]): a client that stops reading would otherwise park this
/// task for good, with the list feed and every subscription it holds.
async fn run_socket(socket: WebSocket, state: EventsState, options: MuxOptions, login: Option<(String, String)>, cloud: bool) {
    let (sender, receiver) = socket.split();
    serve(sender, receiver, state, options, login, cloud).await;
}

/// [`run_socket`] on the socket's two halves: over any sink and stream of
/// frames, so a test can stand in a client that has stopped reading.
async fn serve<S, R, E>(mut sender: S, mut receiver: R, state: EventsState, options: MuxOptions, login: Option<(String, String)>, cloud: bool)
where
    S: Sink<Message> + Unpin,
    R: Stream<Item = Result<Message, E>> + Unpin,
{
    let (limit, shutdown) = (state.send_limit, &state.cancel);
    let compress = options.compress;
    if options.enabled && !send_within(&mut sender, Message::Text(hello_frame(options).into()), limit, shutdown).await {
        return;
    }
    // A cloud subscriber gets only plugins enabled and switched on for
    // droppen.app, with `entry: None` (`docs/plugins/cloud.md` §6).
    let plugins = if cloud {
        state.plugins.cloud_status().await
    } else {
        state.plugins.status().await
    };
    let attached = attach(
        &state.global,
        &state.drive,
        state.instance.name(),
        state.started_at.as_ref(),
        &state.claude_dirs,
        &plugins,
    )
    .await;
    let mut attachment = attached.attachment;
    for frame in attached.opening {
        if !send_within(&mut sender, encode_async(frame, compress).await, limit, shutdown).await {
            return;
        }
    }

    // Declared after the attachment so that it is dropped first: every
    // subscription detaches before the list feed does.
    let (mut subscriptions, mut session_frames) = Subscriptions::new(state.feeds.clone(), state.drive.clone());
    let mut heartbeat = droppen_http::Heartbeat::default();
    let ended = state.drive.auth.clone().watch_login(login);
    tokio::pin!(ended);
    let mut signed_out = false;
    loop {
        tokio::select! {
            () = &mut ended => {
                signed_out = true;
                break;
            }
            frame = attachment.next_frame() => match frame {
                Some(frame) => {
                    // The broadcast is shared, so the filter is the
                    // subscriber's: a cloud socket receives only cloud-enabled
                    // plugins (with `entry: null`) and their `plugin-doc`
                    // frames (`docs/plugins/cloud.md` §6).
                    let frame = if cloud {
                        let Some(filtered) = filter_cloud_plugin_frame(frame, state.plugins.as_ref()).await else {
                            continue;
                        };
                        filtered
                    } else {
                        frame
                    };
                    if !send_within(&mut sender, encode_async(frame, compress).await, limit, shutdown).await {
                        break;
                    }
                }
                None => break,
            },
            // The subscriptions' frames, already tagged. The queue never
            // closes while `subscriptions` holds its sender.
            Some(frame) = session_frames.recv() => {
                if !send_within(&mut sender, encode_async(frame, compress).await, limit, shutdown).await {
                    break;
                }
            }
            // The client hung up, or sent something. A `Pong` lands here too,
            // which is what keeps the heartbeat happy. Text is only read on a
            // socket that asked for subscriptions; on any other the feed is
            // read-only, as it always was.
            incoming = receiver.next() => {
                heartbeat.saw_frame();
                match incoming {
                    None | Some(Ok(Message::Close(_))) | Some(Err(_)) => break,
                    Some(Ok(Message::Text(text))) if options.enabled => {
                        let replies = parse_client_message(text.as_str()).map(|message| subscriptions.handle(message)).unwrap_or_default();
                        let mut gone = false;
                        for reply in replies {
                            if !send_within(&mut sender, Message::Text(reply.into()), limit, shutdown).await {
                                gone = true;
                                break;
                            }
                        }
                        if gone {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
            alive = heartbeat.tick() => {
                if !alive || !send_within(&mut sender, Message::Ping(Default::default()), limit, shutdown).await {
                    break;
                }
            }
            _ = state.cancel.cancelled() => break,
        }
    }
    // Nothing more is sent from the feeds, so they are let go now rather than
    // for as long as the goodbye takes: the subscriptions first, as above.
    drop(subscriptions);
    drop(attachment);
    if signed_out {
        tracing::info!("feed socket: its login was signed out; closing it");
        let _ = send_within(&mut sender, Message::Close(Some(droppen_auth::signed_out_frame())), limit, shutdown).await;
    }
    close_within(&mut sender, CLOSE_LIMIT, shutdown).await;
}

impl EventsState {
    /// Register this subsystem's routes.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        EventsState: FromRef<S>,
    {
        router.get("/api/events", events_ws)
    }
}

#[cfg(test)]
mod tests;
