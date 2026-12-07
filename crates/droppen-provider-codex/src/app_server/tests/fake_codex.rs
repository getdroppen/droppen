//! End-to-end tests driving `tests/support/fake_codex.py` through `CodexRuns`.

use super::*;

/// A registry whose `codex` is `tests/support/fake_codex.py`, which logs
/// every line it reads to `codex-stdin.jsonl` in its working directory.
/// `home` becomes the test root the fake insists on; the guard puts the
/// child `PATH` back when it goes.
fn fake_codex_registry(home: &std::path::Path, instance: &str) -> (droppen_base::process_env::ChildPathGuard, Arc<InjectionRegistry>) {
    let guard = droppen_base::process_env::ChildPathGuard::take();
    // The stand-in app server runs only under a test root.
    std::fs::write(home.join(".rh-test-root"), b"").expect("test root");
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let codex = bin.join("codex");
    let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fake_codex.py");
    std::fs::write(&codex, format!("#!/bin/sh\nexec python3 {fake} \"$@\"\n")).expect("codex");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let path = format!("{}:{}", bin.display(), droppen_base::process_env::child_path());
    droppen_base::process_env::set_child_path(Some(path));
    let paths = Arc::new(Paths::new(home.into()));
    let dirs = InstanceDirs::new(&paths.data_dir(), instance).unwrap();
    dirs.create().unwrap();
    let accounts = Arc::new(droppen_accounts::store::AccountsStore::new(paths.clone(), logins()));
    let quota = Arc::new(droppen_accounts::quota::QuotaCache::new(paths.clone(), logins()));
    let decoration = droppen_provider::testing::no_decoration();
    (guard, InjectionRegistry::new(paths, &dirs, accounts, quota, decoration))
}

/// The Codex runs `providers` hold.
pub(super) fn codex(providers: &droppen_provider::ProviderRegistry) -> &Arc<CodexRuns> {
    providers.provider::<Codex>().expect("Codex").runs()
}

/// A step of a spawn, as [`droppen_provider::testing::Step`] records it.
fn step(what: &'static str, gate: bool, claim: Option<bool>) -> droppen_provider::testing::Step {
    droppen_provider::testing::Step { what, gate, claim }
}

