//! The commands a turn waits on: an agent that holds its turn open while a
//! command it started runs has the session report that command as a
//! background task once the command's own wait has run out.

use super::*;

/// An ACP session at `home`, on the stand-in, whose turn alerts go to
/// [`droppen_provider::testing::TurnAlerts`].
struct Bench {
    state: AcpAlone,
    runs: Arc<AcpRuns>,
    alerts: Arc<droppen_provider::testing::TurnAlerts>,
    told: Arc<Told>,
}

fn bench(home: &Path) -> Bench {
    let state = acp_alone(home);
    let runs = acp_of(&state);
    let alerts = Arc::new(droppen_provider::testing::TurnAlerts::default());
    runs.host.attach_alerts(alerts.clone());
    let told = Arc::new(Told::default());
    runs.host.attach_listeners(told.clone(), droppen_http::refresh::Refresh::new(told.clone()));
    configure_fake(&state.paths, home, "fake", "");
    Bench { state, runs, alerts, told }
}

impl Bench {
    /// Start a session in `dir` on a turn that waits on a command, and wait
    /// until the turn has said its one character: the command's call came in
    /// before it.
    async fn start_waiting(&self, home: &Path, dir: &str) -> (String, PathBuf) {
        let work = workdirs(home, &[dir]).remove(0);
        let id = self
            .runs
            .acp_start(self.state.providers.gate(), "fake", &work.to_string_lossy(), "run the background command", &SendOptions::default())
            .await
            .expect("started");
        let (_, file) = acp_store(&self.state.paths).locate_agent(&id).await.expect("its transcript");
        until("the turn's one character", || {
            std::fs::read_to_string(&file).is_ok_and(|raw| raw.contains('\u{b7}'))
        })
        .await;
        (id, work)
    }

    fn resident(&self, id: &str) -> droppen_provider::ResidentState {
        self.runs.acp_handle(id).expect("a handle").state()
    }

    fn alerts_for(&self, id: &str) -> Vec<Option<droppen_sessions::ResidentInfo>> {
        self.alerts
            .seen()
            .into_iter()
            .filter(|(source, alerted, _)| *source == Source::Acp && alerted == id)
            .map(|(_, _, resident)| resident)
            .collect()
    }
}

fn mark(work: &Path, name: &str) {
    std::fs::write(work.join(name), "1").expect("marker");
}

#[tokio::test]
async fn a_command_the_turn_waits_on_is_reported_past_its_wait_until_it_ends() {
    let home = tempfile::tempdir().expect("tempdir");
    let bench = bench(home.path());
    let (id, work) = bench.start_waiting(home.path(), "work").await;

    // Its own wait is 1.5 s: not reported before it runs out.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let early = bench.resident(&id);
    assert_eq!(early.phase, droppen_provider::Phase::Working);
    assert_eq!(early.background, 0, "not before its wait runs out");
    assert!(early.tasks.is_empty());
    bench.told.take();

    until("the command reported", || bench.resident(&id).background == 1).await;
    let feed = format!("feed {}", bench.runs.host.key_of(Source::Acp, &id));
    until("the feed told", || bench.told.take().contains(&feed)).await;
    let state = bench.resident(&id);
    assert_eq!(state.phase, droppen_provider::Phase::Working, "the turn is still in flight");
    assert_eq!(state.tasks.len(), 1, "the read call that never ends is not listed");
    let task = &state.tasks[0];
    assert_eq!(task.id, "call-bg");
    assert_eq!(task.tool_use_id.as_ref().map(String::as_str), Some("call-bg"));
    assert_eq!(task.description.as_ref().map(String::as_str), Some("wait for the build"));
    assert_eq!(task.task_type.as_ref().map(String::as_str), Some("local_bash"));

    // A message sent meanwhile waits in the queue: the turn is not over.
    let sent = bench
        .runs
        .acp_send(bench.state.providers.gate(), &id, "the next message", &SendOptions::default())
        .await
        .expect("sent");
    assert!(sent.queued);
    let state = bench.resident(&id);
    assert_eq!((state.queued, state.background), (1, 1));
    assert_eq!(prompts(&work), ["run the background command"], "not handed to the agent");

    // The command ends inside the turn: it goes, and the turn runs on.
    mark(&work, "command-ends");
    until("the command gone", || bench.resident(&id).background == 0).await;
    let state = bench.resident(&id);
    assert_eq!(state.phase, droppen_provider::Phase::Working);
    assert!(state.tasks.is_empty());
    assert_eq!(state.queued, 1);

    mark(&work, "turn-ends");
    until("the next message ran", || {
        prompts(&work).len() == 2 && bench.runs.acp_handle(&id).is_some_and(|handle| !handle.busy())
    })
    .await;
}

/// However the turn ends — answered, failed, cancelled or its process gone —
/// the command it waited on is gone from the session before the turn's alert,
/// which the status receipts, Web Push and the idle check read.
#[tokio::test]
async fn a_turn_that_ends_drops_its_commands_before_its_end_is_told() {
    let home = tempfile::tempdir().expect("tempdir");
    let bench = bench(home.path());
    for ending in ["turn-ends", "turn-errs", "cancel", "agent-exits"] {
        let (id, work) = bench.start_waiting(home.path(), ending).await;
        until("the command reported", || bench.resident(&id).background == 1).await;
        assert!(bench.alerts_for(&id).is_empty(), "{ending}: the turn is still in flight");
        match ending {
            "cancel" => assert!(bench.runs.acp_handle(&id).expect("a handle").interrupt(), "{ending}: stopped"),
            marker => mark(&work, marker),
        }
        until("the turn's alert", || !bench.alerts_for(&id).is_empty()).await;
        let alerted = bench.alerts_for(&id);
        assert_eq!(alerted.len(), 1, "{ending}");
        let resident = alerted[0].as_ref().unwrap_or_else(|| panic!("{ending}: the alert carries the session"));
        assert_eq!(resident.background, 0, "{ending}: cleared before the alert");
        assert!(resident.tasks.is_empty(), "{ending}: cleared before the alert");
        let after = bench.resident(&id);
        assert_eq!(after.background, 0, "{ending}: and after it");
        assert!(after.tasks.is_empty());
    }
}

/// A schedule whose previous session is this one waits while the agent holds
/// work for it, and not once the session is idle.
#[tokio::test]
async fn a_session_with_work_in_flight_is_busy_for_a_schedule() {
    let home = tempfile::tempdir().expect("tempdir");
    let bench = bench(home.path());
    let busy = |id: &str| bench.state.providers.schedule_busy(Source::Acp, id);
    assert_eq!(busy("no-such-session"), None);
    let (id, work) = bench.start_waiting(home.path(), "work").await;
    assert!(busy(&id).is_some(), "its turn is under way");
    mark(&work, "turn-ends");
    until("the session idle for a schedule", || busy(&id).is_none()).await;
}
