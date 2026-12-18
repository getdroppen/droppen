//! A session reopened for a message — `session/load`, which replays the
//! session's whole history and can take longer than its sender waits — goes
//! on whatever becomes of the request that asked for it. A sender that gives
//! up, as an HTTP client that times out does, leaves the agent loading, and a
//! message sent meanwhile goes to that same process. The message given up on
//! is left out once the session is open: nobody waits for it, and its sender
//! was never told it went. What ends a reopen is the agent's own failure or a
//! fault of the reopen's own, which every message waiting for it is told
//! alike, or the server's end, which takes the agent with it.
//!
//! The stand-in holds `session/load` until the test lets it go
//! ([`HOLD_LOAD`]), so what a test does while the session loads is done while
//! it loads.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

/// Holds the stand-in's `session/load` until [`release`].
const HOLD_LOAD: &str = "FAKE_AGENT_HOLD=session/load=release-load";

/// Let the `session/load` the stand-in in `workdir` holds go.
fn release(workdir: &Path) {
    std::fs::write(workdir.join("release-load"), b"").expect("released");
}

/// From now on the agent `fake` starts with `env`: its idle process for `id`
/// ends, and the next message reopens the session in a new one.
async fn reopen_with(state: &AcpAlone, id: &str, env: &str) {
    let runs = acp_of(state);
    let patch = crate::agents::AcpAgentUpdate {
        name: None.into(),
        command: None.into(),
        args: None.into(),
        env: Some(env.to_string()).into(),
    };
    runs.reconfigure_acp_agent(state.providers.gate(), "fake", &patch)
        .await
        .expect("reconfigured");
    until("the process to go", || runs.acp_handle(id).is_some_and(|handle| !handle.alive())).await;
}

/// The calls of `method` the stand-in in `workdir` was sent, in order.
fn calls(workdir: &Path, method: &str) -> Vec<serde_json::Value> {
    std::fs::read_to_string(workdir.join("agent-calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|call| call["method"] == method)
        .collect()
}

/// Send `text` to `id` on a task of its own, with `options`.
fn sending(state: &AcpAlone, id: &str, text: &str, options: SendOptions) -> tokio::task::JoinHandle<Result<Sent, InjectError>> {
    let (runs, providers, id, text) = (acp_of(state), state.providers.clone(), id.to_string(), text.to_string());
    tokio::spawn(async move { runs.acp_send(providers.gate(), &id, &text, &options).await })
}

/// Send `text` to `id`, and give that up once the agent is loading the
/// session, which it goes on doing until [`release`]: the pid of the process
/// loading it.
async fn given_up_reopen(state: &AcpAlone, id: &str, workdir: &Path, text: &str) -> u32 {
    let send = sending(state, id, text, SendOptions::default());
    until("session/load", || was_sent(workdir, "session/load")).await;
    send.abort();
    let given_up = send.await.expect_err("given up on while the session loads");
    assert!(given_up.is_cancelled(), "{given_up}");
    let loads = calls(workdir, "session/load");
    let pid = loads[0]["pid"].as_u64().expect("the loading process's pid");
    u32::try_from(pid).expect("a pid")
}

/// Whether `pid` runs: there, and no zombie.
fn running(pid: u32) -> bool {
    let zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| stat.rsplit_once(')').map(|(_, rest)| rest.trim_start().starts_with('Z')))
        .unwrap_or(false);
    droppen_base::procs::alive(pid) && !zombie
}

/// A send given up on while its agent reloads the session leaves the agent
/// at it, the session starting with the message on its way, and is not run:
/// once the session is open, nobody waits for it. The next message goes to
/// that same process, which loads the session once and runs it, on the
/// handle that held the session's place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reopen_whose_sender_gives_up_goes_on_and_takes_the_next_message() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let runs = acp_of(&state);
    reopen_with(&state, &id, HOLD_LOAD).await;

    let loading = given_up_reopen(&state, &id, &dir, "first").await;
    assert!(running(loading), "the agent goes on loading the session");
    let placeholder = runs.acp_handle(&id).expect("the session's placeholder");
    assert!(placeholder.alive() && placeholder.busy(), "starting, with the message on its way");

    let second = sending(&state, &id, "second", SendOptions::default());
    until("the second message on its way", || placeholder.counters().0.load(Ordering::Acquire) == 2).await;
    release(&dir);
    tokio::time::timeout(Duration::from_secs(30), second)
        .await
        .expect("in time")
        .expect("joined")
        .expect("taken");
    until("the turns to be over", || {
        prompts(&dir).len() >= 2 && runs.acp_handle(&id).is_some_and(|handle| !handle.busy())
    })
    .await;
    assert_eq!(prompts(&dir), ["hello", "second"], "the message given up on is left out");
    let loads = calls(&dir, "session/load");
    assert_eq!(loads.len(), 1, "one reopen: {loads:#?}");
    let prompted = calls(&dir, "session/prompt");
    assert!(
        prompted[1..].iter().all(|call| call["pid"] == loads[0]["pid"]),
        "on the process that loaded it, which went on: {prompted:#?}"
    );
    assert!(
        runs.acp_handle(&id).is_some_and(|handle| handle.shares(&placeholder.shared())),
        "the placeholder is the session's handle now"
    );
}

