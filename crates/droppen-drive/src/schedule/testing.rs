//! Builders the schedule tests share.

use std::sync::Arc;
use std::time::SystemTime;

use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Nullable;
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

/// The runner's state over the fake drive at `dir`.
pub(crate) fn state(dir: &std::path::Path) -> ScheduleState {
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
    ScheduleAction::StartSession(StartSessionAction {
        source: Source::Claude,
        cwd: cwd.to_string(),
        prompt: prompt.to_string(),
        model: Nullable(None),
        effort: Nullable(None),
        permission: Nullable(None),
    })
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
