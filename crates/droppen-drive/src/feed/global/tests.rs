use std::collections::BTreeSet;
use std::path::PathBuf;

use super::*;
use droppen_http::openapi_ext::Nullable;
use droppen_instance::instance::{InstanceDirs, DEFAULT_INSTANCE};
use droppen_sessions::{SessionStatus, Settings};

/// The only fields `GET /api/settings` may have that the frame does not.
///
/// Counting sessions means scanning both CLIs' corpora, and a feed client
/// reconnects far more often than it asks for the settings route — so the
/// frame pays for neither.
const ROUTE_ONLY: [&str; 2] = ["claudeSessionCount", "codexSessionCount"];

/// Two directories for the `settings` frame to name. What the entry reads
/// from Claude Code's roots for a real server is checked through the
/// socket, in `tests/global_feed.rs`.
fn claude_dirs() -> ClaudeDirs {
    ClaudeDirs {
        local: "/home/someone/.claude/projects".into(),
        managed: "/home/someone/.local/share/droppen/claude/projects".into(),
    }
}

fn summary(id: &str, updated_at: &str) -> SessionSummary {
    SessionSummary {
        pinned: false,
        id: id.to_string(),
        source: Source::Claude,
        scope: droppen_sessions::SessionScope::Owned,
        server: "default".into(),
        title: format!("session {id}"),
        cwd: Nullable(None),
        repo_key: Nullable(None),
        git_branch: Nullable(None),
        updated_at: updated_at.to_string(),
        created_at: updated_at.to_string(),
        size_bytes: 0,
        file_path: format!("/tmp/{id}.jsonl"),
        status: SessionStatus::Idle,
        activity: droppen_sessions::SessionActivity::Idle,
        resident: Nullable(None),
        claude_root: None,
        acp_agent: None,
        agent_name: None,
        account_id: None,
        attention_at: Nullable(None),
        unread: false,
        unread_count: 0,
        asking: false,
        children: Vec::new(),
        parent_id: Nullable(None),
    }
}

/// The two ways a client can learn what server it is talking to must not be
/// able to drift apart in silence.
///
/// The relationship is deliberately asymmetric, and this is the direction
/// each way may differ. The route is allowed to carry *more* — the
/// [`ROUTE_ONLY`] counts, which cost a corpus scan. The frame is allowed to
/// carry nothing the route does not: a client reads whichever of the two it
/// has, so a field that exists only on the socket is a field half the
/// callers can never see. Anything else added to either one fails here until
/// it is added to the other or written down above as route-only.
#[test]
fn the_settings_frame_carries_every_field_the_settings_route_does() {
    let paths = Paths::new(PathBuf::from("/home/someone"));
    let frame: serde_json::Value =
        serde_json::from_str(&settings_frame(&paths, "default", "2026-01-01T00:00:00.000Z", &claude_dirs(), &[])).expect("a JSON frame");
    // Values are irrelevant here; this is about the shape the two agree on.
    let route = serde_json::to_value(Settings {
        instance: "default".into(),
        server_id: "default".into(),
        hostname: "host".into(),
        platform: "darwin".into(),
        node_version: "1".into(),
        server_version: "1".into(),
        home_dir: "/home/someone".into(),
        temp_dirs: vec!["/tmp".into()],
        claude_dir: "/home/someone/.claude/projects".into(),
        claude_managed_dir: "/home/someone/.claude/managed".into(),
        codex_dir: "/home/someone/.codex/sessions".into(),
        claude_session_count: 0,
        codex_session_count: 0,
        server_started_at: "2026-01-01T00:00:00.000Z".into(),
        plugins: vec![],
    })
    .expect("a JSON body");

    let route_keys: BTreeSet<&str> = route.as_object().expect("an object").keys().map(String::as_str).collect();
    let frame_keys: BTreeSet<&str> = frame
        .as_object()
        .expect("an object")
        // `type` is the socket's own envelope, not part of the description.
        .keys()
        .map(String::as_str)
        .filter(|key| *key != "type")
        .collect();

    let invented: Vec<&&str> = frame_keys.difference(&route_keys).collect();
    assert!(
        invented.is_empty(),
        "the feed frame carries {invented:?}, which `GET /api/settings` does not"
    );
    let missing: Vec<&&str> = route_keys.difference(&frame_keys).filter(|key| !ROUTE_ONLY.contains(key)).collect();
    assert!(
        missing.is_empty(),
        "the feed frame is missing {missing:?}, which `GET /api/settings` reports"
    );
}