/// An archive while a reopen given up on still loads the session is refused,
/// as for any session with a message on its way, and leaves the reopen be.
/// Once the session is open, that message is left out, and the archive goes
/// through, ends the process, and leaves nothing of it behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archive_waits_out_a_reopen_given_up_on_and_leaves_nothing_behind() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();
    reopen_with(&state, &id, HOLD_LOAD).await;

    let loading = given_up_reopen(&state, &id, &dir, "first").await;
    let refused = runs.archive_acp(gate, &id).await.expect_err("a message is on its way");
    assert!(refused.contains("is running or has queued messages"), "{refused}");
    assert!(running(loading), "the refusal leaves the reopen be");
    assert!(!dir.join("release-load").exists(), "refused while the session loads");

    release(&dir);
    until("the session open, with nothing to run", || {
        runs.acp_handle(&id).is_some_and(|handle| handle.alive() && !handle.busy())
    })
    .await;
    runs.archive_acp(gate, &id).await.expect("archived");
    gone(loading).await;
    assert!(runs.acp_handle(&id).is_none(), "no handle is left");
    assert_eq!(calls(&dir, "session/load").len(), 1);
    assert_eq!(prompts(&dir), ["hello"], "the message given up on never ran");
}

/// The server's end takes a reopen given up on with it: the process loading
/// the session goes, and so does what that process started. The server's
/// main future ends on its signal, as it does on a stop, and its runtime
/// goes, with the reopen's task: nothing of the reopen outlives that.
#[test]
fn a_reopen_given_up_on_ends_with_the_server() {
    let home = tempfile::tempdir().expect("tempdir");
    let server = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("the server's runtime");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (state, loading, child) = server.block_on(async {
        let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
        reopen_with(&state, &id, &format!("{HOLD_LOAD}\nFAKE_AGENT_SPAWN_STARTUP_CHILD=1")).await;
        let loading = given_up_reopen(&state, &id, &dir, "first").await;
        let pid_file = dir.join("acp-startup-child-pid.txt");
        until("the agent's child", || pid_file.exists()).await;
        let child: u32 = std::fs::read_to_string(&pid_file).expect("pid").trim().parse().expect("a pid");
        assert!(running(loading) && running(child), "both run while the session loads");
        assert!(
            acp_of(&state).acp_handle(&id).is_some_and(|handle| handle.alive()),
            "the session is still starting"
        );
        (state, loading, child)
    });
    let _ = stop.send(());
    server.block_on(async {
        let _ = stopped.await;
    });
    server.shutdown_timeout(Duration::from_secs(5));
    let after = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    after.block_on(async move {
        gone(loading).await;
        gone(child).await;
        // The providers outlive the runtime, as the server's do its own.
        drop(state);
    });
}

/// A reopen that fails, here because the agent dies while it loads the
/// session, takes its placeholder out of the map, putting back the handle it
/// stood in for, and every message waiting for it is told why at once: none
/// is left waiting, and none starts the agent again for a load that ended
/// that way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reopen_that_fails_tells_every_message_waiting_for_it_why() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let runs = acp_of(&state);
    reopen_with(&state, &id, HOLD_LOAD).await;
    let before = runs.acp_handle(&id).expect("the ended process's handle");

    let loading = given_up_reopen(&state, &id, &dir, "first").await;
    let placeholder = runs.acp_handle(&id).expect("the session's placeholder");
    assert!(!placeholder.shares(&before.shared()));
    let waiting = sending(&state, &id, "second", SendOptions::default());
    until("the second message on its way", || placeholder.counters().0.load(Ordering::Acquire) == 2).await;

    // SAFETY: `kill` takes a pid and a signal and touches no memory; the pid
    // is the stand-in's, which this test started and has not reaped.
    unsafe { libc::kill(loading as libc::pid_t, libc::SIGKILL) };
    let failed = tokio::time::timeout(Duration::from_secs(20), waiting)
        .await
        .expect("not left waiting")
        .expect("joined")
        .expect_err("the reopen failed");
    assert!(failed.to_string().starts_with("cannot start fake"), "{failed}");
    until("the placeholder to go", || {
        runs.acp_handle(&id).is_some_and(|handle| handle.shares(&before.shared()))
    })
    .await;
    assert!(!runs.acp_handle(&id).expect("the handle it stood in for").alive());
    assert_eq!(calls(&dir, "session/load").len(), 1, "the agent was not started again");
    gone(loading).await;
}

/// A spawn decoration that, once armed, looks the extra MCP servers up only
/// to panic, when the test says: a reopen with a fault of its own, after its
/// agent has started.
#[derive(Default)]
struct PanicsOnReopen {
    armed: AtomicBool,
    entered: tokio::sync::Notify,
    fault: tokio::sync::Notify,
}

