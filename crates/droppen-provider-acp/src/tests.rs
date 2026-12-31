use super::*;
use crate::sessions::tests::unstamped;
use droppen_acp::augment_path;
use droppen_acp::runtime::Process;
use droppen_instance::paths::Paths;
use serde_json::json;
use std::process::Stdio;

/// Concurrent send/reopen and archive/unarchive clash regressions.
mod archive_send_clash;
/// Sessions reopened for a message, whatever becomes of its request.
mod cold_reopen;
/// Offline permission writes racing with archive, unarchive, and newer picks.
mod offline_permission_race;
/// The permission mode the row reports.
mod permission_mode;
/// Crash-recovery of pending messages across restarts.
mod restart_pending;
/// The commands a turn waits on, reported as its background tasks.
mod waiting_commands;

/// The ACP provider and no other, on the base's own injection registry
/// at a home ([`droppen_provider::testing::injection_registry`]: stand-in
/// logins, spawns decorated with nothing). No server is built.
struct AcpAlone {
    /// The home's paths, where the agents' settings and transcripts are.
    paths: Arc<Paths>,
    /// The registry ACP is registered in, which lends its spawn gate.
    providers: Arc<droppen_provider::ProviderRegistry>,
}

/// The ACP provider, registered alone.
fn acp_only(providers: &mut droppen_provider::ProviderRegistry, registry: &Arc<InjectionRegistry>) {
    providers.register(Arc::new(Acp::new(registry.clone())));
}

/// [`AcpAlone`] at `home`.
fn acp_alone(home: &Path) -> AcpAlone {
    let injections = droppen_provider::testing::injection_registry(home);
    let paths = injections.host.paths.clone();
    let providers = droppen_provider::ProviderRegistry::new(injections, acp_only);
    AcpAlone { paths, providers }
}

/// The ACP runs of `state`'s provider.
fn acp_of(state: &AcpAlone) -> Arc<AcpRuns> {
    state.providers.provider::<Acp>().expect("the ACP provider").runs().clone()
}

fn agent() -> AcpAgent {
    AcpAgent {
        id: "fake".into(),
        name: "Fake agent".into(),
        command: "/x/fake".into(),
        args: vec![],
        env: vec![],
        last_check: None,
    }
}

#[test]
fn options_an_acp_agent_cannot_honour_are_refused() {
    let agent = &agent();
    assert!(check_options(agent, &SendOptions::default()).is_ok());
    assert!(check_options(
        agent,
        &SendOptions {
            account: AccountChoice::Local,
            ..SendOptions::default()
        }
    )
    .is_ok());
    assert!(check_options(
        agent,
        &SendOptions {
            permission: Some("auto".into()),
            ..SendOptions::default()
        }
    )
    .is_ok());
    for refused in [
        SendOptions {
            account: AccountChoice::Account("a".into()),
            ..SendOptions::default()
        },
        SendOptions {
            chat: true,
            ..SendOptions::default()
        },
    ] {
        let error = check_options(agent, &refused).expect_err("refused");
        assert!(error.to_string().contains("Fake agent"), "the refusal names the agent: {error}");
    }
}

#[test]
fn a_model_or_effort_is_checked_against_what_the_agent_offers() {
    let agent = &agent();
    let offered = crate::protocol::config_options(&json!({"configOptions": [
        {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "a:x",
         "options": [{"value": "a:x", "name": "X"}, {"value": "a:y", "name": "Y"}]},
        {"id": "reasoning_effort", "name": "Effort", "category": "thought_level", "type": "select", "currentValue": "auto",
         "options": [{"value": "auto", "name": "Auto"}, {"value": "high", "name": "High"}]},
        {"id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "default",
         "options": [{"value": "default", "name": "Default"}, {"value": "accept-edits", "name": "Accept edits"}]},
    ]}));
    assert!(check_choice(agent, &offered, None, Some("a:y"), Some("high"), Some("accept-edits")).is_ok());
    assert!(check_choice(agent, &offered, None, None, None, None).is_ok());
    // A refusal names what the agent offers instead.
    let said = |refused: Result<(), InjectError>| refused.expect_err("refused").to_string();
    assert_eq!(
        said(check_choice(agent, &offered, None, Some("a:z"), None, None)),
        r#"Fake agent has no model "a:z"; it offers "a:x", "a:y""#
    );
    assert_eq!(
        said(check_choice(agent, &offered, None, None, Some("ultra"), None)),
        r#"Fake agent has no effort "ultra" for "a:x"; it offers "auto", "high""#
    );
    assert_eq!(
        said(check_choice(agent, &offered, None, None, None, Some("nope"))),
        r#"Fake agent has no permission mode "nope"; it offers "default", "accept-edits""#
    );
    assert!(
        check_choice(agent, &[], None, Some("anything"), Some("goes"), Some("anything")).is_ok(),
        "unknown yet: the agent answers"
    );
    let model_only = &offered[..1];
    let refused = check_choice(agent, model_only, None, None, Some("high"), None).expect_err("no effort to choose");
    assert!(refused.to_string().contains("offers no effort"), "{refused}");
    let refused_mode = check_choice(agent, model_only, None, None, None, Some("auto")).expect_err("no mode to choose");
    assert!(refused_mode.to_string().contains("offers no permission mode"), "{refused_mode}");
    // Legacy `modes` fallback works when `configOptions` has no `mode`.
    let legacy = crate::protocol::session_modes(&json!({
        "modes": {"currentModeId": "default", "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}]}
    }));
    assert!(check_choice(agent, model_only, legacy.as_ref(), None, None, Some("plan")).is_ok());
    let refused_legacy = check_choice(agent, model_only, legacy.as_ref(), None, None, Some("auto")).expect_err("not in legacy modes");
    assert_eq!(
        refused_legacy.to_string(),
        r#"Fake agent has no permission mode "auto"; it offers "default", "plan""#
    );
    assert!(check_choice(agent, &[], legacy.as_ref(), None, None, Some("plan")).is_ok());
    assert!(check_choice(agent, &[], legacy.as_ref(), None, None, Some("bad")).is_err());
    // Generic ACP agents do not offer Turbo (Antigravity Turbo lives in `droppen-provider-agy`).
    assert!(check_choice(agent, &offered, None, None, None, Some("turbo")).is_err());
    // Switching away from a model with no effort ladder to another model
    // defers effort validation until `Driver::configure` receives the new
    // model's updated `configOptions`.
    assert!(
        check_choice(agent, model_only, None, Some("a:y"), Some("high"), None).is_ok(),
        "switching model may unlock thought_level"
    );
    // Switching to another model with an effort not on the *previous*
    // model's ladder is also deferred to `Driver::configure`.
    assert!(check_choice(agent, &offered, None, Some("a:y"), Some("xhigh"), None).is_ok());
    // Keeping the current model still rejects unknown efforts upfront.
    assert!(check_choice(agent, &offered, None, Some("a:x"), Some("xhigh"), None).is_err());
}

/// The options an agent that publishes each model's own ladder answers a
/// fresh session with, as Antigravity does: a session-level ladder for
/// the model it starts on, and `{model}-{effort}` variants for every model.
fn per_model_ladders() -> (Vec<ConfigOption>, Vec<String>) {
    let answer = json!({
        "configOptions": [
            {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "m:neon",
             "options": [{"value": "m:neon", "name": "Neon"}, {"value": "m:carbon", "name": "Carbon"}, {"value": "m:fixed", "name": "Fixed"}]},
            {"id": "thought_level", "name": "Thinking", "category": "thought_level", "type": "select", "currentValue": "high",
             "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}, {"value": "xhigh", "name": "Extra"}]},
        ],
        "models": {"availableModels": [
            {"modelId": "m:neon-low"}, {"modelId": "m:neon-high"}, {"modelId": "m:neon-xhigh"},
            {"modelId": "m:carbon-low"}, {"modelId": "m:carbon-high"},
            {"modelId": "m:fixed"},
        ]}
    });
    (crate::protocol::config_options(&answer), crate::protocol::available_model_ids(&answer))
}

/// The effort of a message that switches models is checked against the
/// ladder of the model it switches to, where the agent publishes one, and
/// refused before anything starts with that model's rungs — never clamped
/// to another rung.
#[test]
fn an_effort_is_checked_against_the_ladder_of_the_model_switched_to() {
    let agent = &agent();
    let (offered, available) = per_model_ladders();
    let check = |model: Option<&str>, effort: Option<&str>| check_switched_effort(agent, &offered, &available, model, effort);
    assert!(check(Some("m:carbon"), Some("high")).is_ok());
    assert_eq!(
        check(Some("m:carbon"), Some("xhigh")).expect_err("carbon tops out at high").to_string(),
        r#"Fake agent has no effort "xhigh" for "m:carbon"; it offers "low", "high""#
    );
    assert_eq!(
        check(Some("m:fixed"), Some("low")).expect_err("no ladder at all").to_string(),
        r#"Fake agent has no effort "low" for "m:fixed": that model takes no effort"#
    );
    // The model it runs already is checked against the session's ladder
    // ([`check_choice`]), and a model or effort left out is no switch.
    assert!(check(Some("m:neon"), Some("xhigh")).is_ok());
    assert!(check(Some("m:carbon"), None).is_ok());
    assert!(check(None, Some("xhigh")).is_ok());
    // With no ladder of its own published, the model's is learnt once
    // switched to ([`Driver::configure`]).
    assert!(check_switched_effort(agent, &offered, &[], Some("m:carbon"), Some("xhigh")).is_ok());

    // A session running a narrower model offers only that model's rungs;
    // the model it switches to is held to its own, not to those.
    let on_carbon = crate::protocol::config_options(&json!({"configOptions": [
        {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "m:carbon",
         "options": [{"value": "m:neon", "name": "Neon"}, {"value": "m:carbon", "name": "Carbon"}, {"value": "m:fixed", "name": "Fixed"}]},
        {"id": "thought_level", "name": "Thinking", "category": "thought_level", "type": "select", "currentValue": "high",
         "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]},
    ]}));
    assert!(
        check_switched_effort(agent, &on_carbon, &available, Some("m:neon"), Some("xhigh")).is_ok(),
        "neon's own rung"
    );
    assert_eq!(
        check_switched_effort(agent, &on_carbon, &available, Some("m:neon"), Some("ultra"))
            .expect_err("not neon's")
            .to_string(),
        r#"Fake agent has no effort "ultra" for "m:neon"; it offers "low", "high", "xhigh""#
    );
}

/// What a session started with or without a model and an effort runs on,
/// as the agent says it: the picks, and its own defaults for the rest —
/// the model a fresh session runs, and the rung that model starts on.
#[tokio::test]
async fn a_start_runs_on_the_picks_and_else_on_the_agents_defaults() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let (offered, available) = per_model_ladders();
    runs.remember_acp_options("fake", &offered, &available, None);
    let agent = &agent();
    // No process runs it: what the agent offers says.
    let on = |model: Option<&'static str>, effort: Option<&'static str>| {
        let runs = runs.clone();
        async move { runs.acp_started_on(agent, "no-such-session", model, effort).await }
    };
    let owned = droppen_provider::models::StartedOn::picked;
    assert_eq!(on(None, None).await, owned(Some("m:neon"), Some("high")));
    assert_eq!(
        on(Some("m:carbon"), None).await,
        owned(Some("m:carbon"), Some("high")),
        "carbon takes the rung neon starts on"
    );
    assert_eq!(
        on(Some("m:fixed"), None).await,
        owned(Some("m:fixed"), None),
        "no effort for a model with none"
    );
    assert_eq!(on(Some("m:carbon"), Some("low")).await, owned(Some("m:carbon"), Some("low")));
    assert_eq!(on(None, Some("xhigh")).await, owned(Some("m:neon"), Some("xhigh")));
}

/// Once its first message set them, a session runs on what it reports: a
/// rung the agent moved to itself on a switch included.
#[tokio::test]
async fn a_started_session_runs_on_what_it_reports() {
    let home = tempfile::tempdir().expect("tempdir");
    let picked = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        ..SendOptions::default()
    };
    let (state, id, _) = one_turn(home.path(), "FAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high", "hi", &picked).await;
    let agent = AcpAgentRegistry::of(&state.paths).get("fake").expect("configured");
    assert_eq!(
        acp_of(&state).acp_started_on(&agent, &id, Some("openrouter:vendor/big"), None).await,
        droppen_provider::models::StartedOn::reported(Some("openrouter:vendor/big".to_owned()), Some("low".to_owned())),
        "not the rung it stood on, which big does not take"
    );
}

/// A session whose first message has not set its model and effort by the
/// time a start stops waiting runs on what it was started with, as far as
/// the answer can say — and the answer says it is not confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_waits_too_long_says_its_choice_is_unconfirmed() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    configure_fake(&state.paths, home.path(), "fake", "FAKE_AGENT_SLOW=session/set_config_option=2");
    let dir = workdirs(home.path(), &["work"]).remove(0);
    let picked = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        ..SendOptions::default()
    };
    let id = runs
        .acp_start(state.providers.gate(), "fake", &dir.to_string_lossy(), "hi", &picked)
        .await
        .expect("started");
    let agent = AcpAgentRegistry::of(&state.paths).get("fake").expect("configured");
    let started = runs.acp_started_on(&agent, &id, Some("openrouter:vendor/big"), None).await;
    assert_eq!(
        started,
        droppen_provider::models::StartedOn::picked(Some("openrouter:vendor/big"), Some("auto"))
    );
    until("the turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
}

/// A handle that keeps the last turn's end on view but knows no options —
/// another process's, starting — is not the session's word on what it
/// runs: a start that finds it answers unconfirmed.
#[tokio::test]
async fn a_handle_that_knows_no_options_is_not_the_sessions_word() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, _) = one_turn(home.path(), "", "hi", &SendOptions::default()).await;
    let runs = acp_of(&state);
    let ended = runs.acp_handle(&id).expect("its handle");
    let (tx, _rx) = mpsc::unbounded_channel();
    let starting = Handle::new(tx, "fake", Some(&ended));
    assert!(
        starting.injection().is_some() && !starting.knows_options(),
        "the last turn's end, and no options"
    );
    runs.acp_servers
        .lock()
        .unwrap()
        .insert(runs.host.key_of(Source::Acp, &id), starting.clone());
    assert_eq!(runs.acp_running_on(&id).await, None);
    let agent = AcpAgentRegistry::of(&state.paths).get("fake").expect("configured");
    assert!(!runs.acp_started_on(&agent, &id, None, None).await.confirmed);

    // Nor once it knows its options, before a turn of its own set them.
    *starting.shared().lock().unwrap() = State::opened(ended.options(), ended.modes(), ended.injection());
    assert!(starting.knows_options() && starting.injection().is_some() && starting.turns() == 0);
    assert_eq!(runs.acp_running_on(&id).await, None);
}

