//! How a session a schedule started tells its run that the first turn ended.
//!
//! The drivers raise [`Alerts::turn`] when a turn reaches its final state; this
//! wraps whatever the server already hands them and, beside passing every alert
//! on exactly as it came, writes the outcome, the end and the duration onto the
//! run that started that session — only the first turn's, since a run is
//! matched while it has none ([`super::store::finish_first_turn`]). Off the
//! driver's thread: a driver raises alerts while it holds a run's lock.

use std::sync::Arc;

use droppen_instance::paths::Paths;
use droppen_provider::Alerts;
use droppen_sessions::account::{RotationOutcome, RotationTrigger};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::{DriverStates, InjectionRunState, Source};

use super::model::ScheduleRunOutcome;
use super::store;

/// `inner`, with every finished turn also told to the run that started its
/// session.
pub fn alerts(inner: Arc<dyn Alerts>) -> Arc<dyn Alerts> {
    Arc::new(ScheduleAlerts { inner })
}

struct ScheduleAlerts {
    inner: Arc<dyn Alerts>,
}

/// What a turn's end means for the run that started the session.
fn outcome_of(outcome: InjectionRunState, interrupted: bool) -> Option<ScheduleRunOutcome> {
    match outcome {
        InjectionRunState::Running => None,
        InjectionRunState::Ok if !interrupted => Some(ScheduleRunOutcome::Completed),
        InjectionRunState::Ok | InjectionRunState::Failed => Some(ScheduleRunOutcome::Error),
    }
}

impl Alerts for ScheduleAlerts {
    fn turn(
        &self,
        paths: Arc<Paths>,
        source: Source,
        id: String,
        outcome: InjectionRunState,
        error: Option<String>,
        interrupted: bool,
        driver: DriverStates,
    ) {
        if let Some(ended) = outcome_of(outcome, interrupted) {
            let why = match (&error, interrupted) {
                (Some(error), _) => Some(error.clone()),
                (None, true) => Some("the turn was stopped".to_string()),
                (None, false) => None,
            };
            let (paths, session) = (paths.clone(), key_of(source, &id));
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn_blocking(move || {
                    let at = store::ms(std::time::SystemTime::now());
                    if let Err(error) = store::finish_first_turn(&store::db(&paths), &session, ended, why, at) {
                        tracing::warn!(%session, %error, "cannot note how a scheduled session's first turn ended");
                    }
                });
            }
        }
        self.inner.turn(paths, source, id, outcome, error, interrupted, driver);
    }

    fn question(&self, paths: Arc<Paths>, source: Source, id: String, question: String) {
        self.inner.question(paths, source, id, question);
    }

    fn rotation(&self, paths: Arc<Paths>, source: Source, id: String, outcome: RotationOutcome, trigger: RotationTrigger, text: String) {
        self.inner.rotation(paths, source, id, outcome, trigger, text);
    }

    fn retired(&self, source: Source, id: &str) {
        self.inner.retired(source, id);
    }

    fn retire_timeout(&self, paths: Arc<Paths>, source: Source, id: String, message: String) {
        self.inner.retire_timeout(paths, source, id, message);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::schedule::model::{ScheduleRunStatus, ScheduleRunTrigger};
    use crate::schedule::store::Run;

    /// Every alert that reached the inner channel, by name.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<&'static str>>);

    impl Alerts for Recorder {
        fn turn(&self, _: Arc<Paths>, _: Source, _: String, _: InjectionRunState, _: Option<String>, _: bool, _: DriverStates) {
            self.0.lock().expect("recorder").push("turn");
        }
        fn question(&self, _: Arc<Paths>, _: Source, _: String, _: String) {
            self.0.lock().expect("recorder").push("question");
        }
        fn rotation(&self, _: Arc<Paths>, _: Source, _: String, _: RotationOutcome, _: RotationTrigger, _: String) {
            self.0.lock().expect("recorder").push("rotation");
        }
        fn retired(&self, _: Source, _: &str) {
            self.0.lock().expect("recorder").push("retired");
        }
        fn retire_timeout(&self, _: Arc<Paths>, _: Source, _: String, _: String) {
            self.0.lock().expect("recorder").push("retire_timeout");
        }
    }

    fn paths() -> (tempfile::TempDir, Arc<Paths>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Arc::new(Paths::for_instance(dir.path().to_path_buf(), "default"));
        (dir, paths)
    }

    /// Wrapping must not swallow any alert, the ones with default bodies
    /// least of all: the status receipts beneath rely on `retired` to keep a
    /// clean retirement from reading as a crash.
    #[tokio::test]
    async fn every_alert_reaches_the_channel_it_wraps() {
        let (_dir, paths) = paths();
        let recorder = Arc::new(Recorder::default());
        let wrapped = alerts(recorder.clone());
        wrapped.turn(
            paths.clone(),
            Source::Claude,
            "a".into(),
            InjectionRunState::Ok,
            None,
            false,
            DriverStates::default(),
        );
        wrapped.question(paths.clone(), Source::Claude, "a".into(), "q".into());
        wrapped.rotation(
            paths.clone(),
            Source::Claude,
            "a".into(),
            RotationOutcome::Switched,
            RotationTrigger::Limit,
            "t".into(),
        );
        wrapped.retired(Source::Claude, "a");
        wrapped.retire_timeout(paths, Source::Claude, "a".into(), "m".into());
        assert_eq!(
            *recorder.0.lock().expect("recorder"),
            ["turn", "question", "rotation", "retired", "retire_timeout"]
        );
    }

    #[tokio::test]
    async fn a_first_turn_end_is_written_onto_the_run_that_started_the_session() {
        let (_dir, paths) = paths();
        let db = store::db(&paths);
        let run = Run::new(
            "r1".into(),
            "s1",
            1_000,
            1_000,
            ScheduleRunTrigger::Timer,
            ScheduleRunStatus::Started,
            Some("claude/abc".into()),
            None,
        );
        db.schedules(|s| store::put_run(s, &run)).expect("seed");

        let wrapped = alerts(Arc::new(Recorder::default()));
        wrapped.turn(
            paths.clone(),
            Source::Claude,
            "abc".into(),
            InjectionRunState::Failed,
            Some("quota".into()),
            false,
            DriverStates::default(),
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let runs = store::runs(&db, "s1", None, 10).expect("runs");
            if let Some(outcome) = runs[0].outcome.0 {
                assert_eq!(outcome, ScheduleRunOutcome::Error);
                assert_eq!(runs[0].error.0.as_deref(), Some("quota"));
                assert!(runs[0].finished_at.0.is_some());
                assert!(runs[0].duration_ms.0.is_some());
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the outcome was never written");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn a_turn_still_going_says_nothing_and_a_stopped_one_is_an_error() {
        assert_eq!(outcome_of(InjectionRunState::Running, false), None);
        assert_eq!(outcome_of(InjectionRunState::Ok, false), Some(ScheduleRunOutcome::Completed));
        assert_eq!(outcome_of(InjectionRunState::Ok, true), Some(ScheduleRunOutcome::Error));
        assert_eq!(outcome_of(InjectionRunState::Failed, false), Some(ScheduleRunOutcome::Error));
    }
}
