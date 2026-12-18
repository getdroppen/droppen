//! A session reopened for a message — `session/load`, which replays the
//! session's whole history and can take longer than its sender waits — goes
//! on whatever becomes of the request that asked for it. A sender that gives
//! up, as an HTTP client that times out does, leaves the agent loading, and a
//! message sent meanwhile goes to that same process. What ends a reopen is
//! the agent's own failure, which every message waiting for it is told, or
//! the server's end, which takes the agent with it.

use std::sync::atomic::Ordering;

use super::*;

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

/// Send `text` to `id` on a task of its own, and give that up once the
/// agent is loading the session: the pid of the process loading it.
async fn given_up_reopen(state: &AcpAlone, id: &str, workdir: &Path, text: &str) -> u32 {
    let sending = tokio::spawn({
        let (runs, providers, id, text) = (acp_of(state), state.providers.clone(), id.to_string(), text.to_string());
        async move { runs.acp_send(providers.gate(), &id, &text, &SendOptions::default()).await }
    });
    until("session/load", || was_sent(workdir, "session/load")).await;
    sending.abort();
    let _ = sending.await;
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
/// at it, the session starting with the message on its way. The next message
/// goes to that same process, which loads the session once and runs both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reopen_whose_sender_gives_up_goes_on_and_takes_the_next_message() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let runs = acp_of(&state);
    reopen_with(&state, &id, "FAKE_AGENT_SLOW=session/load=3").await;

    let loading = given_up_reopen(&state, &id, &dir, "first").await;
    assert!(running(loading), "the agent goes on loading the session");
    assert!(
        runs.acp_handle(&id).is_some_and(|handle| handle.alive() && handle.busy()),
        "the session is still starting, with the message on its way"
    );

    tokio::time::timeout(
        Duration::from_secs(30),
        runs.acp_send(state.providers.gate(), &id, "second", &SendOptions::default()),
    )
    .await
    .expect("in time")
    .expect("taken");
    until("both turns", || {
        prompts(&dir).len() == 3 && runs.acp_handle(&id).is_some_and(|handle| !handle.busy())
    })
    .await;
    assert_eq!(prompts(&dir), ["hello", "first", "second"]);
    let loads = calls(&dir, "session/load");
    assert_eq!(loads.len(), 1, "one reopen: {loads:#?}");
    let prompted = calls(&dir, "session/prompt");
    assert!(
        prompted[1..].iter().all(|call| call["pid"] == loads[0]["pid"]),
        "both on the process that loaded it: {prompted:#?}"
    );
}

/// An archive while a reopen given up on still loads the session is refused,
/// as for any session with a message on its way, and leaves the reopen be.
/// Once that message's turn is over the archive goes through, ends the
/// process, and leaves nothing of it behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archive_waits_out_a_reopen_given_up_on_and_leaves_nothing_behind() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();
    reopen_with(&state, &id, "FAKE_AGENT_SLOW=session/load=3").await;

    let loading = given_up_reopen(&state, &id, &dir, "first").await;
    let refused = runs.archive_acp(gate, &id).await.expect_err("a message is on its way");
    assert!(refused.contains("is running or has queued messages"), "{refused}");
    assert!(running(loading), "the refusal leaves the reopen be");

    until("the reopened turn", || {
        prompts(&dir).len() == 2 && runs.acp_handle(&id).is_some_and(|handle| !handle.busy())
    })
    .await;
    runs.archive_acp(gate, &id).await.expect("archived");
    gone(loading).await;
    assert!(runs.acp_handle(&id).is_none(), "no handle is left");
    assert_eq!(calls(&dir, "session/load").len(), 1);
}

/// The server's end takes a reopen given up on with it: the process loading
/// the session goes, and so does what that process started. A reopen runs on
/// the server's runtime, and nothing of it outlives that.
#[test]
fn a_reopen_given_up_on_ends_with_the_server() {
    let home = tempfile::tempdir().expect("tempdir");
    let server = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("the server's runtime");
    let (loading, child) = server.block_on(async {
        let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
        reopen_with(&state, &id, "FAKE_AGENT_SLOW=session/load=600\nFAKE_AGENT_SPAWN_STARTUP_CHILD=1").await;
        let loading = given_up_reopen(&state, &id, &dir, "first").await;
        let pid_file = dir.join("acp-startup-child-pid.txt");
        until("the agent's child", || pid_file.exists()).await;
        let child: u32 = std::fs::read_to_string(&pid_file).expect("pid").trim().parse().expect("a pid");
        assert!(running(loading) && running(child), "both run while the session loads");
        assert!(
            acp_of(&state).acp_handle(&id).is_some_and(|handle| handle.alive()),
            "the session is still starting"
        );
        (loading, child)
    });
    server.shutdown_timeout(Duration::from_secs(5));
    let after = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    after.block_on(async {
        gone(loading).await;
        gone(child).await;
    });
}

/// A reopen that fails, here because the agent dies while it loads the
/// session, takes its placeholder out of the map, and every message waiting
/// for it is told why at once: none is left waiting, and none starts the
/// agent again for a load that ended that way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reopen_that_fails_tells_every_message_waiting_for_it_why() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let runs = acp_of(&state);
    reopen_with(&state, &id, "FAKE_AGENT_SLOW=session/load=600").await;

    let loading = given_up_reopen(&state, &id, &dir, "first").await;
    let placeholder = runs.acp_handle(&id).expect("the session's placeholder");
    let waiting = tokio::spawn({
        let (runs, providers, id) = (runs.clone(), state.providers.clone(), id.clone());
        async move { runs.acp_send(providers.gate(), &id, "second", &SendOptions::default()).await }
    });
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
    assert!(runs.acp_handle(&id).is_none_or(|handle| !handle.alive()), "its placeholder is gone");
    assert_eq!(calls(&dir, "session/load").len(), 1, "the agent was not started again");
    gone(loading).await;
}