/// A start answers within its bound: with nothing remembered of what the
/// agent offers, it does not ask the agent, and answers with the picks.
#[tokio::test]
async fn a_start_does_not_ask_the_agent_to_say_what_it_runs_on() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    configure_fake(&state.paths, home.path(), "fake", "");
    let agent = AcpAgentRegistry::of(&state.paths).get("fake").expect("configured");
    assert_eq!(
        runs.acp_started_on(&agent, "no-such-session", Some("fake:small"), None).await,
        droppen_provider::models::StartedOn::picked(Some("fake:small"), None)
    );
    assert!(runs.offered("fake").is_none(), "the agent was not asked");
}

/// A running session's own list says each model's ladder when what the
/// agent offers is not remembered (after a restart, say): a message that
/// switches models is held to it before it is taken, and the agent is not
/// asked again for it.
#[tokio::test]
async fn a_running_session_checks_a_switch_against_its_own_list() {
    let home = tempfile::tempdir().expect("tempdir");
    let env = "FAKE_AGENT_VARIANTS=1\nFAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high";
    let (state, id, _) = one_turn(home.path(), env, "hi", &SendOptions::default()).await;
    let runs = acp_of(&state);
    runs.forget_acp_options("fake");
    let picked = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        effort: Some("auto".into()),
        ..SendOptions::default()
    };
    let refused = runs.acp_send(state.providers.gate(), &id, "x", &picked).await.expect_err("refused");
    assert_eq!(
        refused.to_string(),
        r#"fake has no effort "auto" for "openrouter:vendor/big"; it offers "low", "high""#
    );
    assert!(runs.offered("fake").is_none(), "the agent was not asked again");
}

/// An agent known to offer nothing refuses every pick before anything
/// starts — what it offers is asked once, and believed for a while — and
/// runs a session that picks nothing.
#[tokio::test]
async fn an_agent_that_offers_nothing_refuses_every_pick() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let gate = state.providers.gate();
    let log = home.path().join("calls.jsonl");
    configure_fake(
        &state.paths,
        home.path(),
        "fake",
        &format!("FAKE_AGENT_OFFERS_NOTHING=1\nFAKE_AGENT_LOG={}", log.display()),
    );
    let dir = workdirs(home.path(), &["work"]).remove(0);
    let cwd = dir.to_string_lossy();
    let probes = || std::fs::read_to_string(&log).unwrap_or_default().matches("\"initialize\"").count();
    let model = SendOptions {
        model: Some("m".into()),
        ..SendOptions::default()
    };
    for (picked, said) in [
        (model.clone(), "fake offers no model to choose"),
        (
            SendOptions {
                effort: Some("high".into()),
                ..SendOptions::default()
            },
            "fake offers no effort to choose",
        ),
        (
            SendOptions {
                permission: Some("auto".into()),
                ..SendOptions::default()
            },
            "fake offers no permission mode to choose",
        ),
    ] {
        let refused = runs.acp_start(gate, "fake", &cwd, "hi", &picked).await.expect_err("refused");
        assert_eq!(refused.to_string(), said);
    }
    assert_eq!(probes(), 1, "asked once, and remembered");
    tokio::time::sleep(EMPTY_OFFER_TTL + Duration::from_millis(50)).await;
    runs.acp_start(gate, "fake", &cwd, "hi", &model).await.expect_err("still refused");
    assert_eq!(probes(), 2, "asked again once that is old");
    assert!(runs.acp_servers.lock().unwrap().is_empty(), "nothing was started");

    let id = runs.acp_start(gate, "fake", &cwd, "hi", &SendOptions::default()).await.expect("started");
    until("the turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
    assert_eq!(
        runs.acp_handle(&id).and_then(|handle| handle.injection()).map(|turn| turn.state),
        Some(droppen_sessions::InjectionRunState::Ok)
    );
}