/// The list itself, not just its key: a client that reads the frame and one
/// that reads the route see the same plugins in the same JSON.
#[test]
fn the_settings_frame_carries_the_plugins_as_the_route_writes_them() {
    let paths = Paths::new(PathBuf::from("/home/someone"));
    let status = droppen_plugin_sdk::PluginStatus {
        id: droppen_plugin_sdk::PluginId::new("tasks").expect("an id"),
        version: droppen_plugin_sdk::sdk_version(),
        name: droppen_plugin_sdk::LocalizedText::Plain("Tasks".into()),
        enabled: true,
        switched_on: true,
        compatible: true,
        forced: false,
        reason: None,
        notice: Some("a notice".into()),
        notices: vec![droppen_plugin_sdk::PluginNotice {
            id: "abc".into(),
            kind: "reconcile".into(),
            text: "a notice".into(),
            at: "2026-01-01T00:00:00.000Z".into(),
            dismissible: true,
        }],
        build: "0.1.0-0123456789ab".into(),
        entry: Some("/plugins/key/tasks/0.1.0-0123456789ab/dist/index.js".into()),
        aliases: vec!["/tasks".into()],
        permissions: vec![droppen_plugin_sdk::Permission::Storage],
        cloud: false,
    };
    let frame: serde_json::Value = serde_json::from_str(&settings_frame(
        &paths,
        "default",
        "2026-01-01T00:00:00.000Z",
        &claude_dirs(),
        std::slice::from_ref(&status),
    ))
    .expect("a JSON frame");
    let route = serde_json::to_value(vec![droppen_plugins::wire::PluginStatus::from(status)]).expect("JSON");
    assert_eq!(frame["plugins"], route);
}

