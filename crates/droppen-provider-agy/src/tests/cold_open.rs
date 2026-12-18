//! A session reopened for a message holds the spawn gate only to take its
//! place: Antigravity is started and the session reloaded outside it, so a
//! reload that takes minutes holds up no other start — another CLI's, or an
//! ACP agent's. The message that reopens the session runs first, one sent
//! meanwhile runs after it, an archive finds the session starting or that
//! message on its way, a stop stops that message's turn, and a reopen given
//! up on leaves nothing behind.

use droppen_provider::{InjectError, Sent};

use super::*;
use crate::AgyRuns;

/// An Antigravity session whose process ended after its first turn: the next
/// message reopens it with `session/load`.
struct Cold {
    providers: Arc<ProviderRegistry>,
    id: String,
    work: PathBuf,
    log: PathBuf,
    _home: tempfile::TempDir,
    _agy: crate::testing::AgyBinGuard,
}

impl Cold {
    async fn new() -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        let bin = home.path().join("bin");
        let work = home.path().join("work");
        std::fs::create_dir_all(&bin).expect("bin");
        std::fs::create_dir_all(&work).expect("work");
        let log = home.path().join("agy-log.jsonl");
        let (_paths, _accounts, providers) = setup_agy_providers(home.path());
        let agy_bin = install_fake_agy(&bin, &log, None);
        let agy = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
        let work_str = work.to_string_lossy().into_owned();
        let id = providers
            .provider::<Agy>()
            .expect("agy provider")
            .run()
            .start(
                providers.gate(),
                StartAt {
                    cwd: &work_str,
                    text: "first turn",
                    options: &SendOptions::default(),
                },
            )
            .await
            .expect("started");
        wait_turn_done(&providers, &id, 1, &log).await;
        let cold = Self {
            providers,
            id,
            work,
            log,
            _home: home,
            _agy: agy,
        };
        cold.runs().handle_for_test(&cold.id).expect("its process").shutdown().await;
        until("the process to go", || cold.agy().run().resident(&cold.id).is_none()).await;
        cold
    }

    fn agy(&self) -> &Agy {
        self.providers.provider::<Agy>().expect("agy provider")
    }

    fn runs(&self) -> &Arc<AgyRuns> {
        &self.agy().runs
    }

    /// Send `text` to the session on a task of its own.
    fn send(&self, text: &str) -> tokio::task::JoinHandle<Result<Sent, InjectError>> {
        let (providers, id, text) = (self.providers.clone(), self.id.clone(), text.to_string());
        tokio::spawn(async move {
            let to = SendTo {
                id: &id,
                text: &text,
                cwd: None,
                options: &SendOptions::default(),
            };
            providers.provider::<Agy>().expect("agy provider").run().send(providers.gate(), to).await
        })
    }

    /// Hold the fake agy's `session/load` until [`Cold::release_load`].
    fn hold_load(&self) {
        std::fs::write(self.work.join("hold_load"), "1").expect("held");
    }

    fn release_load(&self) {
        std::fs::remove_file(self.work.join("hold_load")).expect("released");
    }

    /// End the fake agy's turns on a prompt with `HOLD_TURN` in it.
    fn release_turn(&self) {
        std::fs::write(self.work.join("release_turn"), "1").expect("released");
    }

    /// Whether a message sent to the session's handle is in its line.
    fn handed_over(&self) -> bool {
        self.runs().host.steps().iter().any(|step| step.what == "agent message handed over")
    }

    /// The `session/load`s the fake agy was sent, in order.
    fn loads(&self) -> Vec<serde_json::Value> {
        read_open_events(&self.log)
            .into_iter()
            .filter(|open| open["method"] == "session/load")
            .collect()
    }

    /// The prompts the fake agy ran, in order.
    fn prompts(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|entry| entry["cmd"] == "prompt")
            .map(|entry| entry["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }
}

/// Wait for `what` to hold, polling.
async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Wait for `pid` to be gone: no process, or a zombie.
async fn gone(pid: u32) {
    let zombie = || {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| stat.rsplit_once(')').map(|(_, rest)| rest.trim_start().starts_with('Z')))
            .unwrap_or(false)
    };
    until(&format!("{pid} to go"), || !droppen_base::procs::alive(pid) || zombie()).await;
}