/// A message sent while the session's process is still starting is checked
/// as one to a session no process runs: against what the agent offers,
/// before it is taken — the starting process has said nothing yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_to_a_starting_session_is_checked_before_it_is_taken() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let runs = acp_of(&state);
    let slow = crate::agents::AcpAgentUpdate {
        name: None.into(),
        command: None.into(),
        args: None.into(),
        env: Some("FAKE_AGENT_SLOW=session/load=3".to_string()).into(),
    };
    runs.reconfigure_acp_agent(state.providers.gate(), "fake", &slow)
        .await
        .expect("reconfigured");
    until("the process to go", || runs.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
    let reopening = {
        let (runs, providers, id) = (runs.clone(), state.providers.clone(), id.clone());
        tokio::spawn(async move { runs.acp_send(providers.gate(), &id, "again", &SendOptions::default()).await })
    };
    until("session/load", || was_sent(&dir, "session/load")).await;
    assert!(
        runs.acp_handle(&id).is_some_and(|handle| handle.alive() && !handle.knows_options()),
        "still starting"
    );
    let picked = SendOptions {
        model: Some("not-a-model".into()),
        ..SendOptions::default()
    };
    let refused = runs.acp_send(state.providers.gate(), &id, "x", &picked).await.expect_err("refused");
    assert_eq!(
        refused.to_string(),
        r#"fake has no model "not-a-model"; it offers "fake:small", "openrouter:vendor/big""#
    );
    reopening.await.expect("joined").expect("taken");
    until("the reopened turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
}

#[test]
fn augment_path_preserves_order_and_appends_user_and_system_dirs() {
    let home = Path::new("/Users/ada");
    let augmented = augment_path("/custom/bin:/usr/bin", home);
    let dirs: Vec<&str> = augmented.split(':').collect();
    assert_eq!(dirs[0], "/custom/bin", "existing PATH order comes first");
    assert_eq!(dirs[1], "/usr/bin");
    assert!(dirs.contains(&"/Users/ada/.local/bin"), "{augmented}");
    assert!(dirs.contains(&"/opt/homebrew/bin"), "{augmented}");
    assert_eq!(dirs.iter().filter(|d| **d == "/usr/bin").count(), 1, "deduplicated");
}

/// A stand-in that never answers and is deaf to its input: it writes down
/// where it runs and the pid of a helper it forks into `record`, then
/// sleeps. Each record is written aside and moved into place, so a check
/// that ends the stand-in mid-way leaves it whole or absent, never empty.
fn deaf_agent(record: &Path) -> AcpAgent {
    use std::os::unix::fs::PermissionsExt;
    let program = record.join("deaf-agent");
    std::fs::write(
        &program,
        "#!/bin/sh\n\
             pwd > \"$RECORD/cwd.tmp\" && mv \"$RECORD/cwd.tmp\" \"$RECORD/cwd\"\n\
             sleep 300 &\n\
             echo $! > \"$RECORD/helper.tmp\" && mv \"$RECORD/helper.tmp\" \"$RECORD/helper\"\n\
             exec sleep 300\n",
    )
    .expect("agent");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    AcpAgent {
        command: program.to_string_lossy().into_owned(),
        env: vec![droppen_base::env_block::EnvVar {
            key: "RECORD".into(),
            value: record.to_string_lossy().into_owned(),
        }],
        ..agent()
    }
}

/// Where the stand-in ran, and its helper's pid.
fn recorded(record: &Path) -> (PathBuf, u32) {
    let read = |name: &str| std::fs::read_to_string(record.join(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
    (PathBuf::from(read("cwd").trim()), read("helper").trim().parse().expect("a pid"))
}

/// Wait for `pid` to be gone: killed. A zombie counts: the process it was
/// left to may never reap it, as a container's pid 1 need not.
async fn gone(pid: u32) {
    let zombie = || {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| stat.rsplit_once(')').map(|(_, rest)| rest.trim_start().starts_with('Z')))
            .unwrap_or(false)
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while droppen_base::procs::alive(pid) && !zombie() {
        assert!(std::time::Instant::now() < deadline, "the helper {pid} is still running");
        tokio::time::sleep(Duration::from_millis(50)).await;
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

#[tokio::test]
async fn an_agent_that_exits_on_its_own_takes_what_it_started_with_it() {
    let record = tempfile::tempdir().expect("tempdir");
    let helper = record.path().join("helper");
    let mut child = tokio::process::Command::new("/bin/sh")
        .args(["-c", "sleep 300 & echo $! > \"$1\"; exec cat >/dev/null", "sh"])
        .arg(&helper)
        .stdin(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("spawn");
    let stdin = child.stdin.take();
    let mut process = Process::new(child);
    until("the helper", || std::fs::read_to_string(&helper).is_ok_and(|pid| pid.ends_with('\n'))).await;
    let pid: u32 = std::fs::read_to_string(&helper).unwrap().trim().parse().expect("a pid");
    // Its input closes, and it exits: what it left running goes too.
    drop(stdin);
    let ending = std::time::Instant::now();
    process.end(Duration::from_secs(10)).await;
    assert!(ending.elapsed() < Duration::from_secs(5), "its exit is seen, not waited out");
    gone(pid).await;
}

#[test]
fn a_message_on_its_way_to_the_driver_keeps_the_session_busy() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = Handle::new(tx, "a", None);
    assert!(!handle.busy());
    let delivery = handle.deliver(message("hi", &SendOptions::default()), Placement::default());
    assert!(handle.busy(), "sent, not taken yet");
    drop(delivery);
    assert!(handle.busy(), "its sender gave up waiting; the message is still on its way");
    let taken = rx.try_recv();
    assert!(matches!(taken, Ok(driver::Cmd::Deliver(..))));
    drop(taken);
    assert!(!handle.busy(), "taken, or dropped with the driver");
}

/// Write `fake_acp_agent.py` into `dir/fake-agent` (executable) and return its path.
fn write_fake_agent(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("bin dir");
    let program = dir.join("fake-agent");
    std::fs::write(&program, include_str!("../../droppen-server/tests/support/fake_acp_agent.py")).expect("agent");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    program
}

/// A spawn decoration giving every ACP session one extra MCP server, a
/// bridge the stand-in is not asked to start.
struct OneExtraServer;

impl SpawnDecoration for OneExtraServer {
    fn decorate<'a>(&'a self, _source: Source, _id: &'a str, _env: &'a mut droppen_base::process_env::Env) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    fn extra_mcp_servers<'a>(&'a self, _source: Source, _id: &'a str, _agent: &'a str) -> BoxFuture<'a, droppen_provider::ExtraMcp> {
        Box::pin(async {
            droppen_provider::ExtraMcp {
                servers: vec![droppen_provider::StdioMcpServer {
                    name: "example-slow".into(),
                    command: "/bin/true".into(),
                    args: vec!["mcp-bridge".into()],
                    env: Vec::new(),
                }],
                ..droppen_provider::ExtraMcp::default()
            }
        })
    }
}

/// r2 N6: a try with the extra MCP servers that runs out of time is not
/// followed by another on the same process, which may still be on it: a
/// new process opens the session without them, and the session says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_try_that_runs_out_of_time_is_made_again_in_a_new_process_without_the_servers() {
    let home = tempfile::tempdir().expect("tempdir");
    let base = droppen_provider::testing::injection_registry(home.path());
    let paths = base.host.paths.clone();
    let injections = droppen_provider::testing::injection_registry_on(base.host.clone(), base.instance.clone(), Arc::new(OneExtraServer));
    let providers = droppen_provider::ProviderRegistry::new(injections, acp_only);
    let runs = providers.provider::<Acp>().expect("the ACP provider").runs().clone();
    *runs.open_try_override.lock().unwrap() = Some(Duration::from_millis(500));
    configure_fake(&paths, home.path(), "fake", "FAKE_AGENT_MCP_HANG=1");
    let dir = workdirs(home.path(), &["work"]).remove(0);

    let id = tokio::time::timeout(
        Duration::from_secs(30),
        runs.acp_start(providers.gate(), "fake", &dir.to_string_lossy(), "hello", &SendOptions::default()),
    )
    .await
    .expect("in time")
    .expect("started");
    until("the turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
    let calls: Vec<serde_json::Value> = std::fs::read_to_string(dir.join("agent-calls.jsonl"))
        .expect("calls")
        .lines()
        .map(|line| serde_json::from_str(line).expect("json"))
        .collect();
    let opened: Vec<&serde_json::Value> = calls.iter().filter(|call| call["method"] == "session/new").collect();
    assert_eq!(opened.len(), 2, "{calls:#?}");
    assert_ne!(opened[0]["pid"], opened[1]["pid"], "the second in a new process");
    // r3 L-d (S14): the first process was ended before the second was
    // asked to open the session, not merely given up on.
    assert_eq!(opened[1]["othersAlive"], serde_json::json!([]), "{calls:#?}");
    assert_eq!(opened[0]["params"]["mcpServers"].as_array().map(Vec::len), Some(1));
    assert_eq!(opened[1]["params"]["mcpServers"].as_array().map(Vec::len), Some(0));
    let (_, file) = acp_store(&paths).locate_agent(&id).await.expect("transcript");
    let items = crate::sessions::parse_transcript(&file).await.expect("items");
    assert!(
        items
            .iter()
            .any(|item| item.mcp_notice.as_ref().is_some_and(|notice| notice.servers == ["example-slow"])),
        "{items:#?}"
    );
}

/// Configure the stand-in ACP agent the integration tests run as `id`,
/// with the variables `env`.
fn configure_fake(paths: &Paths, home: &Path, id: &str, env: &str) {
    let program = write_fake_agent(home);
    let patch = crate::agents::AcpAgentUpdate {
        name: None.into(),
        command: Some(program.to_string_lossy().into_owned()).into(),
        args: Some(vec!["--acp".to_string(), "--stdio".to_string()]).into(),
        env: Some(env.to_string()).into(),
    };
    AcpAgentRegistry::of(paths).update(id, &patch).expect("configured");
}

/// Minimal `Alerts` implementation whose `retired` hook runs a caller-supplied closure.
struct RetiredHookAlerts<F: Fn(Source, &str) + Send + Sync>(F);

impl<F: Fn(Source, &str) + Send + Sync> droppen_provider::Alerts for RetiredHookAlerts<F> {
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
    fn retired(&self, source: Source, id: &str) {
        (self.0)(source, id);
    }
}

/// Whether the stand-in in `workdir` was sent `method`.
fn was_sent(workdir: &Path, method: &str) -> bool {
    std::fs::read_to_string(workdir.join("agent-calls.jsonl")).is_ok_and(|calls| calls.contains(&format!("\"method\": \"{method}\"")))
}

/// Workdirs under `home`, one per name.
fn workdirs(home: &Path, names: &[&str]) -> Vec<PathBuf> {
    names
        .iter()
        .map(|name| {
            let dir = home.join(name);
            std::fs::create_dir_all(&dir).expect("workdir");
            dir
        })
        .collect()
}

/// An agent that never answers a model switch holds up its own session
/// only: a message sent to it waits outside the spawn gate, so another
/// agent's session starts meanwhile. The switch is given up on after its
/// timeout: its message fails, the process goes, and so do the message
/// queued behind it and the one on its way — with the error written down
/// once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_never_answers_a_model_switch_holds_up_no_other_send() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let injections = acp_of(&state);
    let gate = state.providers.gate();
    configure_fake(&state.paths, home.path(), "stuck", "FAKE_AGENT_SLOW=session/set_config_option=600");
    configure_fake(&state.paths, home.path(), "other", "");
    let dirs = workdirs(home.path(), &["stuck", "other"]);
    let (stuck_dir, other_dir) = (&dirs[0], &dirs[1]);
    let plain = SendOptions::default();

    let id = injections
        .acp_start(gate, "stuck", &stuck_dir.to_string_lossy(), "hello", &plain)
        .await
        .expect("started");
    until("the first turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
    // A turn that waits, with the switch and one more message queued behind it.
    injections.acp_send(gate, &id, "wait for me", &plain).await.expect("handed over");
    let running = || {
        injections
            .acp_handle(&id)
            .and_then(|handle| handle.injection())
            .is_some_and(|injection| injection.state == droppen_sessions::InjectionRunState::Running)
    };
    until("the long turn", running).await;
    let switch = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        ..SendOptions::default()
    };
    assert!(injections.acp_send(gate, &id, "switch", &switch).await.expect("handed over").queued);
    assert!(injections.acp_send(gate, &id, "queued behind", &plain).await.expect("handed over").queued);
    assert!(injections.acp_handle(&id).expect("a handle").interrupt());
    until("the switch", || was_sent(stuck_dir, "session/set_config_option")).await;

    // The driver is stuck on the switch, so the next message waits for it…
    let behind = tokio::spawn({
        let (injections, providers, id) = (injections.clone(), state.providers.clone(), id.clone());
        async move { injections.acp_send(providers.gate(), &id, "behind it", &SendOptions::default()).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!behind.is_finished(), "it waits for the driver");
    // …and nobody else does.
    let other = injections.acp_start(gate, "other", &other_dir.to_string_lossy(), "hi", &plain).await;
    assert!(other.is_ok(), "{:?}", other.err());
    assert!(
        !behind.is_finished(),
        "another agent's session started while the switch was still unanswered"
    );

    // Given up on: the message fails, the process goes, and so does what
    // was waiting for it.
    let behind = tokio::time::timeout(Duration::from_secs(20), behind)
        .await
        .expect("answered")
        .expect("joined");
    assert!(behind.is_err(), "the process went before it took the message");
    until("the process to go", || injections.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
    let (_, file) = acp_store(&state.paths).locate_agent(&id).await.expect("its transcript");
    let transcript = std::fs::read_to_string(file).expect("transcript");
    assert_eq!(transcript.matches("did not answer a switch of its model").count(), 1, "{transcript}");
    let said = transcript
        .lines()
        .find(|line| line.contains("did not answer a switch"))
        .expect("the error");
    assert_eq!(
        unstamped(said),
        r#"{"message":"stuck did not answer a switch of its model to openrouter:vendor/big within 5s; it was stopped","type":"error","timestamp":"<timestamp>"}"#
    );
}

/// An agent that hangs while it starts holds up nothing but its own
/// session: the spawn gate, which every Claude and Codex send takes too, is
/// free meanwhile, another agent's session starts and is sent to, and the
/// starting agent is not removed under it. Given up on, the start leaves
/// nothing behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_hangs_while_it_starts_holds_up_no_other_send() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let injections = acp_of(&state);
    let gate = state.providers.gate();
    configure_fake(&state.paths, home.path(), "hangs", "FAKE_AGENT_SLOW=initialize=600");
    configure_fake(&state.paths, home.path(), "other", "");
    let dirs = workdirs(home.path(), &["hangs", "other"]);
    let plain = SendOptions::default();

    let starting = tokio::spawn({
        let (injections, providers, dir) = (injections.clone(), state.providers.clone(), dirs[0].to_string_lossy().into_owned());
        async move {
            injections
                .acp_start(providers.gate(), "hangs", &dir, "hello", &SendOptions::default())
                .await
        }
    });
    until("initialize", || was_sent(&dirs[0], "initialize")).await;

    let quickly = Duration::from_secs(10);
    let permit = tokio::time::timeout(Duration::from_secs(1), gate.permit()).await;
    assert!(permit.is_ok(), "the spawn gate is held while an agent starts");
    drop(permit);
    let other = tokio::time::timeout(quickly, injections.acp_start(gate, "other", &dirs[1].to_string_lossy(), "hi", &plain))
        .await
        .expect("not held up")
        .expect("started");
    until("the other turn", || injections.acp_handle(&other).is_some_and(|handle| !handle.busy())).await;
    tokio::time::timeout(quickly, injections.acp_send(gate, &other, "again", &plain))
        .await
        .expect("not held up")
        .expect("sent");

    let hangs = AcpAgentRegistry::of(&state.paths).get("hangs").expect("configured");
    let refused = injections.remove_acp_agent(gate, &hangs).await.expect_err("it is starting");
    assert!(refused.contains("running a turn or has a message waiting"), "{refused}");
    assert!(!starting.is_finished());

    starting.abort();
    let _ = starting.await;
    assert!(!injections.acp_agent_busy("hangs"), "nothing of the start is left");
    assert_eq!(injections.remove_acp_agent(gate, &hangs).await, Ok(true));
}

/// A stop asked for while a message is on its way to the driver is
/// refused, and the message is taken: an archive racing a send loses.
#[tokio::test]
async fn a_stop_does_not_drop_a_message_on_its_way() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let injections = acp_of(&state);
    let gate = state.providers.gate();
    configure_fake(&state.paths, home.path(), "fake", "");
    let dir = workdirs(home.path(), &["work"]).remove(0);
    let id = injections
        .acp_start(gate, "fake", &dir.to_string_lossy(), "hello", &SendOptions::default())
        .await
        .expect("started");
    until("the first turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;

    // One thread: the driver reads both only once this test waits.
    let handle = injections.acp_handle(&id).expect("a handle");
    let stopping = handle.request_stop().expect("a driver");
    let delivery = handle.deliver(message("after", &SendOptions::default()), Placement::default());
    assert!(!stopping.await.expect("answered"), "a message was on its way");
    assert!(delivery.taken("Fake").await.is_ok(), "and it was taken");
}

/// The prompts the stand-in in `workdir` was sent, in order.
fn prompts(workdir: &Path) -> Vec<String> {
    std::fs::read_to_string(workdir.join("agent-calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|call| call["method"] == "session/prompt")
        .map(|call| call["params"]["prompt"][0]["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// A message sent to the head of the queue goes ahead of the ones waiting
/// and says where it landed. One that also stops the turn cancels the turn
/// it lands behind, in the same step, and runs next; what it jumped then
/// runs in the order it was sent. The cancelled turn's alert says it was
/// stopped, with no error text, and with the messages still waiting.
#[tokio::test]
async fn a_message_sent_to_the_head_runs_next_and_its_stop_ends_the_turn_it_lands_behind() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let injections = acp_of(&state);
    let alerts = Arc::new(droppen_provider::testing::TurnAlerts::default());
    injections.host.attach_alerts(alerts.clone());
    let gate = state.providers.gate();
    configure_fake(&state.paths, home.path(), "fake", "");
    let dir = workdirs(home.path(), &["work"]).remove(0);
    let id = injections
        .acp_start(gate, "fake", &dir.to_string_lossy(), "hello", &SendOptions::default())
        .await
        .expect("started");
    until("the first turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
    let handle = injections.acp_handle(&id).expect("a handle");
    let tail = SendOptions::default();
    let head = SendOptions {
        queue_at: droppen_provider::QueueAt::Head,
        ..SendOptions::default()
    };
    let stop = SendOptions {
        interrupt: true,
        ..head.clone()
    };

    // A turn only a stop ends; nothing is in flight to stop as it starts.
    let long = injections.acp_send(gate, &id, "wait for me", &stop).await.expect("sent");
    assert_eq!((long.queued, long.position, long.interrupted), (false, None, false));
    until("the long turn", || handle.state().phase == droppen_provider::Phase::Working).await;

    let first = injections.acp_send(gate, &id, "first queued", &tail).await.expect("sent");
    let second = injections.acp_send(gate, &id, "second queued", &tail).await.expect("sent");
    assert_eq!(
        (first.queued, first.position, second.position),
        (true, Some(1), Some(2)),
        "the tail by default"
    );
    let jumped = injections.acp_send(gate, &id, "jumped", &head).await.expect("sent");
    assert_eq!((jumped.position, jumped.interrupted), (Some(1), false));
    let texts = || handle.state().queued_messages.into_iter().map(|queued| queued.text).collect::<Vec<_>>();
    assert_eq!(texts(), ["jumped", "first queued", "second queued"]);

    let urgent = injections.acp_send(gate, &id, "urgent", &stop).await.expect("sent");
    assert_eq!((urgent.queued, urgent.position, urgent.interrupted), (true, Some(1), true));
    until("every message to run", || prompts(&dir).len() == 6 && !handle.busy()).await;
    assert_eq!(
        prompts(&dir),
        ["hello", "wait for me", "urgent", "jumped", "first queued", "second queued"]
    );
    assert!(was_sent(&dir, "session/cancel"), "the long turn was cancelled");
    until("every turn's alert", || alerts.ends().len() == 6).await;
    assert_eq!(
        alerts.ends()[1],
        (droppen_sessions::InjectionRunState::Failed, None, true),
        "stopped, and it says so"
    );
    let waiting = alerts.seen()[1].2.as_ref().map(|resident| resident.queued);
    assert_eq!(waiting, Some(4), "with the messages it was stopped for still queued");
    assert!(alerts.ends()[2..]
        .iter()
        .all(|end| end.0 == droppen_sessions::InjectionRunState::Ok && !end.2));
}

/// Every line of the session `id`'s transcript, unstamped: the bytes this
/// and other versions read back.
async fn transcript_lines(paths: &Paths, id: &str) -> Vec<String> {
    let (_, file) = acp_store(paths).locate_agent(id).await.expect("its transcript");
    let text = std::fs::read_to_string(file).expect("transcript");
    assert!(text.ends_with('\n'), "every line is ended: {text}");
    text.lines().map(unstamped).collect()
}

/// A session's agent process is in the snapshot its driver hands a turn's
/// alert ([`RunHost::driver_states_of`]), idle as the turn left it, as
/// well as in the one the session list asks the providers for.
#[tokio::test]
async fn an_acp_session_is_in_its_turn_alert_s_snapshot() {
    let home = tempfile::tempdir().expect("tempdir");
    let registry = droppen_provider::testing::injection_registry(home.path());
    let paths = registry.host.paths.clone();
    let alerts = Arc::new(droppen_provider::testing::TurnAlerts::default());
    registry.host.attach_alerts(alerts.clone());
    let providers = droppen_provider::ProviderRegistry::new(registry, acp_only);
    configure_fake(&paths, home.path(), "fake", "");
    let dir = workdirs(home.path(), &["work"]).remove(0);
    let runs = providers.provider::<Acp>().expect("the ACP provider").runs().clone();
    let id = runs
        .acp_start(providers.gate(), "fake", &dir.to_string_lossy(), "hi", &SendOptions::default())
        .await
        .expect("started");
    until("the turn's alert", || !alerts.seen().is_empty()).await;
    let (source, alerted, resident) = alerts.seen().remove(0);
    assert_eq!((source, alerted.as_str()), (Source::Acp, id.as_str()));
    assert_eq!(
        resident.map(|resident| resident.phase),
        Some(droppen_sessions::ResidentPhase::Idle),
        "its agent process, as the turn left it"
    );
    let listed = providers.driver_states().resident(Source::Acp, &id).expect("in the providers' snapshot");
    assert_eq!(listed.phase, droppen_sessions::ResidentPhase::Idle);
}

/// What the sessions' feeds and the session list were told, in order: a
/// feed's poke by its key, and a list's refresh by the session it names.
#[derive(Default)]
struct Told(Mutex<Vec<String>>);

impl Told {
    /// Everything told since the last call.
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

impl droppen_provider::SessionFeeds for Told {
    fn poke(&self, key: &str) {
        self.0.lock().unwrap().push(format!("feed {key}"));
    }
}

impl droppen_http::refresh::RefreshSink for Told {
    fn request_refresh(&self, expected: Option<(&dyn std::fmt::Display, &str)>) {
        let named = expected.map(|(source, id)| format!(" {source}/{id}")).unwrap_or_default();
        self.0.lock().unwrap().push(format!("list{named}"));
    }

    fn publish(&self, _frame: String) {}
}

/// A session whose agent process is gone reads as working while the agent
/// starts again for its next message: the process, then `session/load`,
/// held here. Its feed and the list are told at once, not at their next
/// poll. Meanwhile the session still says how its last turn ended, as it
/// did before the message was sent. A send given up on leaves it so: the
/// agent goes on starting, with the message on its way ([`cold_reopen`]).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_reads_as_working_while_its_agent_restarts_for_a_message() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let injections = acp_of(&state);
    let gate = state.providers.gate();
    let told = Arc::new(Told::default());
    injections
        .host
        .attach_listeners(told.clone(), droppen_http::refresh::Refresh::new(told.clone()));
    let announced = [
        format!("feed {}", injections.host.key_of(Source::Acp, &id)),
        format!("list {}/{id}", Source::Acp),
    ];
    let shown = |injection: Option<Injection>| injection.map(|injection| (injection.state, injection.started_at, injection.finished_at.0));
    let last = shown(state.providers.injection_for(Source::Acp, &id));
    assert_eq!(
        last.as_ref().map(|last| last.0),
        Some(droppen_sessions::InjectionRunState::Ok),
        "the first turn ended"
    );

    // A changed environment ends the idle process, so the next message
    // starts the agent again: one that holds `session/load`.
    let slow = crate::agents::AcpAgentUpdate {
        name: None.into(),
        command: None.into(),
        args: None.into(),
        env: Some("FAKE_AGENT_SLOW=session/load=600".to_string()).into(),
    };
    injections.reconfigure_acp_agent(gate, "fake", &slow).await.expect("reconfigured");
    until("the process to go", || injections.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
    told.take();
    let sending = tokio::spawn({
        let (injections, providers, id) = (injections.clone(), state.providers.clone(), id.clone());
        async move { injections.acp_send(providers.gate(), &id, "again", &SendOptions::default()).await }
    });
    until("session/load", || was_sent(&dir, "session/load")).await;
    assert_eq!(told.take(), announced, "the starting agent is announced");

    let resident = state.providers.resident_info(Source::Acp, &id).expect("the starting agent is on view");
    assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Starting);
    assert_eq!(
        resident.activity(),
        droppen_sessions::SessionActivity::Working,
        "at work on the message, not idle"
    );
    assert_eq!(
        shown(state.providers.injection_for(Source::Acp, &id)),
        last,
        "the last turn stays on view"
    );
    let listed = state
        .providers
        .driver_states()
        .resident(Source::Acp, &id)
        .expect("in the providers' snapshot");
    assert_eq!(listed.phase, droppen_sessions::ResidentPhase::Starting);
    assert!(!sending.is_finished(), "the message waits for the agent");

    sending.abort();
    let _ = sending.await;
    assert_eq!(told.take(), Vec::<String>::new(), "nothing changed to tell");
    let resident = state.providers.resident_info(Source::Acp, &id).expect("the agent is still starting");
    assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Starting);
    assert_eq!(
        shown(state.providers.injection_for(Source::Acp, &id)),
        last,
        "the last turn stays on view"
    );
}

/// The last turn stays on view until the next one starts, on an agent
/// started again for the message as on one that was running: the driver
/// opens with what its handle showed. Held here at the switch to the model
/// the message asks for, after the driver took it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_agent_keeps_the_last_turn_on_view_until_it_runs_the_next() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let injections = acp_of(&state);
    let gate = state.providers.gate();
    let shown = |injection: Option<Injection>| injection.map(|injection| (injection.state, injection.started_at, injection.finished_at.0));
    let last = shown(state.providers.injection_for(Source::Acp, &id));
    assert!(last.is_some(), "the first turn ended");

    let slow = crate::agents::AcpAgentUpdate {
        name: None.into(),
        command: None.into(),
        args: None.into(),
        env: Some("FAKE_AGENT_SLOW=session/set_config_option=600".to_string()).into(),
    };
    injections.reconfigure_acp_agent(gate, "fake", &slow).await.expect("reconfigured");
    until("the process to go", || injections.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
    let switch = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        ..SendOptions::default()
    };
    injections.acp_send(gate, &id, "again", &switch).await.expect("taken");
    until("the switch", || was_sent(&dir, "session/set_config_option")).await;

    assert_eq!(
        shown(state.providers.injection_for(Source::Acp, &id)),
        last,
        "the last turn stays on view"
    );
}

/// A Stop while a session's agent starts again for a message is taken,
/// not refused: it waits behind the message, and the driver cancels the
/// turn the message starts as soon as it starts it. The message is one
/// the stand-in holds open until it is cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_the_agent_restarts_ends_the_turn_it_starts() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let injections = acp_of(&state);
    let gate = state.providers.gate();
    let first = state.providers.injection_for(Source::Acp, &id).expect("the first turn's").started_at;

    // Held at `session/load` long enough to be stopped meanwhile.
    let slow = crate::agents::AcpAgentUpdate {
        name: None.into(),
        command: None.into(),
        args: None.into(),
        env: Some("FAKE_AGENT_SLOW=session/load=3".to_string()).into(),
    };
    injections.reconfigure_acp_agent(gate, "fake", &slow).await.expect("reconfigured");
    until("the process to go", || injections.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
    let sending = tokio::spawn({
        let (injections, providers, id) = (injections.clone(), state.providers.clone(), id.clone());
        async move { injections.acp_send(providers.gate(), &id, "wait for me", &SendOptions::default()).await }
    });
    until("session/load", || was_sent(&dir, "session/load")).await;
    let resident = state.providers.resident_info(Source::Acp, &id).expect("the starting agent is on view");
    assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Starting);
    assert!(
        state.providers.interrupt(Source::Acp, &id),
        "a Stop during the start is taken, not refused"
    );

    sending.await.expect("joined").expect("the message is taken");
    let ended = || {
        state
            .providers
            .injection_for(Source::Acp, &id)
            .filter(|injection| injection.started_at != first && injection.state != droppen_sessions::InjectionRunState::Running)
    };
    until("the turn to end", || ended().is_some()).await;
    let ended = ended().expect("ended");
    assert!(ended.interrupted, "the turn ends as stopped: {ended:?}");
    assert!(was_sent(&dir, "session/cancel"), "the agent was told to cancel it");
}

/// A Stop names the turn it means, and stops no other. Two messages are
/// sent while the agent starts, then a Stop, then a third. The first turn
/// is over before the driver reads the Stop: the agent no longer has the
/// model it asks for — which it offered when it was last asked — so it
/// ends at once. The Stop then leaves the
/// second turn running. The third message is taken only once the driver
/// has read the Stop. A Stop sent now names the second turn, and stops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_does_not_cancel_the_turn_after_the_one_it_meant() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
    let injections = acp_of(&state);
    let gate = state.providers.gate();
    let slow = crate::agents::AcpAgentUpdate {
        name: None.into(),
        command: None.into(),
        args: None.into(),
        env: Some("FAKE_AGENT_SLOW=session/load=3".to_string()).into(),
    };
    injections.reconfigure_acp_agent(gate, "fake", &slow).await.expect("reconfigured");
    until("the process to go", || injections.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
    let stale = crate::protocol::config_options(&json!({"configOptions": [
        {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "fake:small",
         "options": [{"value": "fake:small", "name": "Small"}, {"value": "no-such-model", "name": "Gone"}]},
    ]}));
    injections.remember_acp_options("fake", &stale, &[], None);
    let send = |text: &'static str, model: Option<&'static str>| {
        let (injections, providers, id) = (injections.clone(), state.providers.clone(), id.clone());
        tokio::spawn(async move {
            let options = SendOptions {
                model: model.map(str::to_owned),
                ..SendOptions::default()
            };
            injections.acp_send(providers.gate(), &id, text, &options).await
        })
    };
    let refused = send("first", Some("no-such-model"));
    until("session/load", || was_sent(&dir, "session/load")).await;
    let held = send("wait for me", None);
    let on_their_way = || {
        injections
            .acp_handle(&id)
            .map_or(0, |handle| handle.counters().0.load(std::sync::atomic::Ordering::Acquire))
    };
    until("the second message on its way", || on_their_way() == 2).await;
    let resident = state.providers.resident_info(Source::Acp, &id).expect("the starting agent is on view");
    assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Starting);
    assert!(state.providers.interrupt(Source::Acp, &id), "a Stop during the start is taken");
    let after = send("after the stop", None);

    refused.await.expect("joined").expect("taken");
    held.await.expect("joined").expect("taken");
    assert!(after.await.expect("joined").expect("taken").queued, "behind the second turn");
    let second = state.providers.injection_for(Source::Acp, &id).expect("the second turn's");
    assert_eq!(second.state, droppen_sessions::InjectionRunState::Running, "the second turn runs");
    // A cancel the driver sent is in the agent's call log within a
    // moment; a second is far longer than that.
    let quiet = std::time::Instant::now() + Duration::from_secs(1);
    while std::time::Instant::now() < quiet {
        assert!(!was_sent(&dir, "session/cancel"), "the Stop meant the first turn, not the second");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let still = state.providers.injection_for(Source::Acp, &id).expect("the second turn's");
    assert_eq!((still.state, still.started_at), (second.state, second.started_at), "it runs on");

    assert!(state.providers.interrupt(Source::Acp, &id), "a Stop now names the second turn");
    until("the second turn's cancel", || was_sent(&dir, "session/cancel")).await;
}

/// A message whose model the agent is switched to first reads as starting
/// while the switch runs: the driver has taken it off the queue, so it is
/// neither queued nor idle, and the session stays busy. A Stop meanwhile is
/// taken, not refused, and stops the turn the message starts. Held here at
/// `session/set_config_option`, for a message the stand-in holds open until
/// it is cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_reads_as_starting_while_its_model_is_switched() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(
        home.path(),
        "FAKE_AGENT_SLOW=session/set_config_option=3",
        "hello",
        &SendOptions::default(),
    )
    .await;
    let injections = acp_of(&state);
    let switch = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        ..SendOptions::default()
    };
    injections
        .acp_send(state.providers.gate(), &id, "wait for me", &switch)
        .await
        .expect("taken");
    until("the switch", || was_sent(&dir, "session/set_config_option")).await;

    let resident = state.providers.resident_info(Source::Acp, &id).expect("its agent process");
    assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Starting);
    assert_eq!(
        resident.activity(),
        droppen_sessions::SessionActivity::Working,
        "at work on the message, not idle"
    );
    assert_eq!(resident.queued, 0, "the message is off the queue");
    assert!(injections.acp_handle(&id).expect("its handle").busy(), "the session is busy");
    assert!(
        state.providers.interrupt(Source::Acp, &id),
        "a Stop during the switch is taken, not refused"
    );

    until("the turn's cancel", || was_sent(&dir, "session/cancel")).await;
    let ended = || {
        state
            .providers
            .injection_for(Source::Acp, &id)
            .filter(|injection| injection.state != droppen_sessions::InjectionRunState::Running && injection.interrupted)
    };
    until("the turn to end as stopped", || ended().is_some()).await;
    let resident = state.providers.resident_info(Source::Acp, &id).expect("its agent process");
    assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Idle, "and then the session is idle");
}

