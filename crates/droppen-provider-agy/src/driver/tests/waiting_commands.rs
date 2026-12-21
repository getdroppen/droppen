//! The commands a turn waits on: Antigravity holds its turn open while a
//! command it moved to the background runs, and the session reports that
//! command as a background task once the command's own wait has run out.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_provider::common::ResidentState;
use droppen_provider::testing::TurnAlerts;
use droppen_provider::{Phase, Provider, ProviderRegistry, SendOptions, SendTo, StartAt};
use droppen_sessions::delivery::ReceiptStatus;
use droppen_sessions::Source;

use super::{agy_store, claim_receipt, install_driver_fake_agy, receipt_status, setup_providers, wait_for};
use crate::Agy;

/// The feeds the drivers poked, by key, since the last take.
#[derive(Default)]
struct Pokes(Mutex<Vec<String>>);

impl Pokes {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().expect("pokes"))
    }
}

impl droppen_provider::SessionFeeds for Pokes {
    fn poke(&self, key: &str) {
        self.0.lock().expect("pokes").push(key.to_string());
    }
}

impl droppen_http::refresh::RefreshSink for Pokes {
    fn request_refresh(&self, _expected: Option<(&dyn std::fmt::Display, &str)>) {}

    fn publish(&self, _frame: String) {}
}

/// A home with the stand-in `agy` on it: the providers, the alerts every
/// turn's end goes to, the feeds poked, the bin guard and the home, dropped
/// in that order.
struct Bench {
    providers: Arc<ProviderRegistry>,
    alerts: Arc<TurnAlerts>,
    pokes: Arc<Pokes>,
    _bin: crate::testing::AgyBinGuard,
    home: tempfile::TempDir,
}

fn bench() -> Bench {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let agy_bin = install_driver_fake_agy(&bin, &home.path().join("agy-log.jsonl"), None);
    let guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
    let (_paths, _accounts, providers, alerts) = setup_providers(home.path(), Duration::from_secs(5));
    let pokes = Arc::new(Pokes::default());
    providers
        .injections()
        .host
        .attach_listeners(pokes.clone(), droppen_http::refresh::Refresh::new(pokes.clone()));
    Bench {
        providers,
        alerts,
        pokes,
        _bin: guard,
        home,
    }
}

impl Bench {
    fn agy(&self) -> &Agy {
        self.providers.provider::<Agy>().expect("agy")
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.home.path().join("agy-log.jsonl")).unwrap_or_default()
    }

    /// Start a session in `dir` on a turn that waits on a command, and wait
    /// until the turn has said its one character: the command's call came in
    /// before it.
    async fn start_waiting(&self, dir: &str) -> (String, PathBuf) {
        let work = self.home.path().join(dir);
        std::fs::create_dir_all(&work).expect("work");
        let id = self
            .agy()
            .run()
            .start(
                self.providers.gate(),
                StartAt {
                    cwd: &work.to_string_lossy(),
                    text: "WAIT_COMMAND build it",
                    options: &SendOptions::default(),
                },
            )
            .await
            .expect("start");
        let paths = self.providers.injections().host.paths.clone();
        let transcript = agy_store(&paths).locate_flat(&id).await.expect("transcript");
        wait_for("the turn's one character", || {
            std::fs::read_to_string(&transcript).is_ok_and(|raw| raw.contains('\u{b7}'))
        })
        .await;
        (id, work)
    }

    fn resident(&self, id: &str) -> Option<ResidentState> {
        self.agy().run().resident(id)
    }

    /// Send `text` to `id` as the client's message `client`: it waits in the
    /// queue while the turn runs.
    async fn queue(&self, id: &str, client: &str, text: &str) {
        let qid = claim_receipt(&self.providers, client, Some(id));
        let sent = self
            .agy()
            .run()
            .send(
                self.providers.gate(),
                SendTo {
                    id,
                    text,
                    cwd: None,
                    options: &SendOptions {
                        message_id: Some(qid),
                        ..SendOptions::default()
                    },
                },
            )
            .await
            .expect("queued");
        assert!(sent.queued);
        assert_eq!(receipt_status(&self.providers, id, client), Some(ReceiptStatus::Queued));
    }

    /// The ids of the tasks `id` lists.
    fn task_ids(&self, id: &str) -> Vec<String> {
        self.resident(id).map(|state| state.tasks.into_iter().map(|task| task.id).collect()).unwrap_or_default()
    }

    /// Wait until the command is reported.
    async fn until_reported(&self, id: &str) {
        wait_for("the command reported", || self.resident(id).is_some_and(|state| state.background == 1)).await;
    }

    /// The resident the last turn-end alert for `id` carried.
    fn alerted(&self, id: &str) -> Option<droppen_sessions::ResidentInfo> {
        self.alerts
            .seen()
            .into_iter()
            .rfind(|(source, alerted, _)| *source == Source::Agy && alerted == id)
            .expect("a turn-end alert")
            .2
    }

    fn alerts_for(&self, id: &str) -> usize {
        self.alerts.seen().iter().filter(|(_, alerted, _)| alerted == id).count()
    }
}

fn mark(work: &Path, name: &str) {
    std::fs::write(work.join(name), "1").expect("marker");
}

