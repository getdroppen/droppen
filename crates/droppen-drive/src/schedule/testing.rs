//! Builders the schedule tests share.

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde_json::{json, Value};

use droppen_base::time::iso8601;
use droppen_instance::db::Db;
use droppen_instance::paths::Paths;
use droppen_sessions::Source;

use super::model::{Body, ScheduleAction, ScheduleMissed, ScheduleOverlap, ScheduleStatus, ScheduleTrigger, StartSessionAction};
use super::store::{self, ms, Stored};
use super::ScheduleState;

/// A fresh instance.
pub(crate) fn paths() -> (tempfile::TempDir, Arc<Paths>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::for_instance(dir.path().to_path_buf(), "default"));
    (dir, paths)
}

/// The runner's state over the fake drive at `dir`, with the machine's own
/// Claude login there, as on a host that is signed in: a schedule that names
/// no account starts on it.
pub(crate) fn state(dir: &std::path::Path) -> ScheduleState {
    let claude = dir.join(".claude");
    std::fs::create_dir_all(&claude).expect("claude dir");
    std::fs::write(claude.join(".credentials.json"), "{}").expect("claude login marker");
    let (paths, drive) = crate::fake::drive(dir);
    ScheduleState {
        paths,
        drive,
        global: crate::feed::global::GlobalFeed::new(),
        cancel: tokio_util::sync::CancellationToken::new(),
    }
}

/// Start a Claude session in `cwd` with `prompt`.
pub(crate) fn start(cwd: &str, prompt: &str) -> ScheduleAction {
    ScheduleAction::StartSession(StartSessionAction::new(Source::Claude, cwd.to_string(), prompt.to_string()))
}

/// A schedule as the schedule routes would make it, not yet stored. Its
/// `missed` rule is the default for its trigger.
pub(crate) fn schedule(id: &str, trigger: ScheduleTrigger, action: ScheduleAction, status: ScheduleStatus) -> Stored {
    let now = SystemTime::now();
    let missed = match trigger {
        ScheduleTrigger::Cron(_) => ScheduleMissed::Skip,
        ScheduleTrigger::At(_) => ScheduleMissed::RunOnce,
    };
    let mut body = Body {
        name: format!("schedule {id}"),
        overlap: Some(ScheduleOverlap::Skip),
        missed: Some(missed),
        created_at: iso8601(now),
        updated_at: iso8601(now),
        ..Body::default()
    };
    body.set_trigger(&trigger);
    body.set_action(&action);
    Stored::new(id.to_string(), status, None, body, ms(now))
}

/// A task as the scheduled-task routes would make it, not yet stored.
pub(crate) fn task(id: &str, expr: &str, cwd: &str) -> Stored {
    let mut stored = schedule(
        id,
        ScheduleTrigger::Cron(expr.to_string()),
        start(cwd, "review the diff"),
        ScheduleStatus::Active,
    );
    stored.body_mut().legacy_start = true;
    stored
}

/// Store `stored` as it is, next time included.
pub(crate) fn put(db: &Db, mut stored: Stored) -> Stored {
    db.schedules(|s| store::put(s, &mut stored)).expect("store the schedule");
    stored
}

/// Read one back.
pub(crate) fn get(db: &Db, id: &str) -> Stored {
    store::get(db, id).expect("read").expect("the schedule is there")
}

/// A phone of the user's, which Bark reaches: what it was sent.
pub(crate) async fn phone(state: &ScheduleState) -> Arc<Mutex<Vec<Value>>> {
    phone_that(state, || std::future::ready(())).await
}

/// [`phone`], which answers once what `rings` gives is done.
pub(crate) async fn phone_that<F>(state: &ScheduleState, rings: impl Fn() -> F + Clone + Send + Sync + 'static) -> Arc<Mutex<Vec<Value>>>
where
    F: std::future::Future<Output = ()> + Send,
{
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let app = gotcha::axum::Router::new().fallback({
        let seen = seen.clone();
        move |gotcha::axum::Json(nudge): gotcha::axum::Json<Value>| async move {
            seen.lock().unwrap().push(nudge);
            rings().await;
            gotcha::axum::Json(json!({"code": 200}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let endpoint = format!("http://{}/a-device-key", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });
    std::env::set_var(droppen_notify::notify::bark::ALLOW_INSECURE_ENDPOINT_ENV, "1");
    droppen_notify::notify::store::update(&state.paths, |stored| {
        stored.enabled = true;
        stored.endpoint = endpoint;
    })
    .await
    .expect("configured");
    seen
}

/// What a [`phone`] was sent, once that is `count` notifications.
pub(crate) async fn rung(phone: &Arc<Mutex<Vec<Value>>>, count: usize) -> Vec<Value> {
    let waits = std::time::Instant::now();
    loop {
        let seen = phone.lock().unwrap().clone();
        if seen.len() >= count {
            return seen;
        }
        assert!(waits.elapsed().as_secs() < 20, "{count} notifications are due: {seen:?}");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}