/// A message whose `session/prompt` cannot reach the agent once its model
/// was switched fails, and says so, as one whose switch the agent never
/// answers does: an error in the transcript, its receipt failed, and the
/// session's last turn failed. Here the agent stops reading once it has
/// switched, and the message is longer than a pipe holds, so its prompt is
/// never written, and the error says the agent stopped reading.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_whose_prompt_cannot_be_written_after_its_switch_fails() {
    use droppen_provider::receipts::{now_ms, Claim, Kind};
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, _dir) = one_turn(
        home.path(),
        "FAKE_AGENT_DEAF=session/set_config_option=600",
        "hello",
        &SendOptions::default(),
    )
    .await;
    let injections = acp_of(&state);
    let receipts = injections.host.receipts().clone();
    let Claim::Owned { qid } = receipts
        .claim("client-1", Kind::Message, Source::Acp, Some(&id), now_ms())
        .expect("claimed")
    else {
        panic!("a new claim");
    };
    receipts.complete("client-1", "{}", None, now_ms());
    let options = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        message_id: Some(qid),
        ..SendOptions::default()
    };
    injections
        .acp_send(state.providers.gate(), &id, &"x".repeat(1 << 20), &options)
        .await
        .expect("taken");
    until("the agent process to go", || {
        injections.acp_handle(&id).is_some_and(|handle| !handle.alive())
    })
    .await;

    let receipt = receipts
        .for_session(Source::Acp, &id, now_ms())
        .into_iter()
        .find(|receipt| receipt.client_message_id == "client-1")
        .expect("its receipt");
    assert_eq!(receipt.status, droppen_sessions::delivery::ReceiptStatus::Failed, "the message failed");
    let lines = transcript_lines(&state.paths, &id).await;
    assert_eq!(
        lines.last().map(String::as_str),
        Some(r#"{"message":"the agent did not read its input within 5s","type":"error","timestamp":"<timestamp>"}"#),
        "the transcript says why: the agent is there, and stopped reading"
    );
    let injection = injections
        .acp_handle(&id)
        .and_then(|handle| handle.injection())
        .expect("the session's last turn");
    assert_eq!(
        injection.state,
        droppen_sessions::InjectionRunState::Failed,
        "and so does the session's row"
    );
}

/// Start a session on the stand-in, configured with `env`, with one
/// message, and wait for its turn to end; its id and working directory.
async fn one_turn(home: &Path, env: &str, text: &str, options: &SendOptions) -> (AcpAlone, String, PathBuf) {
    let state = acp_alone(home);
    let injections = acp_of(&state);
    let gate = state.providers.gate();
    configure_fake(&state.paths, home, "fake", env);
    let dir = workdirs(home, &["work"]).remove(0);
    let id = injections
        .acp_start(gate, "fake", &dir.to_string_lossy(), text, options)
        .await
        .expect("started");
    until("the turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
    (state, id, dir)
}

/// A session's first turn: its header, the message, the model and effort
/// it runs on, then the turn as it streamed, each run of deltas followed
/// by the record that closes it.
#[tokio::test]
async fn a_turn_is_written_down_line_for_line() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, dir) = one_turn(home.path(), "", "hi there", &SendOptions::default()).await;
    let lines = transcript_lines(&state.paths, &id).await;
    let cwd = json!(dir.to_string_lossy()).to_string();
    assert_eq!(
        lines[0],
        format!(
            r#"{{"id":"{id}","agent":"fake","agentSessionId":"f00dfeed0123456789abcdef01234567","cwd":{cwd},"type":"session","timestamp":"<timestamp>"}}"#
        )
    );
    assert_eq!(
        lines[1..],
        [
            r#"{"text":"hi there","images":[],"files":[],"type":"user","timestamp":"<timestamp>"}"#,
            r#"{"model":"fake:small","effort":"auto","permission":"default","type":"config","timestamp":"<timestamp>"}"#,
            r#"{"kind":"thinking","text":"Thinking about ","type":"delta","timestamp":"<timestamp>"}"#,
            r#"{"kind":"thinking","text":"hi there","type":"delta","timestamp":"<timestamp>"}"#,
            r#"{"text":"Thinking about hi there","type":"thinking","timestamp":"<timestamp>"}"#,
            r#"{"id":"call-1","title":"echo hi","kind":"execute","input":{"cmd":"echo hi"},"type":"tool_call","timestamp":"<timestamp>"}"#,
            r#"{"id":"call-1","status":"completed","output":"hi","type":"tool_result","timestamp":"<timestamp>"}"#,
            r#"{"kind":"text","text":"Hello ","type":"delta","timestamp":"<timestamp>"}"#,
            r#"{"kind":"text","text":"from the agent","type":"delta","timestamp":"<timestamp>"}"#,
            r#"{"used":4020,"size":128000,"type":"usage","timestamp":"<timestamp>"}"#,
            r#"{"text":"Hello from the agent","type":"assistant","timestamp":"<timestamp>"}"#,
            r#"{"stopReason":"end_turn","type":"turn_end","timestamp":"<timestamp>"}"#,
        ]
    );
}