/// While Antigravity reloads the session the gate is free: another start
/// takes it at once. The session reads as starting, an archive is refused,
/// and a second message goes behind the one that reopened the session rather
/// than starting another reload. Once the reload is done, an archive finds
/// the first message on its way; both run, in the order they were sent, on
/// the one process.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_resume_holds_the_spawn_gate_only_to_take_the_sessions_place() {
    let cold = Cold::new().await;
    cold.hold_load();
    let first = cold.send("HOLD_TURN after a while");
    until("session/load", || cold.loads().len() == 1).await;

    let other_start = tokio::time::timeout(Duration::from_secs(1), cold.providers.gate().permit())
        .await
        .expect("another start takes the gate while the session reloads");
    drop(other_start);
    let placed = cold.runs().host.steps();
    assert!(
        placed.iter().any(|step| step.what == "agent placeholder" && step.gate),
        "the place is taken under the gate: {placed:?}"
    );
    assert_eq!(
        cold.agy().run().resident(&cold.id).map(|state| state.phase),
        Some(droppen_provider::Phase::Starting)
    );
    let refused = cold
        .agy()
        .run()
        .archive(cold.providers.gate(), &cold.id)
        .await
        .expect_err("starting, so not archived");
    assert!(refused.contains("in progress"), "{refused}");
    let second = cold.send("and another");
    until("the second message to be in line", || cold.handed_over()).await;
    assert!(!second.is_finished(), "no driver answers it while the session reloads");

    cold.release_load();
    // The first message holds its turn: whenever the archive comes, it finds
    // that message on its way, or running.
    let refused = cold
        .agy()
        .run()
        .archive(cold.providers.gate(), &cold.id)
        .await
        .expect_err("a message is on its way, so not archived");
    assert!(refused.contains("in progress"), "{refused}");
    cold.release_turn();
    for send in [first, second] {
        tokio::time::timeout(Duration::from_secs(20), send)
            .await
            .expect("in time")
            .expect("joined")
            .expect("taken");
    }
    until("both turns", || cold.prompts().len() == 3).await;
    assert_eq!(
        cold.prompts(),
        ["first turn", "HOLD_TURN after a while", "and another"],
        "in the order they were sent"
    );
    let loads = cold.loads();
    assert_eq!(loads.len(), 1, "one reload for both: {loads:?}");
}

/// A stop asked for while the session reloads stops the turn of the message
/// that reopens it, once that turn starts; here Antigravity, which does not
/// stop on `session/cancel`, is ended for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_a_session_reopens_stops_the_turn_of_the_message_that_reopens_it() {
    let cold = Cold::new().await;
    cold.hold_load();
    let first = cold.send("HOLD_TURN stop me");
    until("session/load", || cold.loads().len() == 1).await;
    assert!(cold.agy().run().interrupt(&cold.id), "a stop for a session starting is taken");

    cold.release_load();
    tokio::time::timeout(Duration::from_secs(20), first)
        .await
        .expect("in time")
        .expect("joined")
        .expect("taken");
    let transcript = crate::sessions::store(&cold.runs().host.paths)
        .locate_flat(&cold.id)
        .await
        .expect("its transcript");
    // Well before the fake agy's held turn ends by itself, 15 s on.
    let stopped = tokio::time::timeout(Duration::from_secs(8), async {
        while !std::fs::read_to_string(&transcript)
            .unwrap_or_default()
            .contains("did not stop after cancel; terminated")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    cold.release_turn();
    assert!(stopped.is_ok(), "the stop ended the first turn");
    assert_eq!(cold.prompts(), ["first turn", "HOLD_TURN stop me"]);
}

/// A cold resume whose sender is given up on before the reload is done takes
/// its place with it, and the process it started: nothing is left starting,
/// and the next message reopens the session afresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_resume_given_up_on_leaves_nothing_behind() {
    let cold = Cold::new().await;
    cold.hold_load();
    let send = cold.send("given up on");
    until("session/load", || cold.loads().len() == 1).await;
    let pid = cold.loads()[0]["pid"].as_u64().expect("pid");
    send.abort();
    assert!(send.await.expect_err("given up on").is_cancelled());

    assert!(cold.agy().run().resident(&cold.id).is_none(), "no place is left");
    gone(u32::try_from(pid).expect("a pid")).await;
    drop(
        tokio::time::timeout(Duration::from_secs(1), cold.providers.gate().permit())
            .await
            .expect("the gate is free"),
    );

    cold.release_load();
    tokio::time::timeout(Duration::from_secs(20), cold.send("once more"))
        .await
        .expect("in time")
        .expect("joined")
        .expect("taken");
    until("the turn", || cold.prompts().len() == 2).await;
    assert_eq!(cold.loads().len(), 2, "reopened afresh");
}