/// The spawn gate only reserves a Codex session; its app server starts
/// outside it. A new thread takes the gate only to take its permit, and is
/// claimed once the app server has named it. A thread this server has no process for is
/// reserved under the gate, then claimed and started outside it. A process
/// retired for another account is retired outside the gate too, and lets
/// its claim go before it answers. An unloaded session is claimed under the
/// gate and archived with `codex archive` outside it, and the claim goes first.
/// A resume the app server answers with another thread lets its claim go
/// before the app server's stdin closes.
#[tokio::test]
async fn codex_reserves_under_the_gate_and_starts_and_retires_outside_it() {
    const RESUMED: &str = "0199c1a1-0000-4000-8000-000000000001";
    const UNLOADED: &str = "0199c1a1-0000-4000-8000-000000000002";
    const MISMATCHED: &str = "0199c1a1-0000-4000-8000-000000000003";
    const OTHER: &str = "0199c1a1-0000-4000-8000-000000000004";
    let home = tempfile::tempdir().expect("tempdir");
    let (_path, registry) = fake_codex_registry(home.path(), "codex-steps");
    let providers = codex_only(&registry);
    let gate = providers.gate();
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    let work = work.to_string_lossy().into_owned();
    let plain = SendOptions::default();

    let (id, _) = codex(&providers).codex_deliver(gate, None, Some(&work), "hello", &plain, None).await.expect("a new thread");
    assert_eq!(
        registry.host.steps(),
        [
            step("codex started", false, None),
            step("codex thread", false, Some(true)),
            step("codex mapped", false, Some(true)),
        ]
    );
    assert!(!registry.host.gate_held());
    assert!(registry.host.claim_held(Source::Codex, &id), "the driver holds the claim");

    for _ in 0..500 {
        if codex(&providers).codex_handle(&id).is_some_and(|handle| !handle.busy()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let other = CodexAccount {
        id: "another".to_string(),
        launch: droppen_accounts::store::AccountLaunch {
            provider: AccountProvider::Codex,
            env: vec![],
            codex_args: vec![],
        },
    };
    codex(&providers).codex_deliver(gate, Some(&id), Some(&work), "again", &plain, Some(other))
        .await
        .expect("resumed under the other account");
    assert_eq!(
        registry.host.steps()[3..],
        [
            // The old process still holds the session until it retires.
            step("codex reserved", true, Some(true)),
            step("codex retired", false, Some(false)),
            step("codex started", false, Some(true)),
            step("codex thread", false, Some(true)),
            step("codex mapped", false, Some(true)),
        ]
    );

    codex(&providers).codex_deliver(gate, Some(RESUMED), Some(&work), "resume", &plain, None).await.expect("resumed");
    assert_eq!(
        registry.host.steps()[8..],
        [
            step("codex reserved", true, Some(false)),
            step("codex started", false, Some(true)),
            step("codex thread", false, Some(true)),
            step("codex mapped", false, Some(true)),
        ]
    );

    codex(&providers).archive_codex(gate, UNLOADED).await.expect("archived");
    assert_eq!(registry.host.steps()[12..], [step("codex archive", false, Some(true))]);
    assert!(!registry.host.gate_held());
    assert!(!registry.host.claim_held(Source::Codex, UNLOADED), "the claim went with the archive");

    let elsewhere = home.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("elsewhere");
    std::fs::write(elsewhere.join("resume-thread.txt"), OTHER).expect("resume answer");
    let elsewhere = elsewhere.to_string_lossy().into_owned();
    let refused = codex(&providers).codex_deliver(gate, Some(MISMATCHED), Some(&elsewhere), "resume", &plain, None)
        .await
        .expect_err("another thread is refused");
    assert_eq!(refused.to_string(), "Codex resumed a different thread");
    assert_eq!(
        registry.host.steps()[13..],
        [
            step("codex reserved", true, Some(false)),
            step("codex started", false, Some(true)),
            step("codex setup failed", false, Some(false)),
        ]
    );
    assert!(!registry.host.gate_held());
    assert!(!registry.host.claim_held(Source::Codex, MISMATCHED));

    for thread in [id.as_str(), RESUMED] {
        if let Some(handle) = codex(&providers).codex_handle(thread) {
            for _ in 0..500 {
                if !handle.busy() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            retire(&handle).await.expect("retired");
        }
    }
}

/// A scratch home for the tests of a start outside the gate: the fake
/// codex's registry and providers, and its working directory.
fn unheld(name: &str) -> (tempfile::TempDir, droppen_base::process_env::ChildPathGuard, Arc<InjectionRegistry>, Arc<droppen_provider::ProviderRegistry>, std::path::PathBuf) {
    let home = tempfile::tempdir().expect("tempdir");
    let (path, registry) = fake_codex_registry(home.path(), name);
    let providers = codex_only(&registry);
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    (home, path, registry, providers, work)
}

/// Wait until the steps taken so far include `what` `times` times.
async fn wait_for_step(registry: &InjectionRegistry, what: &str, times: usize) {
    for _ in 0..1000 {
        if registry.host.steps().iter().filter(|step| step.what == what).count() >= times {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no {what:?} ({times}) in {:?}", registry.host.steps());
}

/// Every app server's `turn/start` and `turn/steer` texts, as codex read them, in order.
fn sent_texts(work: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(work.join("codex-stdin.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("json"))
        .filter(|request| matches!(request["method"].as_str(), Some("turn/start" | "turn/steer")))
        .filter_map(|request| request["params"]["input"][0]["text"].as_str().map(str::to_owned))
        .collect()
}

/// Retire every app server the test left running.
async fn retire_all(runs: &CodexRuns, ids: &[&str]) {
    for id in ids {
        if let Some(handle) = runs.codex_handle(id).filter(Handle::alive) {
            for _ in 0..500 {
                if !handle.busy() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            retire(&handle).await.expect("retired");
        }
    }
}

/// An app server resuming a thread starts outside the spawn gate: another
/// send takes the gate while it is held at its first answer. The session is
/// reserved meanwhile, as starting, and a second message for it waits for
/// that app server rather than starting another: one start, both messages
/// delivered, in the order they were sent.
#[tokio::test]
async fn a_codex_start_holds_no_gate_and_takes_what_is_sent_to_it_meanwhile() {
    const RESUMED: &str = "0199c1a1-0000-4000-8000-000000000005";
    let (_home, _path, registry, providers, work) = unheld("codex-unheld");
    std::fs::write(work.join("init-hold"), "").expect("hold");
    let runs = codex(&providers).clone();
    let send = |text: &'static str| {
        let (runs, providers, work) = (runs.clone(), providers.clone(), work.to_string_lossy().into_owned());
        tokio::spawn(async move { runs.codex_deliver(providers.gate(), Some(RESUMED), Some(&work), text, &SendOptions::default(), None).await })
    };
    let first = send("first");
    wait_for_step(&registry, "codex started", 1).await;
    assert!(!registry.host.gate_held(), "the start holds no gate");
    drop(tokio::time::timeout(Duration::from_secs(1), providers.gate().permit()).await.expect("another send takes the gate meanwhile"));
    assert_eq!(runs.codex_handle(RESUMED).expect("reserved").state().phase, Phase::Starting);

    let second = send("second");
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    std::fs::remove_file(work.join("init-hold")).expect("release");
    first.await.expect("joined").expect("the first is delivered");
    second.await.expect("joined").expect("the second is delivered");
    assert_eq!(registry.host.steps().iter().filter(|step| step.what == "codex started").count(), 1, "one app server");
    for _ in 0..500 {
        if sent_texts(&work).len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sent_texts(&work), ["first", "second"]);
    retire_all(&runs, &[RESUMED]).await;
}

/// A new thread holds the gate only to take its permit: while its app
/// server is held at its first answer, another send takes the gate.
#[tokio::test]
async fn a_new_codex_thread_starts_outside_the_gate() {
    let (_home, _path, registry, providers, work) = unheld("codex-new-unheld");
    std::fs::write(work.join("init-hold"), "").expect("hold");
    let start = {
        let (runs, providers, work) = (codex(&providers).clone(), providers.clone(), work.to_string_lossy().into_owned());
        tokio::spawn(async move { runs.codex_deliver(providers.gate(), None, Some(&work), "hello", &SendOptions::default(), None).await })
    };
    wait_for_step(&registry, "codex started", 1).await;
    assert!(!registry.host.gate_held(), "the start holds no gate");
    drop(tokio::time::timeout(Duration::from_secs(1), providers.gate().permit()).await.expect("another send takes the gate meanwhile"));
    std::fs::remove_file(work.join("init-hold")).expect("release");
    let (id, _) = start.await.expect("joined").expect("started");
    assert!(registry.host.claim_held(Source::Codex, &id), "claimed once codex named it");
    retire_all(codex(&providers), &[&id]).await;
}

/// A start that fails gives the session back as it found it: no handle,
/// no claim, and a message sent to it meanwhile is answered, not kept.
#[tokio::test]
async fn a_codex_start_that_fails_gives_the_session_back() {
    const MISMATCHED: &str = "0199c1a1-0000-4000-8000-000000000006";
    let (_home, _path, registry, providers, work) = unheld("codex-unheld-fails");
    std::fs::write(work.join("resume-thread.txt"), "0199c1a1-0000-4000-8000-000000000007").expect("resume answer");
    std::fs::write(work.join("init-hold"), "").expect("hold");
    let runs = codex(&providers).clone();
    let send = |text: &'static str| {
        let (runs, providers, work) = (runs.clone(), providers.clone(), work.to_string_lossy().into_owned());
        tokio::spawn(async move { runs.codex_deliver(providers.gate(), Some(MISMATCHED), Some(&work), text, &SendOptions::default(), None).await })
    };
    let first = send("first");
    wait_for_step(&registry, "codex started", 1).await;
    let second = send("second");
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    std::fs::remove_file(work.join("init-hold")).expect("release");
    assert_eq!(first.await.expect("joined").expect_err("refused").to_string(), "Codex resumed a different thread");
    second.await.expect("joined").expect_err("the message sent meanwhile is answered");
    assert!(runs.codex_handle(MISMATCHED).is_none(), "no handle is left for the session");
    assert!(!registry.host.claim_held(Source::Codex, MISMATCHED), "nor its claim");
}

/// An archive of a session whose app server is still starting is refused
/// at once: waiting for the start would hold the gate as long.
#[tokio::test]
async fn archive_refuses_a_codex_session_still_starting() {
    const RESUMED: &str = "0199c1a1-0000-4000-8000-000000000008";
    let (_home, _path, registry, providers, work) = unheld("codex-unheld-archive");
    std::fs::write(work.join("init-hold"), "").expect("hold");
    let runs = codex(&providers).clone();
    let start = {
        let (runs, providers, work) = (runs.clone(), providers.clone(), work.to_string_lossy().into_owned());
        tokio::spawn(async move { runs.codex_deliver(providers.gate(), Some(RESUMED), Some(&work), "hello", &SendOptions::default(), None).await })
    };
    wait_for_step(&registry, "codex started", 1).await;
    let refused = tokio::time::timeout(Duration::from_secs(1), runs.archive_codex(providers.gate(), RESUMED))
        .await
        .expect("refused at once")
        .expect_err("refused");
    assert!(refused.to_string().contains("still starting"), "{refused}");
    std::fs::remove_file(work.join("init-hold")).expect("release");
    start.await.expect("joined").expect("delivered");
    retire_all(&runs, &[RESUMED]).await;
}

/// A message into a running app server is handed over under the gate and
/// waited for outside it: a driver whose loop is stuck (in a write to its
/// app server, say) answers late, and nothing else waits for that.
#[tokio::test]
async fn a_send_into_a_running_app_server_waits_for_its_answer_outside_the_gate() {
    let (_home, _path, _registry, providers, _work) = unheld("codex-unheld-running");
    let runs = codex(&providers).clone();
    // A driver that takes nothing off its channel.
    let (tx, stuck) = mpsc::unbounded_channel();
    let handle = Handle {
        tx,
        shared: Arc::new(Mutex::new(State::default())),
        account: None,
        starting: Default::default(),
        retire_signal: Arc::new(RetireSignal::new()),
    };
    runs.codex_servers.lock().unwrap().insert("stuck-thread".into(), handle);
    let send = {
        let (runs, providers) = (runs.clone(), providers.clone());
        tokio::spawn(async move { runs.codex_deliver(providers.gate(), Some("stuck-thread"), None, "again", &SendOptions::default(), None).await })
    };
    for _ in 0..500 {
        if !stuck.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!stuck.is_empty(), "the message was handed to the driver");
    drop(tokio::time::timeout(Duration::from_secs(1), providers.gate().permit()).await.expect("the gate is free while the driver answers"));
    assert!(!send.is_finished(), "the send is still waiting for its answer");
    drop(stuck);
    send.await.expect("joined").expect_err("a driver that went away answers nothing");
}

/// A message sent while a session moves to another account waits for the
/// app server it moves to: the old one, retiring, leaves the new one's
/// reservation where it is.
#[tokio::test]
async fn a_send_during_an_account_switch_waits_for_the_new_app_server() {
    let (_home, _path, registry, providers, work) = unheld("codex-unheld-switch");
    let work_ = work.to_string_lossy().into_owned();
    let runs = codex(&providers).clone();
    let (id, _) = runs.codex_deliver(providers.gate(), None, Some(&work_), "hello", &SendOptions::default(), None).await.expect("a new thread");
    for _ in 0..500 {
        if runs.codex_handle(&id).is_some_and(|handle| !handle.busy()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let other = || CodexAccount {
        id: "another".to_string(),
        launch: droppen_accounts::store::AccountLaunch {
            provider: AccountProvider::Codex,
            env: vec![],
            codex_args: vec![],
        },
    };
    std::fs::write(work.join("init-hold"), "").expect("hold");
    let send = |text: &'static str| {
        let (runs, providers, work, id, account) = (runs.clone(), providers.clone(), work_.clone(), id.clone(), other());
        tokio::spawn(async move { runs.codex_deliver(providers.gate(), Some(&id), Some(&work), text, &SendOptions::default(), Some(account)).await })
    };
    let switched = send("switched");
    wait_for_step(&registry, "codex started", 2).await;
    let after = send("after");
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    std::fs::remove_file(work.join("init-hold")).expect("release");
    switched.await.expect("joined").expect("delivered under the other account");
    after.await.expect("joined").expect("delivered into the same app server");
    assert_eq!(registry.host.steps().iter().filter(|step| step.what == "codex started").count(), 2, "the first and the switched one");
    retire_all(&runs, &[&id]).await;
}

/// A session whose app server restarts for a new message, here under
/// another account, reads as working while the new one starts, and still
/// says how its last turn ended: the reserved handle takes that from the
/// one it replaces, until the new app server runs the next turn.
#[tokio::test]
async fn the_last_turn_stays_on_view_while_a_codex_app_server_restarts_for_a_message() {
    let (_home, _path, registry, providers, work) = unheld("codex-unheld-last-turn");
    let work_ = work.to_string_lossy().into_owned();
    let runs = codex(&providers).clone();
    let (id, _) = runs
        .codex_deliver(providers.gate(), None, Some(&work_), "hello", &SendOptions::default(), None)
        .await
        .expect("a new thread");
    for _ in 0..500 {
        if runs.codex_handle(&id).is_some_and(|handle| !handle.busy()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let shown = |injection: Option<Injection>| injection.map(|injection| (injection.state, injection.started_at, injection.finished_at.0));
    let last = shown(providers.injection_for(Source::Codex, &id));
    assert_eq!(last.as_ref().map(|last| last.0), Some(InjectionRunState::Ok), "the first turn ended");

    std::fs::write(work.join("init-hold"), "").expect("hold");
    let other = CodexAccount {
        id: "another".to_string(),
        launch: droppen_accounts::store::AccountLaunch {
            provider: AccountProvider::Codex,
            env: vec![],
            codex_args: vec![],
        },
    };
    let switched = {
        let (runs, providers, work, id) = (runs.clone(), providers.clone(), work_.clone(), id.clone());
        tokio::spawn(async move {
            runs.codex_deliver(providers.gate(), Some(&id), Some(&work), "again", &SendOptions::default(), Some(other))
                .await
        })
    };
    wait_for_step(&registry, "codex started", 2).await;

    let resident = providers.resident_info(Source::Codex, &id).expect("the starting app server is on view");
    assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Starting);
    assert_eq!(
        resident.activity(),
        droppen_sessions::SessionActivity::Working,
        "at work on the message, not idle"
    );
    assert_eq!(shown(providers.injection_for(Source::Codex, &id)), last, "the last turn stays on view");

    std::fs::remove_file(work.join("init-hold")).expect("release");
    switched.await.expect("joined").expect("delivered under the other account");
    retire_all(&runs, &[&id]).await;
}

/// Dropping or steering a queued message of a session whose app server is
/// still starting is refused at once: its driver takes nothing off the
/// queue until codex has answered, and waiting for it would leave the
/// request hanging for the whole start.
#[tokio::test]
async fn queue_actions_on_a_starting_codex_session_are_refused_at_once() {
    const RESUMED: &str = "0199c1a1-0000-4000-8000-000000000009";
    let (_home, _path, registry, providers, work) = unheld("codex-unheld-queue");
    std::fs::write(work.join("init-hold"), "").expect("hold");
    let runs = codex(&providers).clone();
    let start = {
        let (runs, providers, work) = (runs.clone(), providers.clone(), work.to_string_lossy().into_owned());
        tokio::spawn(async move { runs.codex_deliver(providers.gate(), Some(RESUMED), Some(&work), "hello", &SendOptions::default(), None).await })
    };
    wait_for_step(&registry, "codex started", 1).await;
    for steer in [false, true] {
        let outcome = tokio::time::timeout(Duration::from_secs(1), runs.codex_queue_action(RESUMED, "q-1", steer))
            .await
            .expect("refused at once");
        assert!(
            matches!(&outcome, QueueOutcome::Refused { reason } if reason.contains("still starting")),
            "steer {steer}: {outcome:?}"
        );
    }
    std::fs::remove_file(work.join("init-hold")).expect("release");
    start.await.expect("joined").expect("delivered");
    retire_all(&runs, &[RESUMED]).await;
}

/// A message for another account while a session's app server starts is
/// refused at once, as one would be while it runs a turn: the start is the
/// account the session is moving to.
#[tokio::test]
async fn a_send_for_another_account_during_a_start_is_refused() {
    const RESUMED: &str = "0199c1a1-0000-4000-8000-00000000000a";
    let (_home, _path, registry, providers, work) = unheld("codex-unheld-other");
    std::fs::write(work.join("init-hold"), "").expect("hold");
    let runs = codex(&providers).clone();
    let work_ = work.to_string_lossy().into_owned();
    let start = {
        let (runs, providers, work) = (runs.clone(), providers.clone(), work_.clone());
        tokio::spawn(async move { runs.codex_deliver(providers.gate(), Some(RESUMED), Some(&work), "hello", &SendOptions::default(), None).await })
    };
    wait_for_step(&registry, "codex started", 1).await;
    let other = CodexAccount {
        id: "another".to_string(),
        launch: droppen_accounts::store::AccountLaunch {
            provider: AccountProvider::Codex,
            env: vec![],
            codex_args: vec![],
        },
    };
    let refused = tokio::time::timeout(
        Duration::from_secs(1),
        runs.codex_deliver(providers.gate(), Some(RESUMED), Some(&work_), "elsewhere", &SendOptions::default(), Some(other)),
    )
    .await
    .expect("refused at once")
    .expect_err("refused");
    assert_eq!(refused.to_string(), "a message is already running for this session");
    std::fs::remove_file(work.join("init-hold")).expect("release");
    start.await.expect("joined").expect("delivered");
    assert_eq!(registry.host.steps().iter().filter(|step| step.what == "codex started").count(), 1, "nothing else was started");
    retire_all(&runs, &[RESUMED]).await;
}

/// A Stop while a session's app server starts is taken, not refused: it
/// waits behind the message, and the turn the message starts is
/// interrupted as soon as codex says it started. The turn is one the
/// stand-in runs until it is interrupted.
#[tokio::test]
async fn a_stop_while_a_codex_app_server_starts_ends_the_turn_it_starts() {
    const RESUMED: &str = "0199c1a1-0000-4000-8000-00000000000b";
    let (_home, _path, registry, providers, work) = unheld("codex-unheld-stop");
    std::fs::write(work.join("init-hold"), "").expect("hold");
    std::fs::write(work.join("sleep.txt"), "600").expect("a turn that runs until it is stopped");
    let runs = codex(&providers).clone();
    let start = {
        let (runs, providers, work) = (runs.clone(), providers.clone(), work.to_string_lossy().into_owned());
        tokio::spawn(async move {
            runs.codex_deliver(providers.gate(), Some(RESUMED), Some(&work), "hello", &SendOptions::default(), None)
                .await
        })
    };
    wait_for_step(&registry, "codex started", 1).await;
    assert_eq!(runs.codex_handle(RESUMED).expect("reserved").state().phase, Phase::Starting);
    assert!(
        providers.interrupt(Source::Codex, RESUMED),
        "a Stop during the start is taken, not refused"
    );

    std::fs::remove_file(work.join("init-hold")).expect("release");
    start.await.expect("joined").expect("delivered");
    let ended = || {
        providers
            .injection_for(Source::Codex, RESUMED)
            .filter(|injection| injection.state != InjectionRunState::Running)
    };
    for _ in 0..500 {
        if ended().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let ended = ended().expect("the turn ended");
    assert!(ended.interrupted, "the turn ends as stopped: {ended:?}");
    let asked = std::fs::read_to_string(work.join("codex-stdin.jsonl")).unwrap_or_default();
    assert!(asked.contains(r#""method":"turn/interrupt""#), "codex was asked to interrupt it");
    retire_all(&runs, &[RESUMED]).await;
}

/// A session's app server is in the snapshot its driver hands a turn's
/// alert ([`RunHost::driver_states_of`]), as well as in the one the session
/// list asks the providers for.
#[tokio::test]
async fn a_codex_session_is_in_its_turn_alert_s_snapshot() {
    let home = tempfile::tempdir().expect("tempdir");
    let (_path, registry) = fake_codex_registry(home.path(), "codex-snapshot");
    let alerts = Arc::new(droppen_provider::testing::TurnAlerts::default());
    registry.host.attach_alerts(alerts.clone());
    let providers = codex_only(&registry);
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    let work = work.to_string_lossy().into_owned();
    let (id, _) = codex(&providers)
        .codex_deliver(providers.gate(), None, Some(&work), "hello", &SendOptions::default(), None)
        .await
        .expect("a new thread");
    assert!(providers.driver_states().resident(Source::Codex, &id).is_some(), "in the providers' snapshot");
    let handle = codex(&providers).codex_handle(&id).expect("its app server");
    for _ in 0..500 {
        if !handle.busy() && !alerts.seen().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let seen = alerts.seen();
    assert!(
        seen.iter().any(|(source, alerted, resident)| *source == Source::Codex && *alerted == id && resident.is_some()),
        "the turn's alert saw its app server: {seen:?}"
    );
    retire(&handle).await.expect("retired");
}

/// A thread request's optional members follow the two every thread gets,
/// in this order: the thread being resumed, `excludeTurns` (resume only), the
/// provider an account with a key of its own injects, and the chat persona; a
/// chat's turn is read-only. Byte for byte, because the order is on the wire
/// too.
#[tokio::test]
async fn a_resumed_chat_under_an_account_names_its_thread_provider_and_persona_in_order() {
    const THREAD: &str = "0199c1a1-0000-4000-8000-000000000005";
    let home = tempfile::tempdir().expect("tempdir");
    let (_path, registry) = fake_codex_registry(home.path(), "codex-wire");
    let providers = codex_only(&registry);
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    let log = work.join("codex-stdin.jsonl");
    let work = work.to_string_lossy().into_owned();
    let account = CodexAccount {
        id: "own-key".to_string(),
        launch: droppen_accounts::store::AccountLaunch {
            provider: AccountProvider::Codex,
            env: vec![],
            codex_args: crate::login::CodexBaseUrl::parse("https://api.example.test/v1").expect("a base URL").provider_args(),
        },
    };
    let chat = SendOptions {
        chat: true,
        ..SendOptions::default()
    };
    codex(&providers).codex_deliver(providers.gate(), Some(THREAD), Some(&work), "hi", &chat, Some(account))
        .await
        .expect("resumed");

    let mut lines = Vec::new();
    for _ in 0..500 {
        lines = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(|line| format!("{line}\n"))
            .collect();
        if lines.len() >= 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(
        lines[0],
        wire(
            r#"{"id":"UUID","method":"initialize","params":{"clientInfo":{"name":"remote_hand","title":"remote-hand","version":"VERSION"}}}"#,
            &[("UUID", &id_of(&lines[0])), ("VERSION", droppen_http::PACKAGE_VERSION)]
        )
    );
    assert_eq!(lines[1], wire(r#"{"method":"initialized","params":{}}"#, &[]));
    assert_eq!(
        lines[2],
        wire(
            r#"{"id":"UUID","method":"thread/resume","params":{"cwd":"WORK","approvalPolicy":"never","threadId":"THREAD","excludeTurns":true,"modelProvider":"remote_hand","baseInstructions":"PERSONA"}}"#,
            &[("UUID", &id_of(&lines[2])), ("WORK", &work), ("THREAD", THREAD), ("PERSONA", CHAT_SYSTEM_PROMPT)]
        )
    );
    let qid = id_of(&lines[3]).strip_prefix("start:").expect("a turn's id").to_owned();
    assert_eq!(
        lines[3],
        wire(
            r#"{"id":"start:QID","method":"turn/start","params":{"input":[{"type":"text","text":"hi"}],"approvalPolicy":"never","sandboxPolicy":{"type":"readOnly"},"threadId":"THREAD","clientUserMessageId":"QID"}}"#,
            &[("QID", &qid), ("THREAD", THREAD)]
        )
    );

    let handle = codex(&providers).codex_handle(THREAD).expect("the resident");
    for _ in 0..500 {
        if !handle.busy() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    retire(&handle).await.expect("retired");
}

/// A thread request names its directory as a JSON string, which a path
/// that is not UTF-8 cannot be written as: such a session is refused
/// before codex is started, and its claim goes with the refusal. Linux
/// only, because macOS will not create a directory under such a name.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_working_directory_that_is_not_utf8_is_refused_before_codex_starts() {
    use std::os::unix::ffi::OsStrExt;
    const THREAD: &str = "0199c1a1-0000-4000-8000-000000000006";
    let root = tempfile::tempdir().expect("tempdir");
    // The send names no directory, so the session runs in the home.
    let home = root.path().join(std::ffi::OsStr::from_bytes(b"\xff"));
    std::fs::create_dir_all(&home).expect("home");
    let (_path, registry) = fake_codex_registry(&home, "codex-utf8");
    let providers = codex_only(&registry);
    let refused = codex(&providers).codex_deliver(providers.gate(), Some(THREAD), None, "hi", &SendOptions::default(), None)
        .await
        .expect_err("refused");
    assert_eq!(refused.to_string(), "the session's working directory is not valid UTF-8");
    assert_eq!(registry.host.steps(), [step("codex reserved", true, Some(false))], "reserved, and codex was not started");
    assert!(codex(&providers).codex_handle(THREAD).is_none(), "the reservation was given back");
    assert!(!registry.host.gate_held());
    assert!(!registry.host.claim_held(Source::Codex, THREAD));
}

/// A codex session whose app server is gone with messages still queued
/// keeps its handle in the list, and Stop on it stops nothing: the turn was
/// closed when the process went. A live adopted run is put under the same
/// session, the one the fallback would signal, so the test fails if Stop
/// ever gets past the handle.
#[tokio::test]
async fn stop_on_a_codex_session_whose_app_server_is_gone_reaches_no_run() {
    const SESSION: &str = "0199c1a1-6666-7666-8666-dddddddddddd";

    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), droppen_instance::instance::DEFAULT_INSTANCE).expect("valid name");
    dirs.create().expect("instance dirs");
    let decoration = droppen_provider::testing::no_decoration();
    let registry = InjectionRegistry::new(
        paths.clone(),
        &dirs,
        Arc::new(droppen_accounts::store::AccountsStore::new(paths.clone(), logins())),
        Arc::new(droppen_accounts::quota::QuotaCache::new(paths, logins())),
        decoration,
    );
    let providers = codex_only(&registry);

    let mut live = std::process::Command::new("/bin/sh")
        .args(["-c", "sleep 30"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn a stand-in");
    let adopted = runs::RunRecord {
        run_id: "run-adopted".to_string(),
        source: Source::Codex,
        session_id: SESSION.to_string(),
        cwd: None,
        cli_pid: live.id(),
        started_at: "2026-01-01T00:00:00.000Z".to_string(),
        pid_token: procs::start_token(live.id()),
        resident: false,
        shim: None,
        payload: runs::Payload::new(),
    };

    let codex = providers.provider::<Codex>().expect("Codex").runs().clone();
    let app_server = runs::RunRecord {
        run_id: "run-app-server".to_string(),
        resident: true,
        payload: serde_json::from_value(serde_json::json!({"codex": {"queue": [{"id": "q1", "text": "next", "params": {}, "request": null}]}}))
            .expect("a codex state"),
        ..adopted.clone()
    };
    codex.codex_dead(app_server.decode().expect("a Codex record"));
    let handle = codex.codex_handle(SESSION).expect("the handle stays");
    assert!(handle.visible() && !handle.alive(), "listed, with no process behind it");

    let claim = providers.gate().lease(Source::Codex, SESSION).expect("a free session must be claimable");
    registry.watch_adopted(providers.runs()[&Source::Codex].clone(), adopted, claim);

    assert!(!providers.interrupt(Source::Codex, SESSION), "nothing is left to stop");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(live.try_wait().expect("try_wait").is_none(), "Stop got past the handle and signalled the adopted run");
    let seen = registry.host.run_injection(Source::Codex, SESSION).expect("the adopted run");
    assert_eq!(seen.state, InjectionRunState::Running);
    assert!(!seen.interrupted);

    let _ = live.kill();
    let _ = live.wait();
}

/// A Codex row of the run journal, `run_id` and `payload` aside: session
/// `id`, on this process, nothing else known.
fn gone_run(run_id: &str, id: &str, payload: runs::Payload) -> runs::RunRecord {
    runs::RunRecord {
        run_id: run_id.to_string(),
        source: Source::Codex,
        session_id: id.to_string(),
        cwd: None,
        cli_pid: std::process::id(),
        started_at: "2026-01-01T00:00:00.000Z".to_string(),
        pid_token: None,
        resident: false,
        shim: None,
        payload,
    }
}

/// What the base asks Codex's runs of a row: whether they can read it,
/// whether it holds state a dead run must keep (an app server's queue and
/// checkpoint; a `codex exec` run's row holds none), and which CLI to name
/// when it reports on one.
#[tokio::test]
async fn the_runs_say_which_rows_hold_state_and_name_their_cli() {
    let home = tempfile::tempdir().expect("tempdir");
    let registry = droppen_provider::testing::injection_registry(home.path());
    let codex_runs = CodexRuns::new(
        registry.host.clone(),
        registry.decoration.clone(),
        registry.instance.mcp_configs(),
    );
    let exec = gone_run("run-exec", "0199c1a1-9999-7999-8999-dddddddddddd", runs::Payload::new());
    let app_server = gone_run(
        "run-app-server",
        "0199c1a1-9999-7999-8999-dddddddddddd",
        serde_json::from_value(json!({"codex": {"queue": []}})).expect("a codex state"),
    );
    assert!(codex_runs.readable(&exec) && codex_runs.readable(&app_server), "both are Codex's rows");
    assert!(!codex_runs.holds_state(&exec), "a `codex exec` run keeps nothing");
    assert!(codex_runs.holds_state(&app_server), "an app server keeps its queue and checkpoint");
    assert_eq!(codex_runs.cli_name(), "codex");
}

/// What the boot pass asks Codex's runs of a run whose CLI is gone: whether
/// its thread was cut short mid-turn, and when the thread was last
/// written. A thread nothing can find counts as cut short, and so does one
/// whose rollout ends with the user's message; one that ends with Codex's
/// answer does not.
#[tokio::test]
async fn a_gone_runs_thread_says_whether_it_was_cut_short_and_when_it_was_written() {
    const ASKED: &str = "aaaaaaaa-2222-4222-8222-aaaaaaaaaaaa";
    const ANSWERED: &str = "aaaaaaaa-3333-4333-8333-aaaaaaaaaaaa";
    const MISSING: &str = "aaaaaaaa-4444-4444-8444-aaaaaaaaaaaa";
    let _guard = droppen_sessions::index::exclusive().await;
    let home = tempfile::tempdir().expect("tempdir");
    let registry = droppen_provider::testing::injection_registry(home.path());
    let codex_runs = CodexRuns::new(
        registry.host.clone(),
        registry.decoration.clone(),
        registry.instance.mcp_configs(),
    );
    let day = registry.host.paths.codex_sessions().join("2026").join("09").join("21");
    std::fs::create_dir_all(&day).expect("rollout dir");
    for (id, last) in [(ASKED, "user_message"), (ANSWERED, "task_complete")] {
        let meta = json!({"type": "session_meta", "payload": {"cwd": "/w", "id": id}});
        let event = json!({"type": "event_msg", "payload": {"type": last}});
        std::fs::write(day.join(format!("rollout-2026-09-21T10-00-00-{id}.jsonl")), format!("{meta}\n{event}\n")).expect("rollout");
    }
    let gone = |id: &str| gone_run("run-gone", id, runs::Payload::new());
    assert!(codex_runs.was_cut_short(&gone(ASKED)).await, "the user's message was the last thing written");
    assert!(!codex_runs.was_cut_short(&gone(ANSWERED)).await, "Codex had answered");
    assert!(codex_runs.was_cut_short(&gone(MISSING)).await, "a thread that cannot be found is not known to be done");
    assert!(codex_runs.last_write(ASKED).await.is_some(), "its rollout was written");
    assert!(codex_runs.last_write(MISSING).await.is_none());
}

/// An app server that is gone is the session's resident only while it
/// holds messages: with its queue empty there is nothing to show or to
/// decide.
#[tokio::test]
async fn a_gone_app_server_is_a_resident_only_while_it_holds_messages() {
    const KEPT: &str = "0199c1a1-7777-7777-8777-dddddddddddd";
    const EMPTY: &str = "0199c1a1-8888-7888-8888-dddddddddddd";
    let home = tempfile::tempdir().expect("tempdir");
    let registry = droppen_provider::testing::injection_registry(home.path());
    let providers = codex_only(&registry);
    let codex = providers.provider::<Codex>().expect("Codex");
    let dead = |run_id: &str, id: &str, queue: Value| {
        let payload = serde_json::from_value(json!({"codex": {"queue": queue}})).expect("a codex state");
        gone_run(run_id, id, payload).decode().expect("a Codex record")
    };
    codex.runs().codex_dead(dead("run-kept", KEPT, json!([{"id": "q1", "text": "next", "params": {}, "request": null}])));
    codex.runs().codex_dead(dead("run-empty", EMPTY, json!([])));
    assert!(codex.run().resident(KEPT).is_some_and(|state| state.queued == 1), "its message is still there to decide on");
    assert!(codex.run().resident(EMPTY).is_none(), "nothing is left to show");
}

/// A schedule waits for a Codex session's turn: while one runs, the
/// session is busy for it, and once it is over it is not.
#[tokio::test]
async fn a_schedule_waits_while_a_codex_turn_runs() {
    let mut h = Harness::new().await;
    let (handle, _rx) = h.handle();
    h.driver.runs.codex_servers.lock().unwrap().insert("test-thread".into(), handle);
    let providers = h.providers.clone();
    let busy = || providers.provider::<Codex>().expect("Codex").run().schedule_busy("test-thread");
    assert_eq!(busy(), None, "nothing has run yet");
    h.start().await;
    assert_eq!(busy(), Some("the previous run has not finished"));
    h.complete("completed").await;
    assert_eq!(busy(), None, "the turn is over");
}

/// A thread started under a stored account is bound to it as a Codex
/// account, so the next message finds the login this one ran under.
#[tokio::test]
async fn a_thread_started_under_an_account_is_bound_to_it() {
    let home = tempfile::tempdir().expect("tempdir");
    let (_path, registry) = fake_codex_registry(home.path(), "codex-bound");
    let providers = codex_only(&registry);
    let account = registry
        .host
        .accounts
        .create(
            "Relay",
            AccountProvider::Codex,
            droppen_accounts::store::Credential::Env(vec![droppen_base::env_block::EnvVar {
                key: "OPENAI_API_KEY".into(),
                value: "not-a-real-key".into(),
            }]),
        )
        .await
        .expect("a Codex account");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    let options = SendOptions {
        account: AccountChoice::Account(account.id.clone()),
        ..SendOptions::default()
    };
    let codex = providers.provider::<Codex>().expect("Codex");
    let at = StartAt {
        cwd: &work.to_string_lossy(),
        text: "hello",
        options: &options,
    };
    let id = codex.run().start(providers.gate(), at).await.expect("a new thread");
    assert_eq!(registry.host.accounts.session_account_id(&id).await, Some(account.id));
    retire_all(codex.runs(), &[&id]).await;
}

/// Recording decoration for Codex MCP lifecycle tests: tracks `mcp_servers` vs
/// `pending_mcp_servers` calls to verify `thread/start` never mints a
/// throwaway token before the thread id is known.
struct RecordingMcpDecoration {
    minted_ids: Mutex<Vec<String>>,
    pending_calls: Mutex<usize>,
}

impl RecordingMcpDecoration {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            minted_ids: Mutex::new(Vec::new()),
            pending_calls: Mutex::new(0),
        })
    }
}

impl droppen_provider::SpawnDecoration for RecordingMcpDecoration {
    fn decorate<'a>(
        &'a self,
        _source: Source,
        _id: &'a str,
        _env: &'a mut droppen_base::process_env::Env,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn mcp_servers<'a>(&'a self, _source: Source, id: &'a str) -> BoxFuture<'a, Vec<StdioMcpServer>> {
        let id = id.to_string();
        self.minted_ids.lock().unwrap().push(id.clone());
        Box::pin(async move {
            vec![StdioMcpServer {
                name: "droppen-agents".to_string(),
                command: PathBuf::from("/usr/local/bin/droppen"),
                args: vec!["mcp-agents".to_string()],
                env: vec![
                    (AGENTS_URL_ENV.to_string(), "http://127.0.0.1:4321".to_string()),
                    (AGENTS_TOKEN_ENV.to_string(), format!("rha1.codex-{id}")),
                ],
            }]
        })
    }

    fn pending_mcp_servers<'a>(&'a self, _source: Source) -> BoxFuture<'a, Vec<StdioMcpServer>> {
        *self.pending_calls.lock().unwrap() += 1;
        Box::pin(async {
            vec![StdioMcpServer {
                name: "droppen-agents".to_string(),
                command: PathBuf::from("/usr/local/bin/droppen"),
                args: vec!["mcp-agents".to_string()],
                env: Vec::new(),
            }]
        })
    }
}

fn fake_codex_registry_with_decoration(
    home: &std::path::Path,
    instance: &str,
    decoration: Arc<dyn droppen_provider::SpawnDecoration>,
) -> (droppen_base::process_env::ChildPathGuard, Arc<InjectionRegistry>) {
    let guard = droppen_base::process_env::ChildPathGuard::take();
    std::fs::write(home.join(".rh-test-root"), b"").expect("test root");
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let codex = bin.join("codex");
    let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fake_codex.py");
    std::fs::write(&codex, format!("#!/bin/sh\nexec python3 {fake} \"$@\"\n")).expect("codex");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let path = format!("{}:{}", bin.display(), droppen_base::process_env::child_path());
    droppen_base::process_env::set_child_path(Some(path));
    let paths = Arc::new(Paths::new(home.into()));
    let dirs = InstanceDirs::new(&paths.data_dir(), instance).unwrap();
    dirs.create().unwrap();
    let accounts = Arc::new(droppen_accounts::store::AccountsStore::new(paths.clone(), logins()));
    let quota = Arc::new(droppen_accounts::quota::QuotaCache::new(paths.clone(), logins()));
    (guard, InjectionRegistry::new(paths, &dirs, accounts, quota, decoration))
}

fn list_dir_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

async fn extract_codex_cfg_path(work: &Path) -> PathBuf {
    let argv_file = work.join("codex-argv.bin");
    for _ in 0..500 {
        if let Ok(raw) = std::fs::read(&argv_file) {
            if !raw.is_empty() {
                let argv: Vec<String> = raw
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect();
                let env_arg = argv
                    .iter()
                    .find(|a| a.starts_with("mcp_servers.droppen_agents.env={DROPPEN_AGENTS_CONFIG="))
                    .unwrap_or_else(|| panic!("missing DROPPEN_AGENTS_CONFIG in {argv:?}"));
                let quoted = env_arg
                    .strip_prefix("mcp_servers.droppen_agents.env={DROPPEN_AGENTS_CONFIG=")
                    .and_then(|s| s.strip_suffix('}'))
                    .expect("quoted path");
                let unquoted: String = serde_json::from_str(quoted).expect("valid quoted path");
                return PathBuf::from(unquoted);
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {}", argv_file.display());
}

/// `thread/start` probes via `pending_mcp_servers` (no throwaway token) and
/// writes the `0600` config file only after `thread/start` returns the thread
/// id; `thread/resume` writes it immediately before spawn. Cleanup removes the
/// file on retire, process death (`codex_dead`), setup failure, offline
/// archive, and startup orphan sweep (preserving live adopted files).
#[tokio::test]
async fn codex_mcp_config_timing_cleanup_and_orphan_sweep() {
    const RESUMED: &str = "0199c1a1-aaaa-4aaa-8aaa-000000000001";
    const MISMATCHED: &str = "0199c1a1-bbbb-4bbb-8bbb-000000000002";
    const OTHER: &str = "0199c1a1-cccc-4ccc-8ccc-000000000003";
    const OFFLINE: &str = "0199c1a1-dddd-4ddd-8ddd-000000000004";

    let home = tempfile::tempdir().expect("tempdir");
    let decoration = RecordingMcpDecoration::new();
    let (_path, registry) = fake_codex_registry_with_decoration(home.path(), "codex-mcp-lifecycle", decoration.clone());
    let providers = codex_only(&registry);
    let gate = providers.gate();
    let mcp_dir = registry.instance.mcp_configs();
    let plain = SendOptions::default();

    // 1. `thread/start`: hold at `initialize`; config file must NOT exist until after `thread/start`.
    let start_work = home.path().join("start-work");
    std::fs::create_dir_all(&start_work).expect("start_work");
    std::fs::write(start_work.join("init-hold"), b"").expect("init-hold");
    let runs_for_start = codex(&providers).clone();
    let providers_for_start = providers.clone();
    let start_work_str = start_work.to_string_lossy().into_owned();
    let start_task = tokio::spawn(async move {
        runs_for_start
            .codex_deliver(providers_for_start.gate(), None, Some(&start_work_str), "hello", &SendOptions::default(), None)
            .await
    });
    wait_for_step(&registry, "codex started", 1).await;
    assert_eq!(*decoration.pending_calls.lock().unwrap(), 1, "thread/start uses pending_mcp_servers");
    assert!(
        decoration.minted_ids.lock().unwrap().is_empty(),
        "must not mint a throwaway token before thread/start"
    );
    let start_cfg = extract_codex_cfg_path(&start_work).await;
    assert!(!start_cfg.exists(), "config file must not be written before thread/start returns");

    std::fs::remove_file(start_work.join("init-hold")).expect("release init");
    let (started_id, _) = start_task.await.expect("join").expect("thread/start ok");
    assert!(start_cfg.exists(), "config file must exist once thread/start returns");
    assert_eq!(decoration.minted_ids.lock().unwrap().as_slice(), &[started_id.clone()]);
    let start_body: Value = serde_json::from_slice(&std::fs::read(&start_cfg).expect("read cfg")).expect("json");
    assert_eq!(start_body["token"], format!("rha1.codex-{started_id}"));

    // Retire deletes the config file.
    retire_all(codex(&providers), &[&started_id]).await;
    assert!(!start_cfg.exists(), "retire must remove codex MCP config");

    // 2. `thread/resume`: hold at `initialize`; config file MUST exist immediately before spawn.
    let resume_work = home.path().join("resume-work");
    std::fs::create_dir_all(&resume_work).expect("resume_work");
    std::fs::write(resume_work.join("init-hold"), b"").expect("init-hold");
    let runs_for_resume = codex(&providers).clone();
    let providers_for_resume = providers.clone();
    let resume_work_str = resume_work.to_string_lossy().into_owned();
    let resume_task = tokio::spawn(async move {
        runs_for_resume
            .codex_deliver(
                providers_for_resume.gate(),
                Some(RESUMED),
                Some(&resume_work_str),
                "resume",
                &SendOptions::default(),
                None,
            )
            .await
    });
    wait_for_step(&registry, "codex started", 2).await;
    let resume_cfg = extract_codex_cfg_path(&resume_work).await;
    assert!(resume_cfg.exists(), "thread/resume must write config file before spawning codex");
    std::fs::remove_file(resume_work.join("init-hold")).expect("release resume init");
    resume_task.await.expect("join").expect("thread/resume ok");

    // Killing the app-server triggers `codex_dead`, which deletes its config file.
    let resume_pid = registry
        .host
        .journal
        .read()
        .into_iter()
        .find(|r| r.session_id == RESUMED)
        .expect("resume record")
        .cli_pid;
    droppen_provider::testing::signal(resume_pid, libc::SIGKILL);
    for _ in 0..500 {
        if !resume_cfg.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!resume_cfg.exists(), "process death (codex_dead) must remove MCP config");

    // 3. Setup failure (mismatched thread id) removes the pre-written config file.
    let fail_work = home.path().join("fail-work");
    std::fs::create_dir_all(&fail_work).expect("fail_work");
    std::fs::write(fail_work.join("resume-thread.txt"), OTHER).expect("mismatch");
    let err = codex(&providers)
        .codex_deliver(gate, Some(MISMATCHED), Some(&fail_work.to_string_lossy()), "hi", &plain, None)
        .await
        .expect_err("mismatch must fail");
    assert_eq!(err.to_string(), "Codex resumed a different thread");
    assert!(
        list_dir_names(&mcp_dir).is_empty(),
        "setup failure must remove MCP config: {:?}",
        list_dir_names(&mcp_dir)
    );

    // 4. Offline archive removes any leftover `codex-<shim>.json` referenced by the journal.
    let offline_cfg = mcp_dir.join("codex-offline-shim.json");
    droppen_base::fsutil::write_private(&offline_cfg, b"{}").expect("write offline cfg");
    registry.host.journal.add(runs::RunRecord {
        run_id: "offline-run".into(),
        source: Source::Codex,
        session_id: OFFLINE.into(),
        cwd: None,
        cli_pid: 999_999,
        started_at: iso8601(SystemTime::now()),
        pid_token: Some("stale".into()),
        resident: false,
        shim: Some("offline-shim".into()),
        payload: CodexRun {
            codex: Some(State::default()),
            ..CodexRun::default()
        },
    });
    codex(&providers).archive_codex(gate, OFFLINE).await.expect("offline archive");
    assert!(!offline_cfg.exists(), "offline archive must delete leftover codex MCP config");

    // 5. Startup orphan sweep (`adopt_all`) deletes orphaned files while keeping a live adopted run's file.
    let live_work = home.path().join("live-work");
    std::fs::create_dir_all(&live_work).expect("live_work");
    let (live_id, _) = codex(&providers)
        .codex_deliver(gate, None, Some(&live_work.to_string_lossy()), "stay alive", &plain, None)
        .await
        .expect("live thread");
    let live_cfg = extract_codex_cfg_path(&live_work).await;
    let live_cfg_name = live_cfg.file_name().unwrap().to_string_lossy().into_owned();
    assert!(live_cfg.exists());

    // Drop the first server's in-memory driver/lease without killing the detached
    // shim+codex process, simulating a restart where the second server adopts it.
    let orphan_codex = mcp_dir.join("codex-orphan.json");
    let orphan_claude = mcp_dir.join("claude-orphan.json");
    let orphan_tmp = mcp_dir.join(".codex-orphan.json.dead.tmp");
    for path in [&orphan_codex, &orphan_claude, &orphan_tmp] {
        droppen_base::fsutil::write_private(path, b"{}").expect("write orphan");
    }

    // Build a fresh registry over the same instance directory and run `adopt_all`.
    // Release the first driver cleanly? Wait: we keep the live process alive by
    // taking a fresh registry with a separate claim check: first retire nothing,
    // instead verify with a fresh instance where the journal points at the live
    // process's shim (no conflicting claim held because we drop the first driver's
    // lease by only registering the journal row on a fresh gate).
    let live_record = registry
        .host
        .journal
        .read()
        .into_iter()
        .find(|r| r.session_id == live_id)
        .expect("live journal record");
    let restart_dirs = InstanceDirs::new(&registry.host.paths.data_dir(), "codex-mcp-lifecycle").unwrap();
    let accounts = Arc::new(droppen_accounts::store::AccountsStore::new(registry.host.paths.clone(), logins()));
    let quota = Arc::new(droppen_accounts::quota::QuotaCache::new(registry.host.paths.clone(), logins()));
    let restart_registry = InjectionRegistry::new(
        registry.host.paths.clone(),
        &restart_dirs,
        accounts,
        quota,
        decoration.clone(),
    );
    let restart_providers = codex_only(&restart_registry);
    // The first server still holds the session lock on `live_id`, so `adopt_all`
    // sees `live_record` as deferred (still alive!) and MUST NOT sweep `live_cfg`.
    let adopted = restart_providers.adopt_all().await;
    assert_eq!(adopted.deferred, 1, "live run is owned by first server so deferred");
    assert!(live_cfg.exists(), "orphan sweep must NOT delete live run's config ({live_cfg_name})");
    assert!(!orphan_codex.exists(), "orphan codex config must be swept");
    assert!(!orphan_claude.exists(), "orphan claude config must be swept");
    assert!(!orphan_tmp.exists(), "orphan temp config must be swept");
    let _ = live_record;

    retire_all(codex(&providers), &[&live_id]).await;
    assert!(!live_cfg.exists(), "retiring the live run cleans up its config");

    // 6. Startup orphan sweep also preserves an actually re-attached (`Reattached::Driving`)
    //    live run after restart (not just deferred runs), and sweeps unrelated orphans.
    const ADOPTED_ID: &str = "0199c1a1-eeee-4eee-8eee-000000000005";
    let adopt_work = home.path().join("adopt-work");
    std::fs::create_dir_all(&adopt_work).expect("adopt_work");
    let adopt_dirs = InstanceDirs::new(&registry.host.paths.data_dir(), "codex-mcp-adopt").unwrap();
    adopt_dirs.create().unwrap();
    let adopt_mcp_dir = adopt_dirs.mcp_configs();
    let adopt_accounts = Arc::new(droppen_accounts::store::AccountsStore::new(registry.host.paths.clone(), logins()));
    let adopt_quota = Arc::new(droppen_accounts::quota::QuotaCache::new(registry.host.paths.clone(), logins()));
    let adopt_registry = InjectionRegistry::new(
        registry.host.paths.clone(),
        &adopt_dirs,
        adopt_accounts,
        adopt_quota,
        decoration.clone(),
    );
    let adopt_providers = codex_only(&adopt_registry);
    let sidecars = shim::Sidecars::new(adopt_registry.host.shim_dir.clone(), "adopted-shim");
    let adopted_cfg = adopt_mcp_dir.join("codex-adopted-shim.json");
    droppen_base::fsutil::write_private(&adopted_cfg, br#"{"url":"http://127.0.0.1:4321","token":"rha1.adopted"}"#)
        .expect("write adopted cfg");
    let stale_cfg = adopt_mcp_dir.join("codex-stale-shim.json");
    droppen_base::fsutil::write_private(&stale_cfg, b"{}").expect("write stale cfg");
    let cli_pid = {
        let permit = adopt_providers.gate().permit().await;
        droppen_provider::testing::shims_run_as(tests::SHIMS);
        let link = shim::spawn_via_shim(shim::Spawn {
            permit: &permit,
            sidecars: &sidecars,
            program: "codex",
            args: &["app-server".to_string()],
            workdir: Some(&adopt_work),
            env: &clean_env_bare(),
            buffer_bytes: None,
        })
        .await
        .expect("spawn detached codex");
        link.claude_pid()
        // `link` and `permit` drop here, simulating a server that exited while
        // the shim+codex process stayed alive.
    };
    adopt_registry.host.journal.add(runs::RunRecord {
        run_id: "adopted-run".into(),
        source: Source::Codex,
        session_id: ADOPTED_ID.into(),
        cwd: Some(adopt_work.to_string_lossy().into()),
        cli_pid,
        started_at: iso8601(SystemTime::now()),
        pid_token: procs::start_token(cli_pid),
        resident: false,
        shim: Some("adopted-shim".into()),
        payload: CodexRun {
            codex: Some(State::default()),
            ..CodexRun::default()
        },
    });
    let report = adopt_providers.adopt_all().await;
    assert_eq!(report.recovered, 1, "detached codex app-server must be re-attached");
    assert!(adopted_cfg.exists(), "orphan sweep must preserve re-attached live run's config");
    assert!(!stale_cfg.exists(), "orphan sweep must delete unreferenced config");
    retire_all(codex(&adopt_providers), &[ADOPTED_ID]).await;
    assert!(!adopted_cfg.exists(), "retiring the adopted run deletes its config");
}

/// A cold Codex `thread/resume` fills open `model`, `effort`, and `permission`
/// from `SendOptions::picks` (and drops an unrecognized stale permission pick
/// rather than failing the send).
#[tokio::test]
async fn cold_codex_resume_applies_persisted_picks_and_ignores_stale_permission() {
    const THREAD: &str = "0199c1a1-0000-4000-8000-000000000099";
    let home = tempfile::tempdir().expect("tempdir");
    let (_path, registry) = fake_codex_registry(home.path(), "codex-cold-picks");
    let providers = codex_only(&registry);
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    let log = work.join("codex-stdin.jsonl");

    let options = SendOptions {
        picks: droppen_provider::Picks {
            model: Some("gpt-5.4".into()),
            effort: Some("high".into()),
            permission: Some("read-only".into()),
        },
        ..SendOptions::default()
    };
    codex(&providers)
        .codex_deliver(
            providers.gate(),
            Some(THREAD),
            Some(work.to_str().expect("utf8")),
            "cold resume with picks",
            &options,
            None,
        )
        .await
        .expect("cold resume succeeds");

    let handle = codex(&providers).codex_handle(THREAD).expect("resident");
    for _ in 0..500 {
        if !handle.busy() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let requests: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .expect("rpc log")
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let turn_start = requests
        .iter()
        .find(|r| r["method"] == "turn/start")
        .expect("turn/start recorded");
    assert_eq!(turn_start["params"]["model"], "gpt-5.4");
    assert_eq!(turn_start["params"]["effort"], "high");
    assert_eq!(turn_start["params"]["sandboxPolicy"]["type"], "readOnly");

    retire(&handle).await.expect("retired");

    // Second cold resume with a stale/invalid permission pick AND an effort not
    // accepted by the cached model must drop both stale picks rather than fail.
    let cache_dir = home.path().join(".codex");
    std::fs::create_dir_all(&cache_dir).expect("codex cache dir");
    std::fs::write(
        cache_dir.join("models_cache.json"),
        serde_json::json!({
            "models": [{
                "slug": "gpt-5.4",
                "visibility": "list",
                "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}]
            }]
        })
        .to_string(),
    )
    .expect("models_cache.json");
    let stale_options = SendOptions {
        picks: droppen_provider::Picks {
            model: Some("gpt-5.4".into()),
            effort: Some("xhigh".into()),
            permission: Some("unknown-stale-mode".into()),
        },
        ..SendOptions::default()
    };
    codex(&providers)
        .codex_deliver(
            providers.gate(),
            Some(THREAD),
            Some(work.to_str().expect("utf8")),
            "cold resume with stale perm",
            &stale_options,
            None,
        )
        .await
        .expect("stale stored permission and effort are ignored instead of failing");
    let handle2 = codex(&providers).codex_handle(THREAD).expect("resident 2");
    for _ in 0..500 {
        if !handle2.busy() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let requests2: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .expect("rpc log 2")
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let turn_starts: Vec<&serde_json::Value> = requests2.iter().filter(|r| r["method"] == "turn/start").collect();
    assert_eq!(turn_starts.len(), 2, "two turn/start requests expected: {turn_starts:?}");
    let second_params = &turn_starts[1]["params"];
    assert_eq!(second_params["model"], "gpt-5.4");
    assert!(
        second_params.get("effort").is_none_or(serde_json::Value::is_null),
        "stale effort not in models_cache must be dropped: {second_params}"
    );
    assert!(
        second_params.get("sandboxPolicy").is_none_or(serde_json::Value::is_null),
        "stale permission must be dropped from turn/start params: {second_params}"
    );
    // M4: dropped stale picks must surface as visible session notices!
    let notices = registry.host.session_notices(Source::Codex, THREAD);
    assert!(
        notices.iter().any(|n| n.contains("unknown-stale-mode"))
            && notices.iter().any(|n| n.contains("xhigh")),
        "M4: skipped stale permission and effort must produce visible session notices: {notices:?}"
    );
    retire(&handle2).await.expect("retired 2");
}

/// M1 (Codex): two concurrent sends arriving while the app-server is in its
/// idle-exit window (`RetirePhase::Retiring`) MUST wait for retirement to finish
/// and BOTH deliver cleanly without losing messages or failing with `Busy`.
#[tokio::test]
async fn codex_concurrent_sends_during_idle_exit_window_both_deliver() {
    let (_home, _path, _registry, providers, work) = unheld("codex-m1");
    let runs = codex(&providers).clone();
    runs.set_idle_override(Some(Some(Duration::from_millis(120))));

    // Arm `exit-hold` so the first process stays in `RetirePhase::Retiring` long enough
    // for two concurrent sends to race directly against the closing handle.
    std::fs::write(work.join("exit-hold"), "").expect("arm exit-hold");
    let work_str = work.to_string_lossy().into_owned();
    let (id, _) = runs
        .codex_deliver(providers.gate(), None, Some(&work_str), "initial", &SendOptions::default(), None)
        .await
        .expect("initial turn");

    // Wait until the fake codex has received stdin EOF and entered `exit-hold`.
    for _ in 0..400 {
        if work.join("exit-holding").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(work.join("exit-holding").exists(), "codex must have entered idle exit window");
    assert!(
        runs.codex_handle(&id).is_some_and(|h| h.is_retiring()),
        "handle must be in Retiring phase while closing"
    );

    // Fire TWO concurrent sends into the retiring handle.
    let s1 = {
        let (runs, providers, work_str, id) = (runs.clone(), providers.clone(), work_str.clone(), id.clone());
        tokio::spawn(async move {
            runs.codex_deliver(providers.gate(), Some(&id), Some(&work_str), "concurrent-1", &SendOptions::default(), None).await
        })
    };
    let s2 = {
        let (runs, providers, work_str, id) = (runs.clone(), providers.clone(), work_str.clone(), id.clone());
        tokio::spawn(async move {
            runs.codex_deliver(providers.gate(), Some(&id), Some(&work_str), "concurrent-2", &SendOptions::default(), None).await
        })
    };
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Release the exiting process so it completes retirement cleanly.
    runs.set_idle_override(Some(None));
    std::fs::remove_file(work.join("exit-hold")).expect("release exit-hold");

    s1.await.expect("join s1").expect("concurrent send 1 must succeed");
    s2.await.expect("join s2").expect("concurrent send 2 must succeed");

    for _ in 0..400 {
        let texts = sent_texts(&work);
        if texts.iter().any(|t| t == "concurrent-1") && texts.iter().any(|t| t == "concurrent-2") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let texts = sent_texts(&work);
    assert!(
        texts.iter().any(|t| t == "concurrent-1") && texts.iter().any(|t| t == "concurrent-2"),
        "both concurrent sends must be delivered after cold resume: {texts:?}"
    );
    retire_all(&runs, &[&id]).await;
}

/// L10 + N1 + N2 (Codex):
/// 1. `alerts.retired` is invoked WITHOUT holding `codex_servers` lock (calling
///    `runs.codex_handle` inside `retired()` would deadlock otherwise);
/// 2. When an idle app-server ignores SIGTERM, the driver transitions to
///    `TimedOut`, emits `retire_timeout`, KEEPS the session claim held, and
///    refuses sends cleanly instead of writing into closed stdin;
/// 3. Once the wedged process exits externally, the driver tears down the handle
///    and releases the claim so the next message cold-resumes cleanly;
/// 4. Explicitly archiving a `TimedOut` session force-reclaims the wedged process
///    and completes archiving without restarting the server.
#[tokio::test]
async fn codex_ignored_sigterm_transitions_to_timed_out_and_alerts() {
    struct SpyAlerts {
        timeouts: std::sync::Mutex<Vec<(Source, String, String)>>,
        retired_saw_visible: std::sync::Mutex<Vec<bool>>,
        runs: Arc<CodexRuns>,
    }
    impl droppen_provider::Alerts for SpyAlerts {
        fn turn(
            &self,
            _: Arc<Paths>,
            _: Source,
            _: String,
            _: droppen_sessions::InjectionRunState,
            _: Option<String>,
            _: bool,
            _: droppen_sessions::DriverStates,
        ) {
        }
        fn question(&self, _: Arc<Paths>, _: Source, _: String, _: String) {}
        fn rotation(
            &self,
            _: Arc<Paths>,
            _: Source,
            _: String,
            _: droppen_sessions::account::RotationOutcome,
            _: droppen_sessions::account::RotationTrigger,
            _: String,
        ) {
        }
        fn retired(&self, _source: Source, id: &str) {
            // N1 + L5: acquiring `codex_servers` lock here must NOT deadlock,
            // and the retiring handle must still report `visible() == true`.
            let visible = self.runs.codex_handle(id).is_some_and(|h| h.visible());
            self.retired_saw_visible.lock().unwrap().push(visible);
        }
        fn retire_timeout(&self, _paths: Arc<Paths>, source: Source, id: String, message: String) {
            self.timeouts.lock().unwrap().push((source, id, message));
        }
    }

    let (_home, _path, registry, providers, work) = unheld("codex-l10");
    let runs = codex(&providers).clone();
    let spy = Arc::new(SpyAlerts {
        timeouts: std::sync::Mutex::new(Vec::new()),
        retired_saw_visible: std::sync::Mutex::new(Vec::new()),
        runs: runs.clone(),
    });
    registry.host.attach_alerts(spy.clone());
    runs.set_idle_override(Some(Some(Duration::from_millis(100))));
    runs.set_retire_graces(Duration::from_millis(150), Duration::from_millis(150));

    std::fs::write(work.join("ignore-sigterm"), "").expect("arm ignore-sigterm");
    let work_str = work.to_string_lossy().into_owned();
    let (id, _) = runs
        .codex_deliver(providers.gate(), None, Some(&work_str), "wedged", &SendOptions::default(), None)
        .await
        .expect("start wedged codex");

    // Wait for retire_timeout alert to fire.
    for _ in 0..400 {
        if !spy.timeouts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let alerts = spy.timeouts.lock().unwrap().clone();
    assert_eq!(alerts.len(), 1, "expected 1 retire_timeout alert: {alerts:?}");
    assert_eq!(alerts[0].0, Source::Codex);
    assert_eq!(alerts[0].1, id);
    assert_eq!(
        spy.retired_saw_visible.lock().unwrap().as_slice(),
        &[true],
        "N1+L5: alerts.retired must run outside codex_servers lock while handle is still visible"
    );

    // N2: While wedged in `TimedOut`, the session claim MUST stay held so no
    // second CLI can attach to the thread, and sending returns a clear SIGTERM error.
    assert!(
        providers.gate().lease(Source::Codex, &id).is_err(),
        "N2: TimedOut driver must keep session claim held while wedged process is alive"
    );
    assert!(
        runs.codex_handle(&id).is_some_and(|h| !h.alive() && h.is_retiring()),
        "TimedOut handle must report alive()=false and is_retiring()=true"
    );
    let err = runs
        .codex_deliver(providers.gate(), Some(&id), Some(&work_str), "after timeout", &SendOptions::default(), None)
        .await
        .expect_err("send into TimedOut handle must fail cleanly");
    assert!(
        err.to_string().contains("SIGTERM") || err.to_string().contains("still exiting"),
        "unexpected error for TimedOut send: {err}"
    );

    // N2 recovery: kill the wedged process externally (as the alert instructs) ->
    // the watch loop observes exit, removes the handle, releases the claim, and
    // the next `codex_deliver` cold-resumes cleanly!
    let _ = std::fs::remove_file(work.join("ignore-sigterm"));
    let wedged_pid = std::fs::read_to_string(work.join("wedged-pid.txt"))
        .expect("wedged pid")
        .trim()
        .parse::<u32>()
        .expect("numeric wedged pid");
    unsafe { libc::kill(wedged_pid as libc::pid_t, libc::SIGKILL) };

    for _ in 0..200 {
        if runs.codex_handle(&id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        runs.codex_handle(&id).is_none(),
        "N2: handle must be removed once wedged process exits"
    );
    runs.codex_deliver(providers.gate(), Some(&id), Some(&work_str), "recovered-turn", &SendOptions::default(), None)
        .await
        .expect("N2: cold resume must succeed once wedged process exits");
    for _ in 0..200 {
        if sent_texts(&work).iter().any(|t| t == "recovered-turn") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        sent_texts(&work).iter().any(|t| t == "recovered-turn"),
        "N2: recovered turn must be delivered after cold resume"
    );

    // N2 forced archive: wait for recovered-turn to retire cleanly, then arm
    // `ignore-sigterm` BEFORE spawning a second wedged process and verify
    // `archive_codex` force-reclaims it and archives cleanly!
    for _ in 0..200 {
        if runs.codex_handle(&id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    std::fs::write(work.join("ignore-sigterm"), "").expect("re-arm ignore-sigterm");
    let _ = std::fs::remove_file(work.join("wedged-pid.txt"));
    runs.codex_deliver(providers.gate(), Some(&id), Some(&work_str), "wedged-for-archive", &SendOptions::default(), None)
        .await
        .expect("start second wedged codex");
    for _ in 0..400 {
        if spy.timeouts.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(spy.timeouts.lock().unwrap().len() >= 2, "second TimedOut alert expected");
    runs.archive_codex(providers.gate(), &id)
        .await
        .expect("N2: explicit archive must force-reclaim a TimedOut Codex process");
    let _ = std::fs::remove_file(work.join("ignore-sigterm"));
}

/// M7 (Codex idle-exit guards):
/// 1. Corrupt `state_5.sqlite` fails closed and blocks idle exit;
/// 2. Active subagent thread in `state_5.sqlite` blocks idle exit until done;
/// 3. Non-MCP child process blocks idle exit until it exits;
/// 4. Queued message blocks idle exit and drains before retiring.
#[tokio::test]
async fn codex_idle_exit_guards_subagent_fail_closed_child_and_queue() {
    let (home, _path, _registry, providers, work) = unheld("codex-m7-guards");
    let runs = codex(&providers).clone();
    runs.set_idle_override(Some(Some(Duration::from_millis(180))));

    // 1. Corrupt state_5.sqlite -> fail-closed blocks idle exit!
    let codex_dir = home.path().join(".codex");
    std::fs::create_dir_all(&codex_dir).unwrap();
    let db_path = codex_dir.join("state_5.sqlite");
    std::fs::write(&db_path, b"corrupt-sqlite").unwrap();

    let work_str = work.to_string_lossy().into_owned();
    let (id, _) = runs
        .codex_deliver(providers.gate(), None, Some(&work_str), "guard-1", &SendOptions::default(), None)
        .await
        .expect("start codex");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        runs.codex_handle(&id).is_some_and(|h| h.alive()),
        "H1: corrupt state_5.sqlite must fail-closed and block Codex idle exit"
    );

    // 2. Replace with valid state_5.sqlite containing an ACTIVE subagent thread -> still blocked!
    std::fs::remove_file(&db_path).unwrap();
    let sub_rollout = home.path().join("sub-active.jsonl");
    std::fs::write(
        &sub_rollout,
        "{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n",
    )
    .unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, archived INTEGER, updated_at INTEGER, updated_at_ms INTEGER, agent_nickname TEXT, agent_role TEXT, title TEXT);
             CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, rollout_path, archived, updated_at, updated_at_ms) VALUES ('sub-1', ?1, 0, ?2, NULL)",
            rusqlite::params![sub_rollout.to_string_lossy().to_string(), now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id) VALUES (?1, 'sub-1')",
            rusqlite::params![&id],
        )
        .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        runs.codex_handle(&id).is_some_and(|h| h.alive()),
        "M7: active subagent thread must block Codex idle exit"
    );

    // 3. Complete the subagent AND spawn a non-MCP child (`sleep 60`) -> child blocks idle exit!
    std::fs::write(
        &sub_rollout,
        "{\"timestamp\":\"2026-01-01T00:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
    )
    .unwrap();
    std::fs::write(work.join("spawn-child"), "").unwrap();
    runs.codex_deliver(providers.gate(), Some(&id), Some(&work_str), "spawn-child-turn", &SendOptions::default(), None)
        .await
        .expect("turn spawning child");
    let mut child_pid = None;
    for _ in 0..200 {
        if let Ok(raw) = std::fs::read_to_string(work.join("child-pid.txt")) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                child_pid = Some(pid);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let child_pid = child_pid.expect("numeric child pid");
    tokio::time::sleep(Duration::from_millis(550)).await;
    assert!(
        runs.codex_handle(&id).is_some_and(|h| h.alive()),
        "M7: live non-MCP child must block Codex idle exit"
    );

    // Kill the non-MCP child AND send a slow turn + queued follow-up -> must stay warm until queue drains!
    unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGKILL) };
    std::fs::write(work.join("sleep.txt"), "0.35").unwrap();
    runs.codex_deliver(providers.gate(), Some(&id), Some(&work_str), "slow-turn", &SendOptions::default(), None)
        .await
        .expect("slow turn");
    runs.codex_deliver(providers.gate(), Some(&id), Some(&work_str), "queued-follow-up", &SendOptions::default(), None)
        .await
        .expect("queued follow-up");
    // Once both slow-turn and queued-follow-up finish and no child remains, idle exit retires cleanly!
    for _ in 0..400 {
        if runs.codex_handle(&id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(runs.codex_handle(&id).is_none(), "Codex must retire once child gone and queue drained");
    let texts = sent_texts(&work);
    assert!(
        texts.iter().any(|t| t == "queued-follow-up"),
        "queued message must have run before retirement: {texts:?}"
    );
}

/// R3-A (Codex `TimedOut` explicit-archive SIGKILL exception):
/// 1. When `pid_token` is missing, strict verification MUST refuse `SIGKILL`,
///    return an explicit error, and leave the process untouched;
/// 2. When `pid_token` matches, explicit archive MUST `SIGKILL` ONLY the main
///    Codex PID (never its process group): a same-pgid child receives `SIGTERM`
///    via #773's `terminate_verified_children` (proving it was not group-killed),
///    and `ArchiveCleanup` records `force_killed` as `"pid <pid>: <basename>"`
///    with zero command-line arguments alongside `terminated_children`.
#[tokio::test]
async fn codex_r3a_force_kill_strict_token_main_pid_only_and_reports_cleanup() {
    struct TimeoutSpy {
        count: std::sync::atomic::AtomicUsize,
    }
    impl droppen_provider::Alerts for TimeoutSpy {
        fn turn(
            &self,
            _: Arc<Paths>,
            _: Source,
            _: String,
            _: droppen_sessions::InjectionRunState,
            _: Option<String>,
            _: bool,
            _: droppen_sessions::DriverStates,
        ) {
        }
        fn question(&self, _: Arc<Paths>, _: Source, _: String, _: String) {}
        fn rotation(
            &self,
            _: Arc<Paths>,
            _: Source,
            _: String,
            _: droppen_sessions::account::RotationOutcome,
            _: droppen_sessions::account::RotationTrigger,
            _: String,
        ) {
        }
        fn retire_timeout(&self, _: Arc<Paths>, _: Source, _: String, _: String) {
            self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    let (_home, _path, registry, providers, work) = unheld("codex-r3a");
    let runs = codex(&providers).clone();
    let spy = Arc::new(TimeoutSpy {
        count: std::sync::atomic::AtomicUsize::new(0),
    });
    registry.host.attach_alerts(spy.clone());
    runs.set_idle_override(Some(Some(Duration::from_millis(100))));
    runs.set_retire_graces(Duration::from_millis(120), Duration::from_millis(120));

    // Part 1: missing `pid_token` -> refuses SIGKILL and keeps process alive.
    runs.set_drop_pid_token_for_test(true);
    std::fs::write(work.join("ignore-sigterm"), "").expect("arm ignore-sigterm");
    let work_str = work.to_string_lossy().into_owned();
    let (id1, _) = runs
        .codex_deliver(providers.gate(), None, Some(&work_str), "missing-token", &SendOptions::default(), None)
        .await
        .expect("start wedged codex 1");
    for _ in 0..400 {
        if spy.count.load(std::sync::atomic::Ordering::SeqCst) >= 1 && work.join("wedged-pid.txt").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(spy.count.load(std::sync::atomic::Ordering::SeqCst) >= 1, "expected TimedOut 1");
    let wedged_pid1 = std::fs::read_to_string(work.join("wedged-pid.txt"))
        .expect("wedged pid 1")
        .trim()
        .parse::<u32>()
        .expect("numeric pid 1");

    let err = runs
        .archive_codex(providers.gate(), &id1)
        .await
        .expect_err("R3-A: missing pid_token must refuse SIGKILL");
    assert!(
        err.to_string().contains("start token"),
        "expected strict start-token refusal error: {err}"
    );
    assert!(
        droppen_base::procs::alive(wedged_pid1),
        "R3-A: wedged process must remain alive when strict start-token check refuses SIGKILL"
    );

    // Clean up part 1 externally so the driver releases its claim cleanly.
    let _ = std::fs::remove_file(work.join("ignore-sigterm"));
    unsafe { libc::kill(wedged_pid1 as libc::pid_t, libc::SIGKILL) };
    for _ in 0..200 {
        if runs.codex_handle(&id1).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(runs.codex_handle(&id1).is_none(), "part 1 handle cleaned up");

    // Part 2: matching `pid_token` + same-pgid child -> SIGKILL ONLY main PID;
    // child receives SIGTERM (writes marker) and cleanup reports basename only.
    runs.set_drop_pid_token_for_test(false);
    let _ = std::fs::remove_file(work.join("wedged-pid.txt"));
    let _ = std::fs::remove_file(work.join("wedged-child-pid.txt"));
    let _ = std::fs::remove_file(work.join("wedged-child-got-sigterm"));
    std::fs::write(work.join("ignore-sigterm"), "").expect("arm ignore-sigterm 2");

    let (id2, _) = runs
        .codex_deliver(providers.gate(), None, Some(&work_str), "strict-kill", &SendOptions::default(), None)
        .await
        .expect("start wedged codex 2");
    for _ in 0..400 {
        if spy.count.load(std::sync::atomic::Ordering::SeqCst) >= 2 && work.join("wedged-pid.txt").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(spy.count.load(std::sync::atomic::Ordering::SeqCst) >= 2, "expected TimedOut 2");
    // Spawn the same-pgid child ONLY AFTER `TimedOut` so the earlier `Retiring`
    // SIGTERM has already passed and only post-SIGKILL `terminate_verified_children`
    // can signal it.
    std::fs::write(work.join("spawn-wedged-child"), "").expect("arm spawn-wedged-child");
    for _ in 0..200 {
        if work.join("wedged-child-pid.txt").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(work.join("wedged-child-pid.txt").exists(), "wedged child spawned");
    let wedged_pid2 = std::fs::read_to_string(work.join("wedged-pid.txt"))
        .expect("wedged pid 2")
        .trim()
        .parse::<u32>()
        .expect("numeric pid 2");
    let child_pid = std::fs::read_to_string(work.join("wedged-child-pid.txt"))
        .expect("child pid")
        .trim()
        .parse::<u32>()
        .expect("numeric child pid");

    let cleanup = runs
        .archive_codex(providers.gate(), &id2)
        .await
        .expect("R3-A: matching pid_token must force-reclaim main PID and archive cleanly");
    let _ = std::fs::remove_file(work.join("ignore-sigterm"));
    let _ = std::fs::remove_file(work.join("spawn-wedged-child"));

    let fk = cleanup
        .force_killed
        .as_deref()
        .expect("R3-A: force_killed must record the force-killed main PID");
    assert!(
        fk.starts_with(&format!("pid {wedged_pid2}: ")),
        "force_killed must identify main pid with basename only: {fk}"
    );
    assert!(
        !fk.contains("app-server") && !fk.contains("--"),
        "R3-A: force_killed must never contain command-line arguments: {fk}"
    );
    assert!(
        work.join("wedged-child-got-sigterm").exists(),
        "R3-A: same-pgid child must receive SIGTERM via triple verification, NOT group SIGKILL!"
    );
    assert!(
        cleanup
            .terminated_children
            .iter()
            .any(|label| label.starts_with(&format!("pid {child_pid}: "))),
        "R3-A: SIGTERM'd child must be reported in terminated_children: {cleanup:?}"
    );
    assert!(
        cleanup.surviving_children.is_empty(),
        "no surviving children expected after child accepted SIGTERM: {cleanup:?}"
    );

    // Part 3 (R4-2): When the process table cannot be read during `TimedOut`
    // explicit-archive force-kill, report child status explicitly as unknown
    // instead of claiming zero surviving children.
    let _ = std::fs::remove_file(work.join("wedged-pid.txt"));
    std::fs::write(work.join("ignore-sigterm"), "").expect("arm ignore-sigterm 3");
    let (id3, _) = runs
        .codex_deliver(providers.gate(), None, Some(&work_str), "ps-unavailable", &SendOptions::default(), None)
        .await
        .expect("start wedged codex 3");
    for _ in 0..400 {
        if spy.count.load(std::sync::atomic::Ordering::SeqCst) >= 3 && work.join("wedged-pid.txt").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(spy.count.load(std::sync::atomic::Ordering::SeqCst) >= 3, "expected TimedOut 3");
    let wedged_pid3 = std::fs::read_to_string(work.join("wedged-pid.txt"))
        .expect("wedged pid 3")
        .trim()
        .parse::<u32>()
        .expect("numeric pid 3");
    // Swap in a failing process-table lister ONLY after entering TimedOut so
    // the pre-TimedOut idle-exit probe can retire normally, then archive!
    runs.set_process_cache_for_test(droppen_provider::children::ProcessTableCache::with_lister(Arc::new(
        || Box::pin(std::future::ready(None)),
    )));
    let cleanup3 = runs
        .archive_codex(providers.gate(), &id3)
        .await
        .expect("R4-2: archive succeeds even when ps is unavailable");
    let _ = std::fs::remove_file(work.join("ignore-sigterm"));
    assert_eq!(
        cleanup3.force_killed.as_deref(),
        Some(format!("pid {wedged_pid3}: codex").as_str()),
        "R4-2: force_killed falls back to pid + codex basename when ps is unavailable: {cleanup3:?}"
    );
    assert!(
        cleanup3.terminated_children.is_empty(),
        "no children can be claimed terminated when ps failed: {cleanup3:?}"
    );
    assert!(
        cleanup3
            .surviving_children
            .iter()
            .any(|s| s.contains("unknown") && s.contains("process table")),
        "R4-2: ps failure must explicitly report unknown child status in surviving_children: {cleanup3:?}"
    );
}

/// Every JSON-RPC line the fake Codex app server read on stdin, in order.
fn sent_requests(work: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(work.join("codex-stdin.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("json"))
        .collect()
}

/// Resuming a thread whose full history would exceed the 32 MiB shim line cap
/// succeeds quickly because `thread/resume` asks Codex to omit `thread.turns`,
/// allowing `turn/start` to proceed normally.
#[tokio::test]
async fn codex_resume_excludes_turns_for_oversized_history() {
    const THREAD: &str = "0199c1a1-0000-4000-8000-000000000866";
    const OVERSIZED_BYTES: usize = 34 * 1024 * 1024;
    let (_home, _path, _registry, providers, work) = unheld("codex-resume-oversized");
    std::fs::write(work.join("resume-oversized-bytes.txt"), OVERSIZED_BYTES.to_string()).expect("oversized fixture");
    let work_str = work.to_string_lossy().into_owned();
    let runs = codex(&providers).clone();

    let started = Instant::now();
    let result = runs
        .codex_deliver(providers.gate(), Some(THREAD), Some(&work_str), "hello after big history", &SendOptions::default(), None)
        .await;
    let elapsed = started.elapsed();
    let methods: Vec<String> = sent_requests(&work)
        .into_iter()
        .filter_map(|req| req["method"].as_str().map(str::to_owned))
        .collect();
    assert!(
        result.is_ok(),
        "resume should succeed without waiting out the RPC timeout (elapsed={elapsed:?}, stdin_methods={methods:?}): {result:?}"
    );

    for _ in 0..500 {
        if sent_texts(&work) == ["hello after big history"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sent_texts(&work), ["hello after big history"]);
    let requests = sent_requests(&work);
    let resume = requests
        .iter()
        .find(|req| req["method"] == "thread/resume")
        .expect("thread/resume sent");
    assert_eq!(resume["params"]["excludeTurns"], Value::Bool(true));

    retire_all(&runs, &[THREAD]).await;
}

/// `excludeTurns: true` is sent on `thread/resume` and omitted on `thread/start`.
#[tokio::test]
async fn codex_start_omits_exclude_turns_while_resume_sends_it() {
    const RESUMED: &str = "0199c1a1-0000-4000-8000-000000000867";
    let (_home, _path, _registry, providers, work) = unheld("codex-exclude-turns-presence");
    let work_str = work.to_string_lossy().into_owned();
    let runs = codex(&providers).clone();

    let (started_id, _) = runs
        .codex_deliver(providers.gate(), None, Some(&work_str), "brand new", &SendOptions::default(), None)
        .await
        .expect("new thread succeeds");
    runs.codex_deliver(providers.gate(), Some(RESUMED), Some(&work_str), "resumed", &SendOptions::default(), None)
        .await
        .expect("resumed thread succeeds");

    let requests = sent_requests(&work);
    let start_req = requests
        .iter()
        .find(|req| req["method"] == "thread/start")
        .expect("thread/start recorded");
    assert!(
        start_req["params"].get("excludeTurns").is_none(),
        "thread/start must not send excludeTurns: {start_req}"
    );
    let resume_req = requests
        .iter()
        .find(|req| req["method"] == "thread/resume")
        .expect("thread/resume recorded");
    assert_eq!(
        resume_req["params"]["excludeTurns"],
        Value::Bool(true),
        "thread/resume must send excludeTurns: true: {resume_req}"
    );

    retire_all(&runs, &[&started_id, RESUMED]).await;
}

/// When an older Codex rejects `excludeTurns` (for example `-32600` requiring
/// `experimentalApi`), Droppen retries `thread/resume` once without
/// `excludeTurns`, never loops if the retry also fails, and never retries
/// unrelated errors.
#[tokio::test]
async fn codex_resume_falls_back_once_when_legacy_codex_rejects_exclude_turns() {
    const RECOVERED: &str = "0199c1a1-0000-4000-8000-000000000868";
    const ALWAYS_FAILS: &str = "0199c1a1-0000-4000-8000-000000000869";
    const UNRELATED: &str = "0199c1a1-0000-4000-8000-00000000086a";
    let (home, _path, _registry, providers, work) = unheld("codex-resume-fallback");
    let runs = codex(&providers).clone();

    // 1. Legacy Codex rejects `excludeTurns: true`, then accepts the retry without it.
    std::fs::write(work.join("resume-reject-exclude-turns.txt"), "once").expect("reject once");
    let work_str = work.to_string_lossy().into_owned();
    runs.codex_deliver(providers.gate(), Some(RECOVERED), Some(&work_str), "after fallback", &SendOptions::default(), None)
        .await
        .expect("fallback resume succeeds");
    for _ in 0..500 {
        if sent_texts(&work) == ["after fallback"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sent_texts(&work), ["after fallback"]);
    let resumes: Vec<Value> = sent_requests(&work)
        .into_iter()
        .filter(|req| req["method"] == "thread/resume")
        .collect();
    assert_eq!(resumes.len(), 2, "expected initial attempt + one fallback: {resumes:?}");
    assert_eq!(resumes[0]["params"]["excludeTurns"], Value::Bool(true));
    assert!(resumes[1]["params"].get("excludeTurns").is_none());
    assert_eq!(
        std::fs::read_to_string(work.join("codex-calls.txt")).unwrap_or_default().lines().count(),
        1,
        "fallback retries on the same app-server process without respawning"
    );
    retire_all(&runs, &[RECOVERED]).await;

    // 2. If the retry also returns the same rejection, stop after exactly one retry.
    let work_always = home.path().join("work-always");
    std::fs::create_dir_all(&work_always).expect("work-always");
    std::fs::write(work_always.join("resume-reject-exclude-turns.txt"), "always-experimental").expect("reject always");
    let work_always_str = work_always.to_string_lossy().into_owned();
    let err = runs
        .codex_deliver(providers.gate(), Some(ALWAYS_FAILS), Some(&work_always_str), "still fails", &SendOptions::default(), None)
        .await
        .expect_err("persistent rejection must fail");
    assert!(err.to_string().contains("experimentalApi"), "{err}");
    let always_resumes: Vec<Value> = sent_requests(&work_always)
        .into_iter()
        .filter(|req| req["method"] == "thread/resume")
        .collect();
    assert_eq!(always_resumes.len(), 2, "must retry at most once: {always_resumes:?}");
    assert_eq!(always_resumes[0]["params"]["excludeTurns"], Value::Bool(true));
    assert!(always_resumes[1]["params"].get("excludeTurns").is_none());

    // 3. Unrelated `-32600` error (e.g. thread not found) must not trigger a retry.
    let work_unrelated = home.path().join("work-unrelated");
    std::fs::create_dir_all(&work_unrelated).expect("work-unrelated");
    std::fs::write(work_unrelated.join("resume-reject-exclude-turns.txt"), "unrelated").expect("reject unrelated");
    let work_unrelated_str = work_unrelated.to_string_lossy().into_owned();
    let err = runs
        .codex_deliver(providers.gate(), Some(UNRELATED), Some(&work_unrelated_str), "missing", &SendOptions::default(), None)
        .await
        .expect_err("unrelated error must fail");
    assert!(err.to_string().contains("thread not found"), "{err}");
    let unrelated_resumes: Vec<Value> = sent_requests(&work_unrelated)
        .into_iter()
        .filter(|req| req["method"] == "thread/resume")
        .collect();
    assert_eq!(unrelated_resumes.len(), 1, "unrelated -32600 must not retry: {unrelated_resumes:?}");

    // 4. Unrelated `-32600` experimental error naming a different field must not trigger a retry.
    const UNRELATED_EXPERIMENTAL: &str = "0199c1a1-0000-4000-8000-00000000086f";
    let work_unrelated_exp = home.path().join("work-unrelated-experimental");
    std::fs::create_dir_all(&work_unrelated_exp).expect("work-unrelated-experimental");
    std::fs::write(work_unrelated_exp.join("resume-reject-exclude-turns.txt"), "unrelated-experimental")
        .expect("reject unrelated experimental");
    let work_unrelated_exp_str = work_unrelated_exp.to_string_lossy().into_owned();
    let err = runs
        .codex_deliver(
            providers.gate(),
            Some(UNRELATED_EXPERIMENTAL),
            Some(&work_unrelated_exp_str),
            "other experimental",
            &SendOptions::default(),
            None,
        )
        .await
        .expect_err("unrelated experimental error must fail");
    assert!(err.to_string().contains("initialTurnsPage"), "{err}");
    let unrelated_exp_resumes: Vec<Value> = sent_requests(&work_unrelated_exp)
        .into_iter()
        .filter(|req| req["method"] == "thread/resume")
        .collect();
    assert_eq!(
        unrelated_exp_resumes.len(),
        1,
        "unrelated experimental -32600 must not retry: {unrelated_exp_resumes:?}"
    );
}

/// Every field of every event, as `name=value` text.
struct Fields(Arc<Mutex<String>>);

impl tracing::Subscriber for Fields {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Visit<'a>(&'a mut String);
        impl tracing::field::Visit for Visit<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!("{}={value:?} ", field.name()));
            }
        }
        let mut out = self.0.lock().unwrap();
        event.record(&mut Visit(&mut out));
        out.push('\n');
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// The `excludeTurns` fallback logs the rejection's JSON-RPC code and length,
/// not its message: Codex writes that message, and the log is a file people
/// paste into bug reports.
#[tokio::test]
async fn codex_exclude_turns_fallback_logs_the_code_and_length_not_the_message() {
    const THREAD: &str = "0199c1a1-0000-4000-8000-0000000008a1";
    // What tests/support/fake_codex.py answers a resume that sends `excludeTurns`.
    const REJECTION: &str = "thread/resume.excludeTurns requires experimentalApi capability";
    // The capture reaches this thread only, which is where a current-thread
    // runtime runs the handshake.
    assert_eq!(
        tokio::runtime::Handle::current().runtime_flavor(),
        tokio::runtime::RuntimeFlavor::CurrentThread
    );
    let logged = Arc::new(Mutex::new(String::new()));
    // A second dispatcher, so a call site another test thread reached first
    // still asks this thread's subscriber instead of caching "never".
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(Fields(logged.clone()));
    tracing::callsite::rebuild_interest_cache();

    let (_home, _path, _registry, providers, work) = unheld("codex-resume-fallback-log");
    let runs = codex(&providers).clone();
    std::fs::write(work.join("resume-reject-exclude-turns.txt"), "once").expect("reject once");
    let work_str = work.to_string_lossy().into_owned();
    runs.codex_deliver(providers.gate(), Some(THREAD), Some(&work_str), "after fallback", &SendOptions::default(), None)
        .await
        .expect("fallback resume succeeds");

    let text = logged.lock().unwrap().clone();
    assert!(!text.contains("experimentalApi"), "{text}");
    let line = text
        .lines()
        .find(|line| line.contains("retrying once without excludeTurns"))
        .unwrap_or_else(|| panic!("no fallback line:\n{text}"));
    assert!(
        line.contains("code=-32600") && line.contains(&format!("bytes={}", REJECTION.len())),
        "{line}"
    );
    retire_all(&runs, &[THREAD]).await;
}

/// Oversized JSON-RPC responses (carrying top-level `"id"`) fail fast within
/// seconds with a user-readable error, while oversized streaming notifications
/// (such as `item/completed` with nested `item.id` and no top-level `"id"`) are
/// skipped without interrupting the active turn.
#[tokio::test]
async fn codex_oversized_rpc_fails_fast_and_oversized_notification_is_skipped() {
    const HANDSHAKE_THREAD: &str = "0199c1a1-0000-4000-8000-00000000086b";
    const NOTIF_THREAD: &str = "0199c1a1-0000-4000-8000-00000000086c";
    const RUNTIME_RPC_THREAD: &str = "0199c1a1-0000-4000-8000-00000000086d";
    const OVERSIZED_BYTES: usize = 33 * 1024 * 1024;
    let (home, _path, registry, providers, work) = unheld("codex-oversized-handling");
    let runs = codex(&providers).clone();

    // 1. Handshake response > 32 MiB fails fast (< 5s, not 30s RPC_TIMEOUT).
    std::fs::write(work.join("resume-always-oversized-bytes.txt"), OVERSIZED_BYTES.to_string()).expect("always oversized");
    let work_str = work.to_string_lossy().into_owned();
    let started = Instant::now();
    let err = runs
        .codex_deliver(providers.gate(), Some(HANDSHAKE_THREAD), Some(&work_str), "blocked", &SendOptions::default(), None)
        .await
        .expect_err("oversized handshake response must fail");
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "expected fast failure, took {elapsed:?}: {err}");
    let msg = err.to_string();
    assert!(msg.contains("32 MiB"), "user-facing error should explain the 32 MiB limit: {msg}");
    assert!(!msg.contains("shim") && !msg.contains("JSON-RPC"), "avoid internal jargon: {msg}");
    assert!(runs.codex_handle(HANDSHAKE_THREAD).is_none(), "failed start must release handle");
    assert!(!registry.host.claim_held(Source::Codex, HANDSHAKE_THREAD), "failed start must release claim");

    // 2. Oversized `item/completed` notification (no top-level `"id"`) is skipped without interrupting the turn.
    let work_notif = home.path().join("work-notif");
    std::fs::create_dir_all(&work_notif).expect("work-notif");
    std::fs::write(work_notif.join("turn-oversized-notification-bytes.txt"), OVERSIZED_BYTES.to_string()).expect("oversized notif");
    let work_notif_str = work_notif.to_string_lossy().into_owned();
    runs.codex_deliver(providers.gate(), Some(NOTIF_THREAD), Some(&work_notif_str), "big item", &SendOptions::default(), None)
        .await
        .expect("send accepted");
    let mut completed = None;
    for _ in 0..500 {
        if let Some(inj) = providers.injection_for(Source::Codex, NOTIF_THREAD) {
            if inj.state != InjectionRunState::Running {
                completed = Some(inj);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let completed = completed.expect("turn completed after oversized notification");
    assert_eq!(completed.state, InjectionRunState::Ok, "oversized notification must not fail turn: {completed:?}");
    retire_all(&runs, &[NOTIF_THREAD]).await;

    // 3. Oversized runtime `turn/start` response (with top-level `"id"`) marks the session Failed within seconds.
    let work_rpc = home.path().join("work-runtime-rpc");
    std::fs::create_dir_all(&work_rpc).expect("work-runtime-rpc");
    std::fs::write(work_rpc.join("turn-oversized-response-bytes.txt"), OVERSIZED_BYTES.to_string()).expect("oversized turn response");
    let work_rpc_str = work_rpc.to_string_lossy().into_owned();
    let started = Instant::now();
    runs.codex_deliver(providers.gate(), Some(RUNTIME_RPC_THREAD), Some(&work_rpc_str), "big response", &SendOptions::default(), None)
        .await
        .expect("message queued to live driver");
    let mut failed = None;
    for _ in 0..250 {
        if let Some(inj) = providers.injection_for(Source::Codex, RUNTIME_RPC_THREAD) {
            if inj.state == InjectionRunState::Failed {
                failed = Some(inj);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let elapsed = started.elapsed();
    let failed = failed.expect("oversized runtime RPC response must mark session Failed promptly");
    assert!(elapsed < Duration::from_secs(5), "expected fast runtime failure, took {elapsed:?}: {failed:?}");
    let detail = failed.error.0.as_deref().unwrap_or_default();
    assert!(detail.contains("32 MiB"), "session error should explain the 32 MiB limit: {detail}");
    assert!(!detail.contains("shim") && !detail.contains("JSON-RPC"), "avoid internal jargon: {detail}");
    // Stop the lingering fake codex process so the driver cleans up cleanly.
    let _ = providers.interrupt(Source::Codex, RUNTIME_RPC_THREAD);
}

/// A `thread/resume` response larger than both the 32 MiB line cap and the
/// 100 MiB `session-shim` ring buffer still fails fast under the real shim
/// process with a user-facing 32 MiB error once the client has scanned past
/// the 32 MiB head before the ring overflows and splices a mid-line
/// `shim_gap`.
///
/// The fixture pauses briefly after writing 34 MiB so the shim reader enters
/// its oversized-discard loop before byte 100 MiB overflows the ring. An
/// unpaced >100 MiB burst against a starved reader can still lose the head
/// before 32 MiB and fall back to the RPC timeout — a known limitation until
/// the client recognizes mid-line `shim_gap` markers.
#[tokio::test]
async fn codex_oversized_resume_above_ring_cap_fails_fast() {
    const THREAD: &str = "0199c1a1-0000-4000-8000-00000000086e";
    const OVERSIZED_BYTES: usize = 110 * 1024 * 1024;
    const HEAD_BYTES: usize = 34 * 1024 * 1024;
    const PAUSE_MS: u64 = 500;
    // Pushing 110 MiB through the shim has taken over 6 s on a loaded CI
    // runner, so allow 15 s. That is still half the 30 s `RPC_TIMEOUT` a lost
    // head would wait out, so a fast failure can't be mistaken for a hang.
    const FAST_FAIL_BOUND: Duration = Duration::from_secs(15);
    let (_home, _path, registry, providers, work) = unheld("codex-resume-above-ring");
    std::fs::write(work.join("resume-always-oversized-bytes.txt"), OVERSIZED_BYTES.to_string())
        .expect("always oversized 110 MiB");
    std::fs::write(work.join("resume-oversized-pace.txt"), format!("{HEAD_BYTES} {PAUSE_MS}"))
        .expect("pace oversized head");
    let work_str = work.to_string_lossy().into_owned();
    let runs = codex(&providers).clone();

    let started = Instant::now();
    let err = runs
        .codex_deliver(providers.gate(), Some(THREAD), Some(&work_str), "blocked", &SendOptions::default(), None)
        .await
        .expect_err("110 MiB handshake response must fail fast");
    let elapsed = started.elapsed();
    assert!(elapsed < FAST_FAIL_BOUND, "expected fast failure, took {elapsed:?}: {err}");
    assert!(err.to_string().contains("32 MiB"), "{err}");
    assert!(runs.codex_handle(THREAD).is_none(), "failed start must release handle");
    assert!(!registry.host.claim_held(Source::Codex, THREAD), "failed start must release claim");
}