/// A message's attachments are written down with it, and a model the
/// model list would leave out is written down as `null`, not left out.
#[tokio::test]
async fn attachments_and_a_hidden_model_are_written_down_as_they_are() {
    let home = tempfile::tempdir().expect("tempdir");
    let options = SendOptions {
        images: vec!["/u/a.png".into()],
        files: vec!["/u/notes.txt".into(), "/u/b c.md".into()],
        ..SendOptions::default()
    };
    let (state, id, _) = one_turn(home.path(), "FAKE_AGENT_FIRST_MODEL=sk-ant-model-like-a-key", "see these", &options).await;
    assert_eq!(
        transcript_lines(&state.paths, &id).await[1..3],
        [
            r#"{"text":"see these","images":["/u/a.png"],"files":["/u/notes.txt","/u/b c.md"],"type":"user","timestamp":"<timestamp>"}"#,
            r#"{"model":null,"effort":"auto","permission":"default","type":"config","timestamp":"<timestamp>"}"#,
        ]
    );
}

/// A model the agent does not have is refused before the session exists,
/// with the ones it has — asked of the agent first when nobody had. One it
/// no longer has since it was asked fails the message before its turn: the
/// message is written down, then why, and nothing of a turn.
#[tokio::test]
async fn a_model_the_agent_does_not_have_is_refused_or_written_down_as_an_error() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let gate = state.providers.gate();
    configure_fake(&state.paths, home.path(), "fake", "");
    let dir = workdirs(home.path(), &["work"]).remove(0);
    let picked = SendOptions {
        model: Some("not-a-model".into()),
        ..SendOptions::default()
    };
    let refused = runs
        .acp_start(gate, "fake", &dir.to_string_lossy(), "hi", &picked)
        .await
        .expect_err("refused");
    assert_eq!(
        refused.to_string(),
        r#"fake has no model "not-a-model"; it offers "fake:small", "openrouter:vendor/big""#
    );
    assert!(!was_sent(&dir, "session/new"), "no session was opened for it");
    assert!(runs.acp_servers.lock().unwrap().is_empty(), "and none is left behind");

    // What the agent offered when it was asked, which it no longer does.
    let stale = crate::protocol::config_options(&json!({"configOptions": [
        {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "fake:small",
         "options": [{"value": "fake:small", "name": "Small"}, {"value": "not-a-model", "name": "Gone"}]},
    ]}));
    runs.remember_acp_options("fake", &stale, &[], None);
    let id = runs
        .acp_start(gate, "fake", &dir.to_string_lossy(), "hi", &picked)
        .await
        .expect("started");
    until("the turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
    assert_eq!(
        transcript_lines(&state.paths, &id).await[1..],
        [
            r#"{"text":"hi","images":[],"files":[],"type":"user","timestamp":"<timestamp>"}"#,
            r#"{"message":"fake has no model \"not-a-model\"; it offers \"fake:small\", \"openrouter:vendor/big\"","type":"error","timestamp":"<timestamp>"}"#,
        ]
    );
}

/// An effort the model a message switches to does not take, where the
/// agent says so only once switched, fails the message before its turn
/// with that model's rungs: never another rung than the one asked for.
/// What the session was switched to is written down, as it runs on it.
#[tokio::test]
async fn an_effort_the_switched_model_does_not_take_is_written_down_as_an_error() {
    let home = tempfile::tempdir().expect("tempdir");
    let picked = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        effort: Some("auto".into()),
        ..SendOptions::default()
    };
    let (state, id, _) = one_turn(home.path(), "FAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high", "hi", &picked).await;
    assert_eq!(
        transcript_lines(&state.paths, &id).await[1..],
        [
            r#"{"text":"hi","images":[],"files":[],"type":"user","timestamp":"<timestamp>"}"#,
            r#"{"model":"openrouter:vendor/big","effort":"low","permission":"default","type":"config","timestamp":"<timestamp>"}"#,
            r#"{"message":"fake has no effort \"auto\" for \"openrouter:vendor/big\"; it offers \"low\", \"high\"","type":"error","timestamp":"<timestamp>"}"#,
        ]
    );
}

/// A turn the agent answers with an error ends with what it streamed,
/// closed, then the error in place of a `turn_end`.
#[tokio::test]
async fn a_turn_the_agent_fails_is_written_down_as_an_error() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, _) = one_turn(home.path(), "", "fail", &SendOptions::default()).await;
    assert_eq!(
        transcript_lines(&state.paths, &id).await[1..],
        [
            r#"{"text":"fail","images":[],"files":[],"type":"user","timestamp":"<timestamp>"}"#,
            r#"{"model":"fake:small","effort":"auto","permission":"default","type":"config","timestamp":"<timestamp>"}"#,
            r#"{"kind":"text","text":"Trying","type":"delta","timestamp":"<timestamp>"}"#,
            r#"{"text":"Trying","type":"assistant","timestamp":"<timestamp>"}"#,
            r#"{"message":"the model is unavailable","type":"error","timestamp":"<timestamp>"}"#,
        ]
    );
}

#[tokio::test]
async fn a_check_that_gets_no_answer_leaves_nothing_running_and_no_scratch_directory() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let record = tempfile::tempdir().expect("tempdir");
    let agent = deaf_agent(record.path());
    let check = acp_of(&state).check_acp_agent_within(&agent, Duration::from_secs(2)).await;
    assert_eq!(check.state, AcpCheckState::Failed);
    assert!(
        check.error.0.as_deref().is_some_and(|error| error.contains("did not answer initialize")),
        "{check:?}"
    );
    let (scratch, helper) = recorded(record.path());
    assert!(
        scratch
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("droppen-acp-check-")),
        "{}",
        scratch.display()
    );
    assert!(!scratch.exists(), "{} is left behind", scratch.display());
    gone(helper).await;
}

#[tokio::test]
async fn a_check_whose_request_is_cancelled_leaves_nothing_running_and_no_scratch_directory() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let record = tempfile::tempdir().expect("tempdir");
    let agent = deaf_agent(record.path());
    // The stand-in never answers, so the check cannot come back on its
    // own; wait until it has started and recorded itself, and drop it
    // there — the cancellation under test, made while it waits for
    // `initialize`. A wall-clock deadline cancels a request the machine
    // has not begun, and what the test then reads is a record that does
    // not exist yet. The wait is bounded, and ends as soon as the
    // stand-in is up.
    let runs = acp_of(&state);
    let check = runs.check_acp_agent(&agent);
    tokio::select! {
        answered = check => panic!("the check ended without being cancelled: {answered:?}"),
        _ = until("the stand-in to record where it runs and its helper", || {
            // Written, not merely created: the drop below would end a
            // shell between the two if only the file's existence counted.
            std::fs::read_to_string(record.path().join("cwd"))
                .is_ok_and(|cwd| cwd.contains("droppen-acp-check-"))
                && std::fs::read_to_string(record.path().join("helper"))
                    .is_ok_and(|helper| helper.trim().parse::<u32>().is_ok())
        }) => {}
    }
    let (scratch, helper) = recorded(record.path());
    assert!(!scratch.exists(), "{} is left behind", scratch.display());
    gone(helper).await;
}
/// A step of a spawn, as [`droppen_provider::testing::Step`] records it.
fn step(what: &'static str, gate: bool, claim: Option<bool>) -> droppen_provider::testing::Step {
    droppen_provider::testing::Step { what, gate, claim }
}

/// An ACP start holds the spawn gate only to put the session's placeholder
/// in the map, and starts its agent outside it; a send that reopens a
/// session does the same. An archive asks for the stop under the gate and
/// waits for it outside. No ACP session is claimed.
#[tokio::test]
async fn acp_starts_and_archives_hold_the_gate_only_around_the_map() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let injections = acp_of(&state);
    let gate = state.providers.gate();
    configure_fake(&state.paths, home.path(), "fake", "");
    let dir = workdirs(home.path(), &["work"]).remove(0);
    let plain = SendOptions::default();

    let id = injections
        .acp_start(gate, "fake", &dir.to_string_lossy(), "hello", &plain)
        .await
        .expect("started");
    assert_eq!(
        injections.host.steps(),
        [step("agent placeholder", true, Some(false)), step("agent started", false, Some(false))]
    );
    until("the first turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;

    if let Some(stopping) = injections.acp_handle(&id).expect("a handle").request_stop() {
        let _ = stopping.await;
    }
    until("the process to go", || injections.acp_handle(&id).is_none_or(|handle| !handle.alive())).await;
    injections.acp_send(gate, &id, "again", &plain).await.expect("reopened");
    assert_eq!(
        injections.host.steps()[2..],
        [step("agent placeholder", true, Some(false)), step("agent started", false, Some(false))]
    );
    until("the second turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;

    tokio::time::timeout(Duration::from_secs(10), injections.archive_acp(gate, &id))
        .await
        .expect("the archive waits for its agent's stop outside the gate")
        .expect("archived");
    assert_eq!(injections.host.steps()[4..], [step("agent stopping", false, Some(false))]);
}

/// The provider registry lends its own spawn gate, the one its routes take
/// too: a start and a send through it hold that gate around the map, and
/// an archive through it waits for as long as that gate is held.
#[tokio::test]
async fn the_provider_registry_lends_its_own_gate() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let (providers, injections) = (state.providers.clone(), acp_of(&state));
    configure_fake(&state.paths, home.path(), "fake", "");
    let dir = workdirs(home.path(), &["work"]).remove(0).to_string_lossy().into_owned();
    let options = SendOptions {
        acp_agent: Some("fake".into()),
        ..SendOptions::default()
    };

    let id = providers.start_new_session(Source::Acp, &dir, "hello", &options).await.expect("started");
    assert_eq!(injections.host.steps()[0], step("agent placeholder", true, Some(false)));
    until("the first turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
    if let Some(stopping) = injections.acp_handle(&id).expect("a handle").request_stop() {
        let _ = stopping.await;
    }
    until("the process to go", || injections.acp_handle(&id).is_none_or(|handle| !handle.alive())).await;
    providers
        .send_to_session(Source::Acp, &id, None, "again", &SendOptions::default())
        .await
        .expect("reopened");
    assert_eq!(injections.host.steps()[2], step("agent placeholder", true, Some(false)));
    until("the second turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;

    let held = providers.gate().permit().await;
    let archive = tokio::spawn({
        let (providers, id) = (providers.clone(), id.clone());
        async move { providers.archive(Source::Acp, &id).await }
    });
    // Among the registry's gate's waiters: an archive lent another gate
    // never would be.
    until("the archive to wait for the registry's gate", || providers.gate().waiting() == 1).await;
    drop(held);
    tokio::time::timeout(Duration::from_secs(10), archive)
        .await
        .expect("the archive ends once the registry's gate is free: it waits for its agent's stop outside it")
        .expect("joined")
        .expect("archived");
}
/// Asking an agent what it offers, or checking that it answers, starts it
/// in a scratch directory and outside the spawn gate: neither runs a
/// session, and a slow agent must not hold up every send.
#[tokio::test]
async fn a_probe_and_a_check_start_their_agent_outside_the_gate() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let injections = acp_of(&state);
    configure_fake(&state.paths, home.path(), "fake", "");
    let agent = AcpAgentRegistry::of(&state.paths).get("fake").expect("configured");

    injections.acp_options(&agent).await.expect("its options");
    let check = injections.check_acp_agent(&agent).await;
    assert_eq!(check.state, AcpCheckState::Ready, "{check:?}");
    assert_eq!(
        injections.host.steps(),
        [step("agent probed", false, None), step("agent checked", false, None)]
    );
}

fn known_offer<'a>(agent: &'a AcpAgent, offered: &'a [ConfigOption], available_models: &'a [String]) -> Offer<'a> {
    Offer {
        agent,
        offered,
        available_models,
        modes: None,
        known: true,
    }
}