/// The list's frames, byte for byte: the envelope around the summaries, and
/// every field of `settings` in the order it is written.
#[test]
fn the_list_frames_are_written_as_pinned() {
    let paths = Paths::new(PathBuf::from("/home/someone"));
    assert_eq!(
        settings_frame(&paths, "default", "2026-01-01T00:00:00.000Z", &claude_dirs(), &[]),
        serde_json::json!({
            "type": "settings",
            "instance": "default",
            "serverId": droppen_instance::identity::ServerId::local(&paths).to_string(),
            "hostname": droppen_http::hostname(),
            "platform": droppen_http::node_platform(),
            "nodeVersion": droppen_http::RUNTIME_VERSION,
            "serverVersion": droppen_http::SERVER_VERSION,
            "homeDir": "/home/someone",
            "tempDirs": droppen_http::temp_dirs(&paths.home),
            "claudeDir": "/home/someone/.claude/projects",
            "claudeManagedDir": "/home/someone/.local/share/droppen/claude/projects",
            "codexDir": paths.codex_sessions().to_string_lossy(),
            "serverStartedAt": "2026-01-01T00:00:00.000Z",
            "plugins": [],
        })
        .to_string()
    );

    let before = vec![summary("a", "2026-01-01T00:00:00.000Z"), summary("b", "2026-01-01T00:00:00.000Z")];
    let after = vec![summary("a", "2026-01-02T00:00:00.000Z")];
    let row = serde_json::to_string(&after[0]).expect("a summary");
    assert_eq!(
        delta_frame(&index(&before), &after, &index(&after)).expect("a delta"),
        format!(r#"{{"type":"sessions:delta","upserts":[{row}],"removed":["claude/b"]}}"#)
    );
    assert_eq!(snapshot_frame(&after), format!(r#"{{"type":"sessions:snapshot","sessions":[{row}]}}"#));
}

/// Cloud feed frame filtering: non-plugin frames pass through unchanged;
/// `plugins` frames keep only `enabled && cloud` plugins with `entry: null`;
/// `plugin-doc` frames pass through only for cloud-enabled plugins.
#[tokio::test]
async fn cloud_plugin_frames_are_filtered_to_cloud_enabled_plugins() {
    struct OnlyCloudTasks;
    impl PluginStatuses for OnlyCloudTasks {
        fn status(&self) -> futures_util::future::BoxFuture<'_, Vec<droppen_plugin_sdk::PluginStatus>> {
            Box::pin(async { Vec::new() })
        }
        fn is_cloud_enabled<'a>(&'a self, id: &'a str) -> futures_util::future::BoxFuture<'a, bool> {
            let ok = id == "tasks";
            Box::pin(async move { ok })
        }
    }
    let host = OnlyCloudTasks;
    let plugins_frame = serde_json::json!({
        "type": "plugins",
        "plugins": [
            {"id": "tasks", "enabled": true, "cloud": true, "entry": "/plugins/secret/tasks/1/dist/index.js"},
            {"id": "notes", "enabled": true, "cloud": false, "entry": "/plugins/secret/notes/1/dist/index.js"},
            {"id": "off", "enabled": false, "cloud": true, "entry": null}
        ]
    })
    .to_string();
    let filtered: serde_json::Value = serde_json::from_str(
        &filter_cloud_plugin_frame(plugins_frame, &host)
            .await
            .expect("plugins frame kept"),
    )
    .unwrap();
    assert_eq!(filtered["plugins"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["plugins"][0]["id"], "tasks");
    assert!(filtered["plugins"][0]["entry"].is_null(), "capability key never leaks");

    let allowed_doc = r#"{"type":"plugin-doc","plugin":"tasks","name":"state","revision":1}"#;
    assert_eq!(
        filter_cloud_plugin_frame(allowed_doc.to_string(), &host).await.as_deref(),
        Some(allowed_doc)
    );
    let blocked_doc = r#"{"type":"plugin-doc","plugin":"notes","name":"state","revision":1}"#;
    assert!(filter_cloud_plugin_frame(blocked_doc.to_string(), &host).await.is_none());

    let session_delta = r#"{"type":"sessions:delta","upserts":[{"title":"a \"plugin\" thing"}]}"#;
    assert_eq!(
        filter_cloud_plugin_frame(session_delta.to_string(), &host).await.as_deref(),
        Some(session_delta)
    );
    let screens = r#"{"type":"screens:changed","listRevision":1}"#;
    assert_eq!(filter_cloud_plugin_frame(screens.to_string(), &host).await.as_deref(), Some(screens));
    assert_eq!(filter_cloud_plugin_frame("not json".to_string(), &host).await.as_deref(), Some("not json"));
}

#[test]
fn the_index_keys_by_source_and_id() {
    let sessions = vec![summary("a", "2026-01-01T00:00:00.000Z")];
    let indexed = index(&sessions);
    assert!(indexed.contains_key("claude/a"), "the web client keys its map the same way");
}

#[test]
fn a_changed_summary_reserializes_differently() {
    let before = index(&[summary("a", "2026-01-01T00:00:00.000Z")]);
    let after = index(&[summary("a", "2026-01-02T00:00:00.000Z")]);
    assert_ne!(
        before["claude/a"], after["claude/a"],
        "a diff on the serialized row is what makes an upsert"
    );
}

/// The unread count is pushed like any other field: a row whose count moved
/// — a new answer landed, or the user looked and it fell to zero — is an
/// upsert carrying the new number, and an unmoved list pushes nothing.
#[test]
fn a_changed_unread_count_is_pushed_as_an_upsert() {
    let before = vec![summary("a", "2026-01-01T00:00:00.000Z"), summary("b", "2026-01-01T00:00:00.000Z")];
    let seen = index(&before);
    assert_eq!(delta_frame(&seen, &before, &seen), None, "nothing moved, nothing is sent");

    let mut after = before.clone();
    after[0].unread_count = 3;
    after[0].unread = true;
    let next = index(&after);
    let frame: serde_json::Value = serde_json::from_str(&delta_frame(&seen, &after, &next).expect("a delta")).expect("JSON");
    assert_eq!(frame["type"], "sessions:delta");
    let upserts = frame["upserts"].as_array().expect("upserts");
    assert_eq!(upserts.len(), 1, "only the row that changed: {upserts:?}");
    assert_eq!(upserts[0]["id"], "a");
    assert_eq!(upserts[0]["unreadCount"], 3, "the count is on the wire under its contract name");

    // Read: the count falls back to zero, and that is news too.
    let mut read = after.clone();
    read[0].unread_count = 0;
    read[0].unread = false;
    let frame: serde_json::Value = serde_json::from_str(&delta_frame(&next, &read, &index(&read)).expect("a delta")).expect("JSON");
    assert_eq!(frame["upserts"][0]["unreadCount"], 0);
}

/// A question opening, and being answered, is an upsert both ways: the
/// amber state on a row must not outlive the answer by a re-list.
#[test]
fn a_question_opening_or_closing_is_pushed_as_an_upsert() {
    let before = vec![summary("a", "2026-01-01T00:00:00.000Z")];
    let seen = index(&before);
    let mut asking = before.clone();
    asking[0].asking = true;
    let next = index(&asking);
    let frame: serde_json::Value = serde_json::from_str(&delta_frame(&seen, &asking, &next).expect("a delta")).expect("JSON");
    assert_eq!(frame["upserts"][0]["asking"], true, "on the wire under its contract name");

    let frame: serde_json::Value = serde_json::from_str(&delta_frame(&next, &before, &seen).expect("a delta")).expect("JSON");
    assert_eq!(frame["upserts"][0]["asking"], false, "and answered is news too");
}

#[tokio::test]
async fn a_request_with_nobody_listening_is_a_no_op() {
    let feed = GlobalFeed::new();
    feed.request_refresh(Some((Source::Claude, "x")));
    assert!(!feed.is_running(), "an idle feed holds no watcher");
}

#[tokio::test]
async fn a_published_frame_reaches_every_listener_and_nobody_is_a_no_op() {
    let feed = GlobalFeed::new();
    feed.publish(r#"{"type":"screens:list","listRevision":1}"#.into());
    assert!(!feed.is_running(), "publishing to nobody starts nothing");

    let mut first = feed.listen();
    let mut second = feed.listen();
    feed.publish(r#"{"type":"screens:list","listRevision":2}"#.into());
    for rx in [&mut first, &mut second] {
        assert_eq!(&*rx.recv().await.expect("frame"), r#"{"type":"screens:list","listRevision":2}"#);
    }
}

/// No plugins: the `settings` frame's list is empty.
struct NoPlugins;

impl PluginStatuses for NoPlugins {
    fn status(&self) -> futures_util::future::BoxFuture<'_, Vec<droppen_plugin_sdk::PluginStatus>> {
        Box::pin(std::future::ready(Vec::new()))
    }
}

/// A client that reads the opening frames and then stops reading: it
/// takes `room` frames and is never ready for another. Each frame it takes
/// goes to `taken`, which it closes the first time it refuses one.
struct StopsReading {
    room: usize,
    taken: Option<mpsc::UnboundedSender<Message>>,
}

impl Sink<Message> for StopsReading {
    type Error = std::convert::Infallible;

    fn poll_ready(mut self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
        if self.room > 0 {
            return std::task::Poll::Ready(Ok(()));
        }
        self.taken = None;
        std::task::Poll::Pending
    }

    fn start_send(mut self: std::pin::Pin<&mut Self>, frame: Message) -> Result<(), Self::Error> {
        self.room -= 1;
        if let Some(taken) = &self.taken {
            let _ = taken.send(frame);
        }
        Ok(())
    }

    fn poll_flush(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    // No room for the close frame either.
    fn poll_close(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Pending
    }
}

/// A shutdown ends a socket stuck sending to a client that stopped reading
/// at once, not a send limit later: the send gives way to the server's
/// token, and so does the close after it. That the server hands its own
/// token to the socket is pinned end to end, in the server's
/// `api::feed_global` tests.
#[tokio::test]
async fn a_shutdown_ends_a_socket_stuck_on_a_client_that_stopped_reading() {
    let home = tempfile::tempdir().expect("a temp dir");
    let (paths, drive) = crate::fake::drive(home.path());
    let instance = InstanceDirs::new(&paths.data_dir(), DEFAULT_INSTANCE).expect("valid name");
    let state = EventsState {
        // Far past the test's own bound: only the token can end the send.
        send_limit: Duration::from_secs(3600),
        cancel: CancellationToken::new(),
        plugins: Arc::new(NoPlugins),
        global: GlobalFeed::new(),
        drive,
        instance: Arc::new(instance),
        started_at: "2026-01-01T00:00:00.000Z".into(),
        claude_dirs: claude_dirs(),
        feeds: super::super::FeedRegistry::new(),
    };
    let (global, cancel) = (state.global.clone(), state.cancel.clone());
    let (taken, mut frames) = mpsc::unbounded_channel();
    let client = StopsReading { room: 2, taken: Some(taken) };
    let silent = futures_util::stream::pending::<Result<Message, std::convert::Infallible>>();
    let mut socket = std::pin::pin!(serve(client, silent, state, MuxOptions::default(), None, false));

    // `settings` and the snapshot leave; the next frame never does. Bounded,
    // so a frame that never reaches a send fails here rather than hangs.
    let stuck = tokio::time::timeout(Duration::from_secs(10), async {
        for _ in 0..2 {
            frames.recv().await.expect("an opening frame");
        }
        global.publish(r#"{"type":"screens:list","listRevision":1}"#.into());
        assert!(frames.recv().await.is_none(), "the client refuses the frame after the opening");
    });
    tokio::select! {
        biased;
        () = &mut socket => panic!("the socket ended before the shutdown"),
        reached = stuck => reached.expect("the socket gets stuck sending the published frame"),
    }

    // Well inside the close's own limit, so a close that waited it out
    // fails here as surely as a send that waited out its hour.
    cancel.cancel();
    tokio::time::timeout(CLOSE_LIMIT / 2, socket)
        .await
        .expect("a shutdown ends the stuck socket at once");
}

#[tokio::test]
async fn cancelling_attach_mid_scan_does_not_leak_the_watcher() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    let home = tempfile::tempdir().expect("a temp dir");
    let (_paths, drive) = crate::fake::drive(home.path());
    let feed = GlobalFeed::new();
    let dirs = claude_dirs();
    {
        let mut fut = std::pin::pin!(attach(&feed, &drive, DEFAULT_INSTANCE, "2026-01-01T00:00:00.000Z", &dirs, &[]));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        match fut.as_mut().poll(&mut cx) {
            Poll::Pending => {
                assert!(feed.is_running(), "attach started the watcher before yielding");
            }
            Poll::Ready(_attached) => {
                // Even if the scan finished synchronously on an empty dir,
                // dropping `Attached` must tear the watcher down.
            }
        }
    }
    assert!(!feed.is_running(), "dropping attach mid-scan must detach and stop the watcher");
}