#[tokio::test]
async fn a_command_the_turn_waits_on_is_reported_past_its_wait_until_it_ends() {
    let bench = bench();
    let (id, work) = bench.start_waiting("work").await;

    // Its own wait is 1.5 s: not reported before it runs out.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let early = bench.resident(&id).expect("resident");
    assert_eq!(early.phase, Phase::Working);
    assert_eq!(early.background, 0, "not before its wait runs out");
    assert!(early.tasks.is_empty());
    bench.pokes.take();

    bench.until_reported(&id).await;
    let feed = bench.providers.injections().host.key_of(Source::Agy, &id);
    wait_for("the feed poked", || bench.pokes.take().contains(&feed)).await;
    let state = bench.resident(&id).expect("resident");
    assert_eq!(state.phase, Phase::Working, "the turn is still in flight");
    assert_eq!(state.tasks.len(), 1, "the read and MCP calls that never end are not listed");
    let task = &state.tasks[0];
    assert_eq!(task.id, "cmd-1");
    assert_eq!(task.tool_use_id.as_ref().map(String::as_str), Some("cmd-1"));
    assert_eq!(task.description.as_ref().map(String::as_str), Some("wait for the build"));
    assert_eq!(task.task_type.as_ref().map(String::as_str), Some("local_bash"));
    assert!(task.started_at.as_ref().is_some());

    // A message sent meanwhile waits in the queue: the turn is not over.
    bench.queue(&id, "client-next", "the next message").await;
    let state = bench.resident(&id).expect("resident");
    assert_eq!((state.queued, state.background), (1, 1));
    assert!(!bench.log().contains("the next message"), "not handed to the agent");

    // The command ends inside the turn: it goes, and the turn runs on.
    mark(&work, "command_ends");
    wait_for("the command gone", || bench.resident(&id).is_some_and(|state| state.background == 0)).await;
    let state = bench.resident(&id).expect("resident");
    assert_eq!(state.phase, Phase::Working);
    assert!(state.tasks.is_empty());
    assert_eq!(state.queued, 1);

    mark(&work, "turn_ends");
    wait_for("the next message ran", || {
        receipt_status(&bench.providers, &id, "client-next") == Some(ReceiptStatus::Sent)
            && bench.resident(&id).is_some_and(|state| state.phase == Phase::Idle)
    })
    .await;
    assert!(bench.log().contains("the next message"));
    bench.agy().agy_runs().handle_for_test(&id).expect("handle").shutdown().await;
}

/// However the turn ends — answered, failed, cancelled, its process gone or
/// stopped by force — the command it waited on is gone from the session
/// before anything is told the turn ended: the turn's alert, which the
/// status receipts, Web Push and the idle check read, says no background
/// work.
#[tokio::test]
async fn a_turn_that_ends_drops_its_commands_before_its_end_is_told() {
    let bench = bench();
    for ending in ["turn_ends", "turn_fails", "cancel", "agent_exits", "force"] {
        let (id, work) = bench.start_waiting(ending).await;
        bench.until_reported(&id).await;
        assert_eq!(bench.alerts_for(&id), 0, "{ending}: the turn is still in flight");
        match ending {
            "cancel" => assert!(bench.agy().run().interrupt(&id), "{ending}: stopped"),
            "force" => {
                // The agent ignores the cancel; a second stop ends its process.
                mark(&work, "ignore_cancel");
                assert!(bench.agy().run().interrupt(&id), "{ending}: asked to stop");
                assert!(bench.agy().run().interrupt(&id), "{ending}: stopped by force");
            }
            marker => mark(&work, marker),
        }
        wait_for("the turn's alert", || bench.alerts_for(&id) == 1).await;
        let resident = bench.alerted(&id).unwrap_or_else(|| panic!("{ending}: the alert carries the session"));
        assert_eq!(resident.background, 0, "{ending}: cleared before the alert");
        assert!(resident.tasks.is_empty(), "{ending}: cleared before the alert");
        if let Some(after) = bench.resident(&id) {
            assert_eq!(after.background, 0, "{ending}: and after it");
            assert!(after.tasks.is_empty());
        }
        if let Some(handle) = bench.agy().agy_runs().handle_for_test(&id) {
            handle.shutdown().await;
        }
    }
}

/// Antigravity reports its MCP tool calls as `execute` too. One the turn
/// waits on past its wait is not a command: it is not listed or counted,
/// though it was due before the command and never ends.
#[tokio::test]
async fn an_mcp_tool_call_the_turn_waits_on_is_not_reported() {
    let bench = bench();
    let (id, work) = bench.start_waiting("mcp").await;
    wait_for("the command reported", || bench.task_ids(&id).iter().any(|task| task == "cmd-1")).await;
    assert_eq!(bench.task_ids(&id), ["cmd-1"]);
    assert_eq!(bench.resident(&id).expect("resident").background, 1);

    mark(&work, "command_ends");
    wait_for("the command gone", || bench.task_ids(&id).is_empty()).await;
    let state = bench.resident(&id).expect("resident");
    assert_eq!((state.phase, state.background), (Phase::Working, 0), "the MCP call still open is not waited on");

    mark(&work, "turn_ends");
    wait_for("the turn's alert", || bench.alerts_for(&id) == 1).await;
    bench.agy().agy_runs().handle_for_test(&id).expect("handle").shutdown().await;
}

/// A driver stopped outright with a turn in flight and a message queued fails
/// the message and tells that: the command the turn waited on is gone before
/// it does.
#[tokio::test]
async fn a_driver_stopped_with_a_message_queued_drops_its_commands_before_it_tells() {
    let bench = bench();
    let (id, _work) = bench.start_waiting("stopped").await;
    bench.until_reported(&id).await;
    bench.queue(&id, "client-next", "the next message").await;
    assert_eq!(bench.alerts_for(&id), 0);

    bench.agy().agy_runs().handle_for_test(&id).expect("handle").shutdown().await;
    assert_eq!(bench.alerts_for(&id), 1, "the failed message is told");
    let resident = bench.alerted(&id).expect("the alert carries the session");
    assert_eq!(resident.background, 0, "cleared before the alert");
    assert!(resident.tasks.is_empty(), "cleared before the alert");
    assert_eq!(receipt_status(&bench.providers, &id, "client-next"), Some(ReceiptStatus::Failed));
}