#[test]
fn apply_cold_picks_fills_valid_open_settings_skips_stale_and_omits_chat_permission() {
    let agent = AcpAgent {
        id: "fake".into(),
        name: "Fake".into(),
        command: "fake".into(),
        args: Vec::new(),
        env: Vec::new(),
        last_check: None,
    };
    let offered: Vec<ConfigOption> = serde_json::from_value(serde_json::json!([
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "default-m",
            "options": [
                { "value": "default-m", "name": "Default" },
                { "value": "fast-m", "name": "Fast" }
            ]
        },
        {
            "id": "thought",
            "name": "Effort",
            "category": "thought_level",
            "type": "select",
            "currentValue": "medium",
            "options": [
                { "value": "medium", "name": "Medium" },
                { "value": "high", "name": "High" }
            ]
        },
        {
            "id": "mode",
            "name": "Mode",
            "category": "mode",
            "type": "select",
            "currentValue": "ask",
            "options": [
                { "value": "ask", "name": "Ask" },
                { "value": "auto", "name": "Auto" }
            ]
        }
    ]))
    .expect("offered");

    // 1. Valid persisted picks fill open fields without overriding explicit ones.
    let offer = known_offer(&agent, &offered, &[]);
    let picks = droppen_provider::Picks {
        model: Some("fast-m".into()),
        effort: Some("high".into()),
        permission: Some("auto".into()),
    };
    let mut msg = message("hello", &SendOptions::default());
    offer.apply_cold_picks(&picks, false, &mut msg);
    assert_eq!(msg.model.as_deref(), Some("fast-m"));
    assert_eq!(msg.effort.as_deref(), Some("high"));
    assert_eq!(msg.permission.as_deref(), Some("auto"));

    // 2. Chats never adopt a persisted permission mode.
    let mut chat_msg = message("hello", &SendOptions::default());
    offer.apply_cold_picks(&picks, true, &mut chat_msg);
    assert_eq!(chat_msg.model.as_deref(), Some("fast-m"));
    assert_eq!(chat_msg.effort.as_deref(), Some("high"));
    assert_eq!(chat_msg.permission, None);

    // 3. Stale values the agent no longer offers are skipped.
    let stale = droppen_provider::Picks {
        model: Some("removed-model".into()),
        effort: Some("removed-effort".into()),
        permission: Some("removed-mode".into()),
    };
    let mut stale_msg = message("hello", &SendOptions::default());
    offer.apply_cold_picks(&stale, false, &mut stale_msg);
    assert_eq!(stale_msg.model, None);
    assert_eq!(stale_msg.effort, None);
    assert_eq!(stale_msg.permission, None);

    // 3b. Per-model effort ladders: effort unique to target model is restored,
    //     while effort absent from target model's ladder is skipped (never clamped).
    let available = ["default-m-medium", "default-m-high", "fast-m-high", "fast-m-max"].map(str::to_string);
    let offer_with_ladders = known_offer(&agent, &offered, &available);
    let wide_picks = droppen_provider::Picks {
        model: Some("fast-m".into()),
        effort: Some("max".into()),
        permission: None,
    };
    let mut wide_msg = message("hello", &SendOptions::default());
    offer_with_ladders.apply_cold_picks(&wide_picks, false, &mut wide_msg);
    assert_eq!(wide_msg.model.as_deref(), Some("fast-m"));
    assert_eq!(wide_msg.effort.as_deref(), Some("max"));

    let bad_effort_picks = droppen_provider::Picks {
        model: Some("fast-m".into()),
        effort: Some("medium".into()),
        permission: None,
    };
    let mut bad_effort_msg = message("hello", &SendOptions::default());
    offer_with_ladders.apply_cold_picks(&bad_effort_picks, false, &mut bad_effort_msg);
    assert_eq!(bad_effort_msg.model.as_deref(), Some("fast-m"));
    assert_eq!(
        bad_effort_msg.effort, None,
        "stored effort unsupported by target model must be skipped, never clamped"
    );

    // 3c. An agent known to offer nothing skips all stored picks so
    //     `check_picks` does not reject a flag-less cold follow-up.
    let mut empty_agent_msg = message("hello", &SendOptions::default());
    known_offer(&agent, &[], &[]).apply_cold_picks(&picks, false, &mut empty_agent_msg);
    assert_eq!(empty_agent_msg.model, None);
    assert_eq!(empty_agent_msg.effort, None);
    assert_eq!(empty_agent_msg.permission, None);

    // 4. Explicitly stored advertised dangerous modes (`yolo`) ARE restored
    //    on cold reopen, while unsupported modes (including `turbo`) are
    //    skipped with a user-visible notice.
    let mut offered_with_yolo: Vec<ConfigOption> = offered.iter().filter(|opt| !opt.is(category::MODE)).cloned().collect();
    offered_with_yolo.push(
        serde_json::from_value(serde_json::json!({
            "id": "mode-yolo",
            "name": "Mode",
            "category": "mode",
            "type": "select",
            "currentValue": "ask",
            "options": [
                { "value": "ask", "name": "Ask" },
                { "value": "yolo", "name": "YOLO" }
            ]
        }))
        .expect("yolo mode"),
    );
    let yolo_offer = known_offer(&agent, &offered_with_yolo, &[]);
    for (stored, expected) in [("turbo", None), ("TURBO", None), ("yolo", Some("yolo")), ("YOLO", None)] {
        let dangerous_picks = droppen_provider::Picks {
            model: Some("fast-m".into()),
            effort: Some("high".into()),
            permission: Some(stored.into()),
        };
        let mut msg = message("hello", &SendOptions::default());
        let notices = yolo_offer.apply_cold_picks(&dangerous_picks, false, &mut msg).notices;
        assert_eq!(msg.model.as_deref(), Some("fast-m"), "safe model still restored for {stored}");
        assert_eq!(msg.effort.as_deref(), Some("high"), "safe effort still restored for {stored}");
        assert_eq!(msg.permission.as_deref(), expected, "cold reopen permission for {stored}");
        if expected.is_none() {
            assert_eq!(notices.len(), 1, "skipped permission {stored} must emit user-visible notice");
        } else {
            assert!(notices.is_empty(), "restored permission {stored} emits no skip notice");
        }
    }
}

/// M3 (#772 + #770): on a cold ACP reopen, effort validation must run
/// against the restored target model's own ladder (never the default
/// model's ladder) — rejecting unsupported explicit efforts synchronously
/// without clamping, and skipping stale stored efforts so a flag-less
/// follow-up does not fail mid-turn.
#[tokio::test]
async fn cold_acp_reopen_validates_efforts_against_target_model_ladder_without_clamping() {
    let home = tempfile::tempdir().expect("tempdir");
    // Default `fake:small` accepts low/auto/high; `openrouter:vendor/big` accepts ONLY low/high.
    let env = "FAKE_AGENT_VARIANTS=1\nFAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high";
    let start_opts = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        effort: Some("high".into()),
        ..SendOptions::default()
    };
    let (state, id, _) = one_turn(home.path(), env, "start on big", &start_opts).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    // Shut down the resident and clear cached options so `learn_offer` must
    // probe from stored cold picks on the next send.
    if let Some(stopping) = runs.acp_handle(&id).expect("handle").request_stop() {
        let _ = stopping.await;
    }
    until("resident gone", || runs.acp_handle(&id).is_none_or(|h| !h.alive())).await;
    runs.forget_acp_options("fake");

    // 1. Caller sends explicit `effort = "auto"` (valid on default `fake:small`,
    //    INVALID on restored `openrouter:vendor/big`) with `model = None`:
    //    must be rejected synchronously naming `openrouter:vendor/big`'s ladder,
    //    without spawning a process or clamping.
    let bad_explicit = SendOptions {
        effort: Some("auto".into()),
        picks: droppen_provider::Picks {
            model: Some("openrouter:vendor/big".into()),
            effort: Some("high".into()),
            permission: None,
        },
        ..SendOptions::default()
    };
    let err = runs
        .acp_send(gate, &id, "try unsupported effort on cold big", &bad_explicit)
        .await
        .expect_err("effort unsupported by restored target model must be refused");
    let msg = err.to_string();
    assert!(
        msg.contains("openrouter:vendor/big") && msg.contains("\"low\"") && msg.contains("\"high\""),
        "refusal must name target model and its own ladder, got: {msg}"
    );
    assert!(
        runs.acp_handle(&id).is_none_or(|h| !h.alive()),
        "refused cold send must not spawn a process"
    );

    // 2. Flag-less follow-up whose stored `picks.effort` ("auto") is no longer
    //    supported by `openrouter:vendor/big`: `apply_cold_picks` drops the
    //    stale effort against `big`'s ladder (never clamping it) and reopens
    //    cleanly on `openrouter:vendor/big`.
    let stale_stored = SendOptions {
        picks: droppen_provider::Picks {
            model: Some("openrouter:vendor/big".into()),
            effort: Some("auto".into()),
            permission: None,
        },
        ..SendOptions::default()
    };
    runs.acp_send(gate, &id, "flagless with stale effort", &stale_stored)
        .await
        .expect("flag-less cold reopen must succeed after skipping stale effort");
    until("reopened turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
    let live = runs.acp_handle(&id).expect("live handle");
    let opts = live.options();
    assert_eq!(
        option_for(&opts, category::MODEL).and_then(|o| o.current_value.as_deref()),
        Some("openrouter:vendor/big"),
        "stored model must still be restored"
    );
    if let Some(stopping) = live.request_stop() {
        let _ = stopping.await;
    }
}

/// M3 (#772 + #770): explicit `model` + `effort` restored from persisted
/// picks on cold reopen (where `effort` is valid on the restored wider model
/// even though the agent's default model does not offer it) must pass #772's
/// validation cleanly — both on flag-less follow-ups and effort-only sends.
#[tokio::test]
async fn cold_acp_reopen_accepts_explicit_effort_unique_to_restored_wide_model() {
    let home = tempfile::tempdir().expect("tempdir");
    // Default `fake:small` has only low/high; `openrouter:vendor/big` adds `max`.
    let env = "FAKE_AGENT_VARIANTS=1\nFAKE_AGENT_EFFORTS=fake:small=low/high,openrouter:vendor/big=low/high/max";
    let start_opts = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        effort: Some("max".into()),
        ..SendOptions::default()
    };
    let (state, id, _) = one_turn(home.path(), env, "start on big max", &start_opts).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    // Stop resident & clear offer cache so `learn_offer` probes on cold reopen.
    if let Some(stopping) = runs.acp_handle(&id).expect("handle").request_stop() {
        let _ = stopping.await;
    }
    until("resident gone", || runs.acp_handle(&id).is_none_or(|h| !h.alive())).await;
    runs.forget_acp_options("fake");

    // 1. Flag-less cold reopen with persisted `big` + `max`: must NOT be
    //    falsely rejected against default `fake:small` (`low`/`high`).
    let flagless = SendOptions {
        picks: droppen_provider::Picks {
            model: Some("openrouter:vendor/big".into()),
            effort: Some("max".into()),
            permission: None,
        },
        ..SendOptions::default()
    };
    runs.acp_send(gate, &id, "cold flagless restore big max", &flagless)
        .await
        .expect("explicit restored model+effort must pass #772 validation");
    until("flagless turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
    let live = runs.acp_handle(&id).expect("reopened handle");
    let opts = live.options();
    assert_eq!(
        option_for(&opts, category::MODEL).and_then(|o| o.current_value.as_deref()),
        Some("openrouter:vendor/big")
    );
    assert_eq!(
        option_for(&opts, category::THOUGHT_LEVEL).and_then(|o| o.current_value.as_deref()),
        Some("max")
    );
    if let Some(stopping) = live.request_stop() {
        let _ = stopping.await;
    }
    until("resident gone again", || runs.acp_handle(&id).is_none_or(|h| !h.alive())).await;

    // 2. Effort-only cold reopen (`model = None, effort = Some("max")`) with
    //    persisted `picks.model = Some("openrouter:vendor/big")`: must be
    //    checked against restored `openrouter:vendor/big` and accepted.
    let effort_only = SendOptions {
        effort: Some("max".into()),
        picks: droppen_provider::Picks {
            model: Some("openrouter:vendor/big".into()),
            effort: None,
            permission: None,
        },
        ..SendOptions::default()
    };
    runs.acp_send(gate, &id, "cold effort-only max on restored big", &effort_only)
        .await
        .expect("effort-only cold send valid for restored model must not be falsely rejected");
    until("effort-only turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
    let live2 = runs.acp_handle(&id).expect("reopened handle 2");
    let opts2 = live2.options();
    assert_eq!(
        option_for(&opts2, category::MODEL).and_then(|o| o.current_value.as_deref()),
        Some("openrouter:vendor/big")
    );
    assert_eq!(
        option_for(&opts2, category::THOUGHT_LEVEL).and_then(|o| o.current_value.as_deref()),
        Some("max")
    );
    if let Some(stopping) = live2.request_stop() {
        let _ = stopping.await;
    }
}

/// When a cold ACP send carries NO explicit picks and `learn_offer` probes
/// only because persisted cold picks exist, a probe failure must log a
/// warning, skip the unchecked stored picks, and still start the session
/// normally — while a send with explicit picks still fails loudly on probe
/// failure.
#[tokio::test]
async fn cold_acp_reopen_with_stored_only_picks_proceeds_when_probe_fails() {
    let home = tempfile::tempdir().expect("tempdir");
    let dir = home.path().join("workspace");
    std::fs::create_dir_all(&dir).expect("workspace");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    let bin_dir = home.path().join("bin");
    let fail_once = home.path().join("fail-next-probe");
    let fake_agent = write_fake_agent(&bin_dir);
    let wrapper_bin = bin_dir.join("flaky-acp");
    let wrapper = format!(
        "#!/bin/sh\nif [ -f \"{}\" ]; then rm -f \"{}\"; echo 'probe failed intentionally' >&2; exit 1; fi\nexec \"{}\" \"$@\"\n",
        fail_once.display(),
        fail_once.display(),
        fake_agent.display(),
    );
    std::fs::write(&wrapper_bin, wrapper).expect("write wrapper");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper_bin, std::fs::Permissions::from_mode(0o755)).expect("chmod wrapper");
    }
    let patch = crate::agents::AcpAgentUpdate {
        name: Some("Flaky".into()).into(),
        command: Some(wrapper_bin.to_string_lossy().into_owned()).into(),
        args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
        env: Some("FAKE_AGENT_VARIANTS=1\nFAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high".into()).into(),
    };
    AcpAgentRegistry::of(&state.paths).update("flaky", &patch).expect("configure flaky");

    // 1. Start session normally on `openrouter:vendor/big`, then stop resident and clear cache.
    let start_opts = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        ..SendOptions::default()
    };
    let id = runs
        .acp_start(gate, "flaky", &dir.to_string_lossy(), "hello", &start_opts)
        .await
        .expect("initial start");
    until("first turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
    if let Some(stopping) = runs.acp_handle(&id).expect("handle").request_stop() {
        let _ = stopping.await;
    }
    until("resident gone", || runs.acp_handle(&id).is_none_or(|h| !h.alive())).await;
    runs.forget_acp_options("flaky");

    // 2. Arm a 1-shot probe failure and send a flag-less message carrying ONLY stored picks:
    //    probe fails, stored picks are skipped, and the message still delivers cleanly!
    std::fs::write(&fail_once, "1").expect("arm fail_once");
    let stored_only = SendOptions {
        picks: droppen_provider::Picks {
            model: Some("openrouter:vendor/big".into()),
            effort: Some("high".into()),
            permission: None,
        },
        ..SendOptions::default()
    };
    runs.acp_send(gate, &id, "stored-only follow-up", &stored_only)
        .await
        .expect("stored-only cold send must still succeed when probe fails");
    until("reopened turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
    let live = runs.acp_handle(&id).expect("live handle");
    assert_eq!(
        option_for(&live.options(), category::MODEL).and_then(|o| o.current_value.as_deref()),
        Some("fake:small"),
        "skipped stored picks must leave session on agent default rather than applying unchecked picks"
    );
    if let Some(stopping) = live.request_stop() {
        let _ = stopping.await;
    }
    until("resident gone again", || runs.acp_handle(&id).is_none_or(|h| !h.alive())).await;
    runs.forget_acp_options("flaky");

    // 3. Arm a 1-shot probe failure and send an EXPLICIT pick: must still fail loudly.
    std::fs::write(&fail_once, "1").expect("arm fail_once");
    let explicit = SendOptions {
        model: Some("openrouter:vendor/big".into()),
        ..SendOptions::default()
    };
    let err = runs
        .acp_send(gate, &id, "explicit pick with failing probe", &explicit)
        .await
        .expect_err("explicit pick must still fail when probe fails");
    assert!(
        err.to_string().contains("probe failed intentionally") || err.to_string().contains("Flaky"),
        "unexpected probe failure error: {err}"
    );
}

/// Unified ACP idle exit, pinned-session exemption, seamless Turbo cold
/// resume (no duplicate banner + UI parity while offline), offline manual
/// Turbo-off, archive clearing Turbo, and #770 N7 user-visible notice when
/// a stale stored pick is skipped.
#[tokio::test]
async fn acp_idle_exit_pinned_exemption_offline_permission_and_n7_notice() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let gate = state.providers.gate();
    let dir = workdirs(home.path(), &["work"]).remove(0);
    configure_fake(&state.paths, home.path(), "fake", "");

    // 1. Short grace (200ms) + keepPinnedAlive = on.
    runs.set_idle_override(Some(Some(Duration::from_millis(200))));
    droppen_instance::db::at(state.paths.config_db())
        .write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO kv (scope, key, value) VALUES (?1, ?2, ?3)",
                (droppen_instance::db::scope::PREFS, "keepPinnedAlive", "on"),
            )?;
            Ok(())
        })
        .expect("set keepPinnedAlive");
    droppen_provider::idle_exit::notify_changed();

    let start_opts = SendOptions {
        permission: Some("auto".into()),
        ..SendOptions::default()
    };
    let id = runs
        .acp_start(gate, "fake", &dir.to_string_lossy(), "start in auto", &start_opts)
        .await
        .expect("start with auto");
    droppen_sessions::pins::set(&state.paths, Source::Acp, &id, true).expect("pin");
    until("first turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;

    // Pinned session must remain alive past 3x grace.
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert!(
        runs.acp_handle(&id).is_some_and(|h| h.alive()),
        "pinned ACP session must stay warm while keepPinnedAlive=on"
    );

    // Unpinning allows idle retirement to proceed cleanly.
    droppen_sessions::pins::set(&state.paths, Source::Acp, &id, false).expect("unpin");
    until("idle ACP retired", || runs.acp_handle(&id).is_none()).await;

    // 2. While idle-exited, transcript preserves `cli_choice.permission`.
    let (_, transcript_file) = acp_store(&state.paths).locate_agent(&id).await.expect("transcript");
    let offline_choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice");
    assert_eq!(offline_choice.permission.0.as_deref(), Some("auto"));

    // 3. Cold reopen with a stale stored model emits an N7 notice.
    let cold_opts = SendOptions {
        picks: droppen_provider::Picks {
            model: Some("removed-stale-model".into()),
            effort: None,
            permission: Some("auto".into()),
        },
        ..SendOptions::default()
    };
    runs.acp_send(gate, &id, "cold resume with stale model", &cold_opts)
        .await
        .expect("cold reopen");
    until("second turn retired again", || runs.acp_handle(&id).is_none()).await;

    let items = crate::sessions::parse_transcript(&transcript_file).await.expect("parse transcript");
    assert!(
        items
            .iter()
            .any(|item| item.role == droppen_sessions::util::Role::System && item.text.contains("removed-stale-model")),
        "N7: skipped stale stored model must surface as a visible System notice in transcript: {items:?}"
    );

    // 4. Offline manual switch updates transcript immediately.
    state.providers.permission_picked(Source::Acp, &id, "default");
    until("offline permission change recorded", || runs.offline_permissions.is_idle()).await;
    let after_off = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice after off");
    assert_eq!(after_off.permission.0.as_deref(), Some("default"));

    // 5. What the session was told of its extra MCP servers goes with it
    //    on archive (r1 L6).
    assert!(runs.mcp_notices(&id, &["example-memory".to_string()]).is_some());
    runs.archive_acp(gate, &id).await.expect("archive");
    assert!(!runs.mcp_noticed.contains_session(&id), "forgotten on archive");
}