impl SpawnDecoration for PanicsOnReopen {
    fn decorate<'a>(&'a self, _source: Source, _id: &'a str, _env: &'a mut droppen_base::process_env::Env) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    fn extra_mcp_servers<'a>(&'a self, _source: Source, _id: &'a str, _agent: &'a str) -> BoxFuture<'a, droppen_provider::ExtraMcp> {
        Box::pin(async move {
            if self.armed.load(Ordering::Acquire) {
                self.entered.notify_one();
                self.fault.notified().await;
                panic!("a stand-in fault while the session reopens");
            }
            droppen_provider::ExtraMcp::default()
        })
    }
}

/// A reopen that panics before its driver has the session tells the message
/// that started it and both sent after it the same: that it stopped. None is
/// left waiting, the handle it stood in for is back, and the agent it started
/// goes, with what that started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reopen_that_panics_tells_every_message_waiting_for_it_the_same() {
    let home = tempfile::tempdir().expect("tempdir");
    let base = droppen_provider::testing::injection_registry(home.path());
    let decoration = Arc::new(PanicsOnReopen::default());
    let injections = droppen_provider::testing::injection_registry_on(base.host.clone(), base.instance.clone(), decoration.clone());
    let state = AcpAlone {
        paths: base.host.paths.clone(),
        providers: droppen_provider::ProviderRegistry::new(injections, acp_only),
    };
    let runs = acp_of(&state);
    configure_fake(&state.paths, home.path(), "fake", "");
    let dir = workdirs(home.path(), &["work"]).remove(0);
    let id = runs
        .acp_start(state.providers.gate(), "fake", &dir.to_string_lossy(), "hello", &SendOptions::default())
        .await
        .expect("started");
    until("the turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
    reopen_with(&state, &id, "FAKE_AGENT_SPAWN_STARTUP_CHILD=1").await;
    let before = runs.acp_handle(&id).expect("the ended process's handle");
    decoration.armed.store(true, Ordering::Release);

    let first = sending(&state, &id, "first", SendOptions::default());
    tokio::time::timeout(Duration::from_secs(20), decoration.entered.notified())
        .await
        .expect("the reopen is under way");
    let placeholder = runs.acp_handle(&id).expect("the session's placeholder");
    let pid_file = dir.join("acp-startup-child-pid.txt");
    until("the reopen's agent", || pid_file.exists()).await;
    let child: u32 = std::fs::read_to_string(&pid_file).expect("pid").trim().parse().expect("a pid");
    let followers = [
        sending(&state, &id, "second", SendOptions::default()),
        sending(&state, &id, "third", SendOptions::default()),
    ];
    until("three messages on their way", || placeholder.counters().0.load(Ordering::Acquire) == 3).await;

    decoration.fault.notify_one();
    let mut told = Vec::new();
    for send in [first].into_iter().chain(followers) {
        let error = tokio::time::timeout(Duration::from_secs(20), send)
            .await
            .expect("not left waiting")
            .expect("joined")
            .expect_err("the reopen stopped");
        told.push(error.to_string());
    }
    assert!(told[0].contains("the start of fake stopped unexpectedly"), "{told:?}");
    assert!(told.iter().all(|error| *error == told[0]), "each is told the same: {told:?}");
    until("the placeholder to go", || {
        runs.acp_handle(&id).is_some_and(|handle| handle.shares(&before.shared()))
    })
    .await;
    assert!(calls(&dir, "session/load").is_empty(), "the session was never asked for");
    gone(child).await;
}

/// The stored picks a reopen finds stale are cleared once the session is
/// open, as the resume read them — not as they are by then: a pick saved
/// while the session reopened is compared against what was read, and kept
/// ([`droppen_provider::PermissionPicks::clear_stale_picks`]).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reopen_clears_the_stale_picks_it_read_as_it_read_them() {
    #[derive(Default)]
    struct Cleared(std::sync::Mutex<Vec<(Source, String, droppen_provider::StalePicks)>>);
    impl droppen_provider::PermissionPicks for Cleared {
        fn fell_back(&self, _source: Source, _id: &str, _permission: &str) {}
        fn clear_stale_picks(&self, source: Source, id: &str, stale: &droppen_provider::StalePicks) {
            self.0.lock().unwrap().push((source, id.to_string(), stale.clone()));
        }
    }

    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let runs = acp_of(&state);
    let cleared = Arc::new(Cleared::default());
    runs.host.attach_picks(cleared.clone());
    reopen_with(&state, &id, HOLD_LOAD).await;

    let stored = SendOptions {
        picks: droppen_provider::Picks {
            model: Some("removed-stale-model".into()),
            effort: None,
            permission: None,
        },
        ..SendOptions::default()
    };
    let send = sending(&state, &id, "with a stale model", stored);
    until("session/load", || was_sent(&dir, "session/load")).await;
    assert!(cleared.0.lock().unwrap().is_empty(), "nothing is cleared while the session loads");
    release(&dir);
    tokio::time::timeout(Duration::from_secs(30), send)
        .await
        .expect("in time")
        .expect("joined")
        .expect("taken");
    let stale = droppen_provider::StalePicks {
        model: Some("removed-stale-model".into()),
        ..droppen_provider::StalePicks::default()
    };
    assert_eq!(cleared.0.lock().unwrap().as_slice(), &[(Source::Acp, id.clone(), stale)]);
}