/// Guardrail ④: stored `yolo`, custom agent-defined dangerous modes, and
/// `turbo` are skipped with a user-visible notice when the agent no longer
/// offers them on cold resume.
#[test]
fn apply_cold_picks_skips_removed_dangerous_modes_and_turbo_with_notices() {
    let plain_agent = AcpAgent {
        id: "custom".into(),
        name: "CustomAgent".into(),
        command: "/usr/bin/custom-acp".into(),
        args: vec![],
        env: vec![],
        last_check: None,
    };
    let offered_safe_only: Vec<ConfigOption> = vec![serde_json::from_value(serde_json::json!({
        "id": "mode",
        "name": "Mode",
        "category": "mode",
        "type": "select",
        "currentValue": "default",
        "options": [
            { "value": "default", "name": "Default" },
            { "value": "plan", "name": "Plan" }
        ]
    }))
    .expect("mode option")];

    // 1. Removed `yolo` mode -> skipped with visible notice.
    let offer = known_offer(&plain_agent, &offered_safe_only, &[]);
    let mut msg = message("hi", &SendOptions::default());
    let picks = droppen_provider::Picks {
        model: None,
        effort: None,
        permission: Some("yolo".into()),
    };
    let out = offer.apply_cold_picks(&picks, false, &mut msg);
    assert_eq!(msg.permission, None, "removed yolo must be skipped");
    assert!(out.skipped_permission);
    assert_eq!(out.notices.len(), 1);
    assert!(out.notices[0].contains("yolo"), "notice must name skipped mode: {:?}", out.notices);

    // 2. Removed custom dangerous mode (`allow-all`) -> skipped with visible notice.
    let mut msg = message("hi", &SendOptions::default());
    let picks = droppen_provider::Picks {
        model: None,
        effort: None,
        permission: Some("allow-all".into()),
    };
    let out = offer.apply_cold_picks(&picks, false, &mut msg);
    assert_eq!(msg.permission, None, "removed custom dangerous mode must be skipped");
    assert!(out.skipped_permission);
    assert_eq!(out.notices.len(), 1);
    assert!(
        out.notices[0].contains("allow-all"),
        "notice must name skipped custom mode: {:?}",
        out.notices
    );

    // 3. Stored `turbo` on an agent without Turbo support -> skipped with visible notice.
    let mut msg = message("hi", &SendOptions::default());
    let picks = droppen_provider::Picks {
        model: None,
        effort: None,
        permission: Some("turbo".into()),
    };
    let out = offer.apply_cold_picks(&picks, false, &mut msg);
    assert_eq!(msg.permission, None, "unsupported turbo must be skipped");
    assert!(out.skipped_permission);
    assert_eq!(out.notices.len(), 1);
    assert!(out.notices[0].contains("turbo"), "notice must name skipped mode: {:?}", out.notices);
}

/// Guardrails ② + ③ for non-Turbo dangerous modes (`yolo`): offline manual
/// turn-off updates the transcript immediately without emitting a spurious
/// Turbo-off banner, and archiving clears `yolo` from both transcript and
/// stored picks.
#[tokio::test]
async fn offline_permission_change_and_archive_clear_non_turbo_yolo_mode() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state);
    let gate = state.providers.gate();
    let workdir = workdirs(home.path(), &["work"]).remove(0);

    struct SpyPicks(std::sync::Mutex<Vec<(Source, String)>>);
    impl droppen_provider::PermissionPicks for SpyPicks {
        fn fell_back(&self, _source: Source, _id: &str, _permission: &str) {}
        fn clear_permission(&self, source: Source, id: &str) {
            self.0.lock().unwrap().push((source, id.to_string()));
        }
    }
    let spy = Arc::new(SpyPicks(std::sync::Mutex::new(Vec::new())));
    runs.host.attach_picks(spy.clone());
    runs.set_idle_override(Some(Some(Duration::from_millis(200))));
    configure_fake(&state.paths, home.path(), "fake", "FAKE_AGENT_EXTRA_MODES=yolo");

    let start_opts = SendOptions {
        permission: Some("yolo".into()),
        ..SendOptions::default()
    };
    let id = runs
        .acp_start(gate, "fake", workdir.to_str().unwrap(), "hi in yolo", &start_opts)
        .await
        .expect("start yolo");
    until("yolo turn retired idle", || runs.acp_handle(&id).is_none()).await;

    let (_, transcript_file) = acp_store(&state.paths).locate_agent(&id).await.expect("transcript");
    let offline = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice");
    assert_eq!(offline.permission.0.as_deref(), Some("yolo"), "offline UI shows yolo");

    // Manual switch out of `yolo` while offline updates transcript immediately with no Turbo banner.
    state.providers.permission_picked(Source::Acp, &id, "default");
    until("offline permission change recorded", || runs.offline_permissions.is_idle()).await;
    let after_off = crate::sessions::read_cli_choice(&transcript_file).await.expect("after off");
    assert_eq!(after_off.permission.0.as_deref(), Some("default"));
    let items = crate::sessions::parse_transcript(&transcript_file).await.expect("items");
    assert!(
        items.iter().all(|i| i.turbo.is_none()),
        "leaving non-Turbo yolo must not emit a Turbo banner: {items:?}"
    );

    // Switch back into `yolo`, idle-exit, then archive -> clears both transcript and stored pick.
    runs.acp_send(gate, &id, "back in yolo", &start_opts).await.expect("back in yolo");
    until("yolo second turn retired idle", || runs.acp_handle(&id).is_none()).await;
    runs.archive_acp(gate, &id).await.expect("archive");
    assert_eq!(spy.0.lock().unwrap().as_slice(), &[(Source::Acp, id.clone())]);
    let (_, archived_file) = acp_store(&state.paths).locate_agent_archived(&id).await.expect("archived");
    let archived_choice = crate::sessions::read_cli_choice(&archived_file).await.expect("archived choice");
    assert_eq!(archived_choice.permission.0, None, "archiving must clear yolo in transcript");
}

/// M1 (ACP): two concurrent sends racing with an idle-exiting ACP driver
/// (slow `session/close` widens the exit window) MUST BOTH succeed and
/// deliver their prompts cleanly without returning "exited before it took the message".
#[tokio::test]
async fn acp_concurrent_sends_during_idle_exit_window_both_succeed() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state).clone();
    let gate = state.providers.gate();
    let workdir = workdirs(home.path(), &["work"]).remove(0);
    configure_fake(&state.paths, home.path(), "fake", "");

    // Trigger retirement directly at the exit-window boundary and fire two
    // concurrent `acp_send` calls simultaneously so they race against the
    // closing handle and each other's cold-resume replacement handle.
    runs.set_idle_override(Some(Some(Duration::from_millis(80))));
    let id = runs
        .acp_start(gate, "fake", workdir.to_str().unwrap(), "initial", &SendOptions::default())
        .await
        .expect("start acp");
    until("initial turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;

    let calls_file = workdir.join("agent-calls.jsonl");
    let old_handle = runs.acp_handle(&id).expect("live handle");
    // Disable idle exit for the cold-resumed replacement, then retire the old
    // handle right as both concurrent sends enter `acp_send`.
    runs.set_idle_override(Some(None));
    old_handle.retire();

    let s1 = {
        let (runs, providers, id) = (runs.clone(), state.providers.clone(), id.clone());
        tokio::spawn(async move { runs.acp_send(providers.gate(), &id, "concurrent-acp-1", &SendOptions::default()).await })
    };
    let s2 = {
        let (runs, providers, id) = (runs.clone(), state.providers.clone(), id.clone());
        tokio::spawn(async move { runs.acp_send(providers.gate(), &id, "concurrent-acp-2", &SendOptions::default()).await })
    };
    s1.await.expect("join s1").expect("M1: concurrent ACP send 1 must succeed");
    s2.await.expect("join s2").expect("M1: concurrent ACP send 2 must succeed");

    until("both concurrent prompts delivered", || {
        let log = std::fs::read_to_string(&calls_file).unwrap_or_default();
        log.contains("concurrent-acp-1") && log.contains("concurrent-acp-2")
    })
    .await;
    if let Some(handle) = runs.acp_handle(&id) {
        handle.retire();
    }
}

/// M7 + L4 (ACP idle-exit guards):
/// 1. Running client terminal blocks idle exit;
/// 2. Live non-MCP child blocks idle exit until it exits;
/// 3. Pending post-turn permission prompt (`perm_rx` / `pending_permissions`) blocks idle exit;
/// 4. Queued message blocks idle exit and drains before retirement.
#[tokio::test]
async fn acp_idle_exit_guards_terminal_child_pending_permission_and_queue() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state).clone();
    let gate = state.providers.gate();
    let [w_term, w_child, w_perm, w_queue]: [PathBuf; 4] = workdirs(home.path(), &["term", "child", "perm", "queue"]).try_into().unwrap();
    configure_fake(&state.paths, home.path(), "fake", "");
    runs.set_idle_override(Some(Some(Duration::from_millis(180))));

    // 1. Running client terminal blocks idle exit.
    let term_id = runs
        .acp_start(gate, "fake", w_term.to_str().unwrap(), "leave terminal running", &SendOptions::default())
        .await
        .expect("start term");
    until("term turn idle", || runs.acp_handle(&term_id).is_some_and(|h| !h.busy())).await;
    tokio::time::sleep(Duration::from_millis(550)).await;
    assert!(
        runs.acp_handle(&term_id).is_some_and(|h| h.alive()),
        "M7: running ACP client terminal must block idle exit"
    );
    if let Some(h) = runs.acp_handle(&term_id) {
        h.retire();
    }

    // 2. Non-MCP child blocks idle exit until killed, then retires cleanly.
    let child_id = runs
        .acp_start(gate, "fake", w_child.to_str().unwrap(), "spawn background child", &SendOptions::default())
        .await
        .expect("start child");
    until("child pid written", || w_child.join("acp-child-pid.txt").exists()).await;
    let child_pid: u32 = std::fs::read_to_string(w_child.join("acp-child-pid.txt"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(550)).await;
    assert!(
        runs.acp_handle(&child_id).is_some_and(|h| h.alive()),
        "M7: live non-MCP child must block ACP idle exit"
    );
    unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGKILL) };
    until("child session retires once child exits", || runs.acp_handle(&child_id).is_none()).await;

    // 3. L4: Pending post-turn permission prompt blocks idle exit while idle.
    let perm_id = runs
        .acp_start(gate, "fake", w_perm.to_str().unwrap(), "post-turn permission", &SendOptions::default())
        .await
        .expect("start perm");
    until("post-turn permission pending", || {
        !runs.host.permissions().pending_for(&perm_id).is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(550)).await;
    assert!(
        runs.acp_handle(&perm_id).is_some_and(|h| h.alive()),
        "L4: pending ACP permission prompt must block idle exit"
    );
    if let Some(h) = runs.acp_handle(&perm_id) {
        h.retire();
    }

    // 4. N7: Queued message blocks idle exit and drains on the SAME warm
    // process PID ("terse" holds turn 1 open for 500ms > 180ms grace).
    let queue_id = runs
        .acp_start(gate, "fake", w_queue.to_str().unwrap(), "terse", &SendOptions::default())
        .await
        .expect("start queue");
    runs.acp_send(gate, &queue_id, "queued-acp-follow-up", &SendOptions::default())
        .await
        .expect("queue follow-up");
    until("queued ACP follow-up ran and retired", || runs.acp_handle(&queue_id).is_none()).await;
    let qlog = std::fs::read_to_string(w_queue.join("agent-calls.jsonl")).unwrap_or_default();
    let prompt_pids: Vec<(String, u64)> = qlog
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry["method"] == "session/prompt")
        .filter_map(|entry| {
            let text = entry["params"]["prompt"][0]["text"].as_str()?.to_string();
            let pid = entry["pid"].as_u64()?;
            Some((text, pid))
        })
        .collect();
    assert_eq!(prompt_pids.len(), 2, "expected 2 prompts in {qlog}");
    assert_eq!(prompt_pids[0].0, "terse");
    assert_eq!(prompt_pids[1].0, "queued-acp-follow-up");
    assert_eq!(
        prompt_pids[0].1, prompt_pids[1].1,
        "N7: queued follow-up MUST run on the same warm process PID (not cold restart): {prompt_pids:?}"
    );
}

/// N1 + N3 (ACP):
/// - N1: `Alerts::retired` is called WITHOUT holding `acp_servers` lock while
///   `handle.visible()` remains `true` (re-entrant `runs.acp_handle(id)`
///   inside `retired()` would deadlock if `acp_servers` were held);
/// - N3: The startup child-block ceiling retires an agent blocked ONLY by a
///   pre-first-turn startup child (and records a visible notice in both the
///   transcript and `RunHost::session_notices`), while a child spawned
///   DURING a turn is NEVER ended by the ceiling.
#[tokio::test]
async fn acp_n1_lock_free_retired_alert_and_n3_startup_only_child_ceiling() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state).clone();
    let gate = state.providers.gate();
    let retired_calls = Arc::new(AtomicUsize::new(0));
    let runs_cb = runs.clone();
    let retired_cb = retired_calls.clone();
    runs.host.attach_alerts(Arc::new(RetiredHookAlerts(move |source, id| {
        assert_eq!(source, Source::Acp);
        // Re-acquiring `acp_servers` here would instantly deadlock if
        // `leave_if_idle` held the lock across `alerts.retired` (N1).
        let handle = runs_cb
            .acp_handle(id)
            .expect("N1 + L5: retiring handle must remain visible during Alerts::retired");
        assert!(handle.visible(), "N1 + L5: handle.visible() must stay true during Alerts::retired");
        retired_cb.fetch_add(1, Ordering::SeqCst);
    })));

    let [w_turn_child, w_startup_child]: [PathBuf; 2] = workdirs(home.path(), &["n3-turn-child", "n3-startup-child"]).try_into().unwrap();
    runs.set_idle_override(Some(Some(Duration::from_millis(120))));
    runs.set_child_block_cap_override(Some(Some(Duration::from_millis(350))));

    // 1. Turn-spawned background child MUST NEVER be retired by the 350ms ceiling.
    configure_fake(&state.paths, home.path(), "fake", "");
    let turn_id = runs
        .acp_start(
            gate,
            "fake",
            w_turn_child.to_str().unwrap(),
            "spawn background child",
            &SendOptions::default(),
        )
        .await
        .expect("start turn-child");
    until("turn child pid written", || w_turn_child.join("acp-child-pid.txt").exists()).await;
    let turn_child_pid: u32 = std::fs::read_to_string(w_turn_child.join("acp-child-pid.txt"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Wait well past both the 120ms idle grace AND the 350ms ceiling.
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(
        runs.acp_handle(&turn_id).is_some_and(|h| h.alive()),
        "N3: turn-spawned background child must NEVER be killed by the startup child-block ceiling"
    );
    assert!(
        runs.host.session_notices(Source::Acp, &turn_id).is_empty(),
        "N3: turn-spawned child must not emit a ceiling notice"
    );
    unsafe { libc::kill(turn_child_pid as libc::pid_t, libc::SIGKILL) };
    until("turn-child session retires once child exits", || runs.acp_handle(&turn_id).is_none()).await;
    assert_eq!(retired_calls.load(Ordering::SeqCst), 1, "N1: Alerts::retired must fire once");

    // 2. Startup-era child (already alive before turn 1) DOES trigger the
    //    350ms ceiling, retires cleanly, and records a visible notice.
    configure_fake(&state.paths, home.path(), "fake", "FAKE_AGENT_SPAWN_STARTUP_CHILD=1");
    let startup_id = runs
        .acp_start(gate, "fake", w_startup_child.to_str().unwrap(), "hello", &SendOptions::default())
        .await
        .expect("start startup-child");
    until("startup child pid written", || w_startup_child.join("acp-startup-child-pid.txt").exists()).await;
    until("startup-child session retires after ceiling", || runs.acp_handle(&startup_id).is_none()).await;
    assert_eq!(retired_calls.load(Ordering::SeqCst), 2, "N1: Alerts::retired must fire for ceiling exit");
    let notices = runs.host.session_notices(Source::Acp, &startup_id);
    assert!(
        notices.iter().any(|n| n.contains("Stopped idle agent after waiting")),
        "N3: startup child ceiling must record a visible host notice: {notices:?}"
    );
    let (_, tfile) = acp_store(&state.paths).locate_agent(&startup_id).await.expect("transcript");
    let items = crate::sessions::parse_transcript(&tfile).await.expect("items");
    assert!(
        items
            .iter()
            .any(|i| i.role == droppen_sessions::util::Role::System && i.text.contains("Stopped idle agent after waiting")),
        "N3: startup child ceiling must also append a visible transcript notice: {items:?}"
    );
}

/// L1 + M5 (ACP):
/// - L1: cold reopen when transcript had Turbo ON, but the agent no longer
/// M5: archiving an ACP session with a SAFE permission (`accept-edits`)
/// preserves it in the transcript (only dangerous modes are cleared).
#[tokio::test]
async fn acp_m5_archive_preserves_safe_permission() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state).clone();
    let gate = state.providers.gate();
    let w_safe = workdirs(home.path(), &["m5-safe"]).remove(0);
    configure_fake(&state.paths, home.path(), "fake", "");
    runs.set_idle_override(Some(Some(Duration::from_millis(180))));

    let safe_id = runs
        .acp_start(
            gate,
            "fake",
            w_safe.to_str().unwrap(),
            "start safe",
            &SendOptions {
                permission: Some("accept-edits".into()),
                ..SendOptions::default()
            },
        )
        .await
        .expect("start safe");
    until("safe retired", || runs.acp_handle(&safe_id).is_none()).await;
    runs.archive_acp(gate, &safe_id).await.expect("archive safe");
    let (_, archived_safe) = acp_store(&state.paths).locate_agent_archived(&safe_id).await.expect("archived safe");
    let safe_choice = crate::sessions::read_cli_choice(&archived_safe).await.expect("safe choice");
    assert_eq!(
        safe_choice.permission.0.as_deref(),
        Some("accept-edits"),
        "M5: archiving must preserve safe permission in ACP transcript"
    );
}

/// R3-B (ACP): when `leave_if_idle` has closed `rx` and set `leaving = true`
/// in Step 1 and is executing `Alerts::retired` in Step 2 (so the old handle
/// is still present in `acp_servers` with `cur.shares(&handle.shared())`),
/// both the retry guard for an already-selected handle AND a concurrent
/// `acp_send` must treat the handle as leaving and retry cleanly into a cold
/// reopen instead of failing with "exited before it took the message".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_r3b_send_retries_during_leave_if_idle_window() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let home = tempfile::tempdir().expect("tempdir");
    let state = acp_alone(home.path());
    let runs = acp_of(&state).clone();
    let gate = state.providers.gate();
    let [work]: [PathBuf; 1] = workdirs(home.path(), &["r3b-window"]).try_into().unwrap();
    configure_fake(&state.paths, home.path(), "fake", "");

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(AtomicBool::new(false));
    let entered_cb = entered.clone();
    let release_cb = release.clone();
    runs.host.attach_alerts(Arc::new(RetiredHookAlerts(move |_source, _id| {
        entered_cb.notify_waiters();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !release_cb.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    })));
    runs.set_idle_override(Some(Some(Duration::from_millis(120))));

    let id = runs
        .acp_start(gate, "fake", work.to_str().unwrap(), "initial", &SendOptions::default())
        .await
        .expect("start");
    let old_handle = runs.acp_handle(&id).expect("initial handle");

    // Park the driver right inside `leave_if_idle` Step 2 (`leaving == true`,
    // `rx` closed, old handle still in `acp_servers`).
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("entered leave_if_idle Step 2");
    let cur = runs.acp_handle(&id).expect("handle still present in Step 2");
    assert!(cur.shares(&old_handle.shared()), "same handle still in map during Step 2");
    assert!(cur.leaving() && !cur.alive(), "handle must report leaving()=true, alive()=false");
    // Verify the exact retry predicate allows retry during Step 2.
    assert!(
        !runs
            .acp_handle(&id)
            .is_some_and(|h| h.shares(&old_handle.shared()) && !h.leaving() && !h.retiring()),
        "R3-B: retry predicate must allow retry when handle is in leave_if_idle Step 2"
    );

    let send_task = {
        let runs = runs.clone();
        let providers = state.providers.clone();
        let id = id.clone();
        tokio::spawn(async move { runs.acp_send(providers.gate(), &id, "r3b-after-leaving", &SendOptions::default()).await })
    };
    tokio::time::sleep(Duration::from_millis(30)).await;
    runs.set_idle_override(Some(None));
    release.store(true, Ordering::Release);

    send_task
        .await
        .expect("join send")
        .expect("R3-B: concurrent send during leave_if_idle window must succeed");
    until("second turn delivered", || runs.acp_handle(&id).is_some_and(|h| h.alive() && !h.busy())).await;
    let (_, tfile) = acp_store(&state.paths).locate_agent(&id).await.expect("transcript");
    let items = crate::sessions::parse_transcript(&tfile).await.expect("items");
    assert!(
        items.iter().any(|i| i.text.contains("r3b-after-leaving")),
        "R3-B: message sent during leaving window must be delivered: {items:?}"
    );
    runs.set_idle_override(Some(Some(Duration::from_millis(80))));
    until("final retired", || runs.acp_handle(&id).is_none()).await;
}

#[test]
fn acp_registry_reserves_builtin_provider_ids() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let registry = crate::agents::AcpAgentRegistry::of(&paths);
    let patch = crate::agents::AcpAgentUpdate {
        name: Some("Custom".to_string()).into(),
        command: Some("/bin/true".to_string()).into(),
        args: Default::default(),
        env: Default::default(),
    };
    for reserved in ["claude", "codex", "agy"] {
        let err = registry.update(reserved, &patch).expect_err("new reserved id must be refused");
        assert!(err.contains("reserved"), "{reserved}: {err}");
    }
    let ok = registry.update("custom-acp", &patch).expect("ordinary slug accepted");
    assert_eq!(ok.id, "custom-acp");

    // Pre-existing legacy custom ACP agent using a reserved id stays editable and removable,
    // and once removed cannot be recreated under that reserved id.
    let legacy_json = r#"{"name":"Legacy Custom","command":"/bin/true","args":[],"env":[]}"#;
    registry.seed_legacy_for_test("claude", legacy_json);
    let edited = registry
        .update(
            "claude",
            &crate::agents::AcpAgentUpdate {
                name: Some("Legacy Renamed".to_string()).into(),
                ..Default::default()
            },
        )
        .expect("existing legacy reserved id remains editable");
    assert_eq!(edited.name, "Legacy Renamed");
    assert!(
        crate::agents::is_shadowed_by_custom_acp(&paths, Source::Claude, "claude"),
        "existing legacy custom ACP agent shadows native built-in provider"
    );
    assert!(
        !crate::agents::is_shadowed_by_custom_acp(&paths, Source::Acp, "claude"),
        "legacy custom ACP agent does not shadow itself"
    );
    assert!(registry.remove("claude"), "legacy agent removed");
    assert!(
        !crate::agents::is_shadowed_by_custom_acp(&paths, Source::Claude, "claude"),
        "removing legacy custom ACP agent lifts shadow on native provider"
    );
    let recreated = registry
        .update("claude", &patch)
        .expect_err("recreating reserved id after removal must be refused");
    assert!(recreated.contains("reserved"), "{recreated}");
}
