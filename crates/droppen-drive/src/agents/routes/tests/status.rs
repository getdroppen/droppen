//! Status receipts on the agent bus's harness: the real `start_session`, watch
//! store and delivery path, with the mock provider recording what every
//! session was sent. Turn ends are fed in as the drivers' alert would hand
//! them over; exits and waits are found by [`status::tick`], given its clock.

use super::*;

use crate::agents::bus::MAX_HOPS;
use crate::agents::status::{self, set_agent_status_receipts, subscribe_agent_status, StatusEvent, StatusReceiptsBody, SubscribeStatusBody};
use droppen_base::time::now_ms;
use droppen_provider::Alerts;
use droppen_sessions::account::{RotationOutcome, RotationTrigger};
use droppen_sessions::{DriverStates, InjectionRunState};

const MINUTE: i64 = 60_000;

/// Everything `receiver` was sent, oldest first.
fn sent_to(cfg: &Arc<Mutex<HarnessConfig>>, receiver: &str) -> Vec<String> {
    cfg.lock()
        .unwrap()
        .delivered_texts
        .iter()
        .filter(|(id, _)| id == receiver)
        .map(|(_, text)| text.clone())
        .collect()
}

/// Have `id` say `text`, which also moves its transcript on as a turn does.
fn say(cfg: &Arc<Mutex<HarnessConfig>>, id: &str, text: &str) {
    let file = cfg.lock().unwrap().sessions[&(Source::Claude, id.to_string())].file.clone();
    let line = serde_json::json!({ "assistant": text }).to_string();
    let mut existing = std::fs::read_to_string(&file).expect("transcript");
    existing.push_str(&line);
    existing.push('\n');
    std::fs::write(&file, existing).expect("append to transcript");
}

/// Start a session from `caller` through `start_session`, with `extra` merged
/// into the body, and answer its id.
async fn start_worker(state: &DriveState, dir: &Path, caller: &str, extra: Value) -> String {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let mut body = serde_json::json!({
        "cwd": repo.to_string_lossy(),
        "initialPrompt": "Do the work",
    });
    if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        body.extend(extra.clone());
    }
    let body: StartAgentSessionBody = serde_json::from_value(body).expect("start body");
    start_agent_session(State(state.clone()), caller_of(caller), ApiJson(body))
        .await
        .expect("start_session")
        .0
        .id
}

/// A harness whose spawns write a transcript and register as `@worker-a`,
/// with an owned `boss` to start them from.
fn harness_with_boss() -> (tempfile::TempDir, DriveState, Arc<Mutex<HarnessConfig>>) {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    {
        let mut guard = cfg.lock().unwrap();
        guard.spawn_creates_transcript = true;
        guard.spawn_agent_name = Some("worker-a".to_string());
    }
    (dir, state, cfg)
}

async fn ended(state: &DriveState, id: &str, outcome: InjectionRunState, error: Option<&str>) {
    let resident = state.drive.providers.resident_info(Source::Claude, id);
    status::turn_ended(&state.drive, Source::Claude, id, outcome, error.map(str::to_owned), resident).await;
}

async fn subscribe(state: &DriveState, caller: &str, target: &str, events: &[&str]) -> Result<status::SubscribeStatusResponse, ApiError> {
    subscribe_agent_status(
        State(state.clone()),
        caller_of(caller),
        ApiJson(SubscribeStatusBody {
            target: target.to_string(),
            events: events.iter().map(|e| e.to_string()).collect(),
        }),
    )
    .await
    .map(|json| json.0)
}

#[tokio::test]
async fn a_turn_end_reaches_the_report_to_once_per_turn_with_who_what_and_how_long() {
    let (dir, state, cfg) = harness_with_boss();
    let worker = start_worker(&state, dir.path(), "boss", Value::Null).await;
    assert!(sent_to(&cfg, "boss").is_empty(), "starting says nothing");
    say(&cfg, &worker, "All green; PR #12 is open.");

    ended(&state, &worker, InjectionRunState::Ok, None).await;
    let sent = sent_to(&cfg, "boss");
    assert_eq!(sent.len(), 1, "{sent:#?}");
    let receipt = &sent[0];
    assert!(
        receipt.starts_with(&format!(
            "<cross-session-message from=\"droppen\" from-name=\"Droppen\" kind=\"status\" event=\"turn_end\" subject=\"claude/{worker}\" subject-name=\"@worker-a\" status=\"idle\" since=\""
        )),
        "{receipt}"
    );
    assert!(receipt.contains(" hop=\"1\">\n\n"), "{receipt}");
    assert!(
        receipt.contains(&format!("[status] claude/{worker} (@worker-a) finished its turn and is idle.\n")),
        "{receipt}"
    );
    assert!(receipt.contains("\nlast message: All green; PR #12 is open.\n"), "{receipt}");
    assert!(receipt.contains("\nwaiting for: under a minute (since "), "{receipt}");
    assert!(receipt.ends_with("\n</cross-session-message>"), "{receipt}");

    // The same ending reported again is the same state.
    ended(&state, &worker, InjectionRunState::Ok, None).await;
    assert_eq!(sent_to(&cfg, "boss").len(), 1, "never repeated");

    // The next turn is a new one.
    say(&cfg, &worker, "Review comments addressed.");
    ended(&state, &worker, InjectionRunState::Ok, None).await;
    let sent = sent_to(&cfg, "boss");
    assert_eq!(sent.len(), 2);
    assert!(sent[1].contains("\nlast message: Review comments addressed.\n"), "{}", sent[1]);

    // Droppen, not a session, is on record as the sender.
    let audit = store::list_audit(&state.paths, Some("claude/boss"), 10);
    assert_eq!(
        audit.iter().filter(|e| e.caller_ref == "droppen" && e.action == "status_receipt").count(),
        2
    );
}

#[tokio::test]
async fn each_error_is_reported_once_with_its_kind_and_a_turn_with_work_queued_behind_it_is_not_idle() {
    let (dir, state, cfg) = harness_with_boss();
    let worker = start_worker(&state, dir.path(), "boss", Value::Null).await;

    // Something is queued: the next turn starts now, and its end is the one to tell.
    cfg.lock().unwrap().queues.insert(
        (Source::Claude, worker.clone()),
        vec![droppen_sessions::QueuedMessage {
            id: "q-next".to_string(),
            text: "next".to_string(),
            steered: false,
        }],
    );
    say(&cfg, &worker, "halfway");
    ended(&state, &worker, InjectionRunState::Ok, None).await;
    ended(&state, &worker, InjectionRunState::Failed, Some("interrupted from Droppen")).await;
    assert!(sent_to(&cfg, "boss").is_empty(), "a turn handed straight to the next is no stop");
    cfg.lock().unwrap().queues.clear();

    let limit = "You've hit your session limit · resets 2:30am (Asia/Tokyo)";
    ended(&state, &worker, InjectionRunState::Failed, Some(limit)).await;
    ended(&state, &worker, InjectionRunState::Failed, Some(limit)).await;
    let sent = sent_to(&cfg, "boss");
    assert_eq!(sent.len(), 1, "the same failure is one state: {sent:#?}");
    assert!(sent[0].contains(" event=\"error\" "), "{}", sent[0]);
    assert!(sent[0].contains(" status=\"error\" error=\"usage_limit\" "), "{}", sent[0]);
    assert!(
        sent[0].contains("stopped on an error (usage or quota limit).\nerror: You've hit your session limit · resets 2:30am (Asia/Tokyo)\n"),
        "{}",
        sent[0]
    );
    assert!(sent[0].contains("\nlast message: halfway\n"), "{}", sent[0]);

    for (turn, (text, kind)) in [
        ("Invalid API key · Please run /login", "auth"),
        ("API Error: 429 Too Many Requests", "rate_limit"),
        ("API Error: 500 Internal server error", "api_error"),
        ("claude exited with code 3\nthe session was recovered; this turn was not", "process_exit"),
        ("interrupted from Droppen", "interrupted"),
    ]
    .into_iter()
    .enumerate()
    {
        say(&cfg, &worker, &format!("turn {turn}"));
        ended(&state, &worker, InjectionRunState::Failed, Some(text)).await;
        let sent = sent_to(&cfg, "boss");
        assert_eq!(sent.len(), turn + 2, "one per failure: {sent:#?}");
        assert!(
            sent.last().unwrap().contains(&format!(" error=\"{kind}\" ")),
            "{text}: {}",
            sent.last().unwrap()
        );
    }
}

#[tokio::test]
async fn an_exit_is_reported_once_per_process_and_not_after_a_turn_that_said_the_process_died() {
    let (dir, state, cfg) = harness_with_boss();
    let worker = start_worker(&state, dir.path(), "boss", Value::Null).await;
    let key = (Source::Claude, worker.clone());

    status::tick(&state.drive, now_ms()).await;
    assert!(sent_to(&cfg, "boss").is_empty(), "a live process is no news");

    cfg.lock().unwrap().residents.remove(&key);
    status::tick(&state.drive, now_ms()).await;
    status::tick(&state.drive, now_ms()).await;
    let sent = sent_to(&cfg, "boss");
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert!(sent[0].contains(" event=\"exit\" "), "{}", sent[0]);
    assert!(sent[0].contains(" status=\"exited\" "), "{}", sent[0]);
    assert!(
        sent[0].contains("has no running process any more; the next message starts it again."),
        "{}",
        sent[0]
    );

    // A process that comes back and goes again is a second exit.
    cfg.lock().unwrap().residents.insert(key.clone());
    status::tick(&state.drive, now_ms()).await;
    cfg.lock().unwrap().residents.remove(&key);
    status::tick(&state.drive, now_ms()).await;
    assert_eq!(sent_to(&cfg, "boss").len(), 2);

    // A turn that failed because the process died already said so.
    cfg.lock().unwrap().residents.insert(key.clone());
    status::tick(&state.drive, now_ms()).await;
    say(&cfg, &worker, "about to crash");
    ended(&state, &worker, InjectionRunState::Failed, Some("claude exited with code 9")).await;
    cfg.lock().unwrap().residents.remove(&key);
    status::tick(&state.drive, now_ms()).await;
    let sent = sent_to(&cfg, "boss");
    assert_eq!(sent.len(), 3, "the error, and no echo of it: {sent:#?}");
    assert!(sent[2].contains(" error=\"process_exit\" "), "{}", sent[2]);
}

#[tokio::test]
async fn a_long_wait_is_reported_once_per_prompt_after_the_threshold() {
    let (dir, state, cfg) = harness_with_boss();
    let worker = start_worker(&state, dir.path(), "boss", Value::Null).await;
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(5 * 60)));
    let host = &state.drive.injections.host;
    let t0 = now_ms();
    assert!(host.permissions().open(&make_perm_spec("perm-1", &worker, "Bash: cargo publish"), t0));

    status::tick(&state.drive, t0 + 4 * MINUTE).await;
    assert!(sent_to(&cfg, "boss").is_empty(), "under the threshold");

    status::tick(&state.drive, t0 + 5 * MINUTE).await;
    status::tick(&state.drive, t0 + 9 * MINUTE).await;
    let sent = sent_to(&cfg, "boss");
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert!(sent[0].contains(" event=\"waiting\" "), "{}", sent[0]);
    assert!(sent[0].contains(" status=\"waiting_permission\" "), "{}", sent[0]);
    assert!(sent[0].contains(&format!(" since=\"{}\" ", iso_ms(t0))), "{}", sent[0]);
    assert!(
        sent[0].contains("has been waiting on a permission prompt for 5m.\nasking: Bash: cargo publish\nnote: request id: perm-1\n"),
        "{}",
        sent[0]
    );
    assert!(sent[0].contains(&format!("\nwaiting for: 5m (since {})", iso_ms(t0))), "{}", sent[0]);

    // A question asked meanwhile is the next state once the prompt is settled.
    assert!(host.questions().open("q-1", &worker, None, &make_question("Ship it?"), t0 + 6 * MINUTE));
    status::tick(&state.drive, t0 + 10 * MINUTE).await;
    assert_eq!(sent_to(&cfg, "boss").len(), 1, "still the prompt already reported");
    assert!(host.permissions().close("perm-1", PermissionState::Cancelled, t0 + 10 * MINUTE));
    status::tick(&state.drive, t0 + 10 * MINUTE).await;
    assert_eq!(sent_to(&cfg, "boss").len(), 1, "the question has waited four minutes");
    status::tick(&state.drive, t0 + 11 * MINUTE).await;
    let sent = sent_to(&cfg, "boss");
    assert_eq!(sent.len(), 2, "{sent:#?}");
    assert!(sent[1].contains(" status=\"waiting_question\" "), "{}", sent[1]);
    assert!(
        sent[1].contains("has been waiting on a question for 5m.\nasking: Ship it?\n"),
        "{}",
        sent[1]
    );

    // `status_waiting_minutes = 0`.
    state.drive.agent_status.set_waiting_after(None);
    assert!(host.permissions().open(&make_perm_spec("perm-2", &worker, "Bash: rm -rf build"), t0));
    status::tick(&state.drive, t0 + 60 * MINUTE).await;
    assert_eq!(sent_to(&cfg, "boss").len(), 2, "waits are not reported when the threshold is off");
}

#[tokio::test]
async fn each_off_switch_silences_only_what_it_names() {
    let (dir, state, cfg) = harness_with_boss();

    // Off for one session, at its start.
    let quiet = start_worker(&state, dir.path(), "boss", serde_json::json!({ "statusReceipts": false })).await;
    say(&cfg, &quiet, "done quietly");
    ended(&state, &quiet, InjectionRunState::Ok, None).await;
    ended(&state, &quiet, InjectionRunState::Failed, Some("API Error: 500")).await;
    assert!(sent_to(&cfg, "boss").is_empty(), "statusReceipts: false");

    // "Don't notify me": every session reporting to boss.
    let loud = start_worker(&state, dir.path(), "boss", Value::Null).await;
    let off = set_agent_status_receipts(State(state.clone()), caller_of("boss"), ApiJson(StatusReceiptsBody { enabled: false }))
        .await
        .expect("receipts off")
        .0;
    assert!(!off.enabled);
    say(&cfg, &loud, "done");
    ended(&state, &loud, InjectionRunState::Ok, None).await;
    assert!(sent_to(&cfg, "boss").is_empty(), "the reportTo muted its receipts");

    // What boss subscribes to itself still reaches it.
    let picked = subscribe(&state, "boss", &format!("claude/{loud}"), &["error"]).await.expect("subscribe");
    assert_eq!(picked.events, vec![StatusEvent::Error]);
    assert!(picked.report_to);
    say(&cfg, &loud, "again");
    ended(&state, &loud, InjectionRunState::Ok, None).await;
    ended(&state, &loud, InjectionRunState::Failed, Some("API Error: 500")).await;
    let sent = sent_to(&cfg, "boss");
    assert_eq!(sent.len(), 1, "only the subscribed error: {sent:#?}");
    assert!(sent[0].contains(" event=\"error\" "));

    // Back on; muting one session leaves the next one's receipts alone.
    set_agent_status_receipts(State(state.clone()), caller_of("boss"), ApiJson(StatusReceiptsBody { enabled: true }))
        .await
        .expect("receipts on");
    let muted = subscribe(&state, "boss", &format!("claude/{loud}"), &[]).await.expect("mute one");
    assert!(muted.events.is_empty());
    say(&cfg, &loud, "once more");
    ended(&state, &loud, InjectionRunState::Failed, Some("API Error: 502")).await;
    assert_eq!(sent_to(&cfg, "boss").len(), 1, "that session is muted for boss");

    let third = start_worker(&state, dir.path(), "boss", Value::Null).await;
    say(&cfg, &third, "third done");
    ended(&state, &third, InjectionRunState::Ok, None).await;
    let sent = sent_to(&cfg, "boss");
    assert_eq!(sent.len(), 2, "{sent:#?}");
    assert!(sent[1].contains(&format!(" subject=\"claude/{third}\" ")));
}

#[tokio::test]
async fn subscribe_status_reaches_only_what_read_session_reaches_and_sends_only_the_chosen_events() {
    let (dir, state, cfg) = build_harness();
    let chat_cwd = chats_cwd(&state.paths).to_string_lossy().into_owned();
    add_session(dir.path(), &cfg, "inbox", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "watched", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "archived-s", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "chat-s", SessionScope::Owned, &chat_cwd);
    add_session(dir.path(), &cfg, "external-s", SessionScope::External, "/repo");
    {
        let mut guard = cfg.lock().unwrap();
        guard.archived.insert((Source::Claude, "archived-s".to_string()));
        guard.residents.insert((Source::Claude, "watched".to_string()));
    }

    // A caller read_session refuses is refused here too.
    for rejected in ["archived-s", "deleted-s", "chat-s", "external-s"] {
        let read = read_agent_transcript(
            State(state.clone()),
            caller_of(rejected),
            ApiPath((Source::Claude, "watched".to_string())),
            ApiQuery(ReadAgentTranscriptQuery::default()),
        )
        .await
        .expect_err("read_session refuses");
        let err = subscribe(&state, rejected, "claude/watched", &["error"]).await.expect_err(rejected);
        assert_eq!(err.status(), read.status(), "{rejected}");
        assert_eq!(err.status(), StatusCode::FORBIDDEN, "{rejected}");
    }
    // And a target it cannot read.
    for (target, expected) in [
        ("claude/chat-s", StatusCode::NOT_FOUND),
        ("claude/archived-s", StatusCode::NOT_FOUND),
        ("claude/nope", StatusCode::NOT_FOUND),
        ("claude/inbox", StatusCode::BAD_REQUEST),
    ] {
        let err = subscribe(&state, "inbox", target, &["error"]).await.expect_err(target);
        assert_eq!(err.status(), expected, "{target}");
    }
    let err = subscribe(&state, "inbox", "claude/watched", &["bogus"]).await.expect_err("unknown event");
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    // An external session can be read, so it can be watched.
    subscribe(&state, "inbox", "claude/external-s", &["exit"])
        .await
        .expect("external is readable");

    let picked = subscribe(&state, "inbox", "claude/watched", &["waiting", "error", "error"])
        .await
        .expect("subscribe");
    assert_eq!(picked.target, "claude/watched");
    assert_eq!(picked.events, vec![StatusEvent::Error, StatusEvent::Waiting]);
    assert!(!picked.report_to);

    say(&cfg, "watched", "fine");
    ended(&state, "watched", InjectionRunState::Ok, None).await;
    assert!(sent_to(&cfg, "inbox").is_empty(), "turn_end was not chosen");
    ended(&state, "watched", InjectionRunState::Failed, Some("API Error: 529 overloaded")).await;
    let sent = sent_to(&cfg, "inbox");
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert!(sent[0].contains(" event=\"error\" subject=\"claude/watched\" "), "{}", sent[0]);
    assert!(sent[0].contains(" error=\"rate_limit\" "), "{}", sent[0]);

    status::tick(&state.drive, now_ms()).await;
    cfg.lock().unwrap().residents.remove(&(Source::Claude, "watched".to_string()));
    status::tick(&state.drive, now_ms()).await;
    assert_eq!(sent_to(&cfg, "inbox").len(), 1, "exit was not chosen");

    // An empty list unsubscribes.
    subscribe(&state, "inbox", "claude/watched", &[]).await.expect("unsubscribe");
    say(&cfg, "watched", "broken again");
    ended(&state, "watched", InjectionRunState::Failed, Some("API Error: 500")).await;
    assert_eq!(sent_to(&cfg, "inbox").len(), 1);
}

#[tokio::test]
async fn a_session_nobody_watches_produces_nothing() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "plain", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "other", SessionScope::Owned, "/repo");
    let key = (Source::Claude, "plain".to_string());
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(60)));

    say(&cfg, "plain", "done");
    ended(&state, "plain", InjectionRunState::Ok, None).await;
    ended(&state, "plain", InjectionRunState::Failed, Some("You've hit your session limit")).await;
    cfg.lock().unwrap().residents.insert(key.clone());
    status::tick(&state.drive, now_ms()).await;
    cfg.lock().unwrap().residents.remove(&key);
    let t0 = now_ms();
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-x", "plain", "Bash: ls"), t0));
    status::tick(&state.drive, t0 + 30 * MINUTE).await;

    assert!(cfg.lock().unwrap().delivered_texts.is_empty(), "no reportTo, no subscriber, no receipt");
    assert!(store::list_audit(&state.paths, None, 50).iter().all(|e| e.action != "status_receipt"));
}

#[tokio::test]
async fn two_sessions_watching_each_other_stop_at_the_hop_ceiling() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "a", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "b", SessionScope::Owned, "/repo");
    subscribe(&state, "a", "claude/b", &["turn_end"]).await.expect("a watches b");
    subscribe(&state, "b", "claude/a", &["turn_end"]).await.expect("b watches a");

    // Every receipt wakes its receiver, whose turn's end wakes the other.
    let mut hops = Vec::new();
    for round in 0..12 {
        let (speaker, listener) = if round % 2 == 0 { ("a", "b") } else { ("b", "a") };
        let before = sent_to(&cfg, listener).len();
        say(&cfg, speaker, &format!("round {round}"));
        ended(&state, speaker, InjectionRunState::Ok, None).await;
        let sent = sent_to(&cfg, listener);
        if sent.len() == before {
            break;
        }
        let hop = sent
            .last()
            .unwrap()
            .split(" hop=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("hop")
            .to_string();
        hops.push(hop.parse::<u32>().expect("numeric hop"));
    }
    assert_eq!(hops, (1..=MAX_HOPS + 1).collect::<Vec<_>>(), "one past the message ceiling, then refused");

    // A person speaking to a session resets its streak, as for messages.
    state.drive.agents.reset_hops(Source::Claude, "a");
    say(&cfg, "a", "a person asked again");
    let before = sent_to(&cfg, "b").len();
    ended(&state, "a", InjectionRunState::Ok, None).await;
    assert_eq!(sent_to(&cfg, "b").len(), before + 1);
}

#[tokio::test]
async fn a_turn_that_ends_before_the_lineage_lands_is_reported_once_it_does() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "early", SessionScope::Owned, "/repo");
    say(&cfg, "early", "finished before anyone asked");

    ended(&state, "early", InjectionRunState::Ok, None).await;
    assert!(sent_to(&cfg, "boss").is_empty(), "no lineage yet");

    let lineage: AgentSessionMeta = serde_json::from_value(serde_json::json!({
        "createdBy": "claude/boss",
        "reportTo": "claude/boss",
        "createdAt": "2026-11-29T00:00:00.000Z",
    }))
    .expect("lineage");
    store::save_meta(&state.paths, Source::Claude, "early", &lineage);
    status::adopt(&state.drive, Source::Claude, "early").await;
    status::adopt(&state.drive, Source::Claude, "early").await;
    let sent = sent_to(&cfg, "boss");
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert!(sent[0].contains("\nlast message: finished before anyone asked\n"), "{}", sent[0]);
}

/// Every alert, as the push channel would have been handed it.
#[derive(Default)]
struct Recorded(Mutex<Vec<String>>);

impl Alerts for Recorded {
    fn turn(&self, _: Arc<Paths>, source: Source, id: String, outcome: InjectionRunState, error: Option<String>, driver: DriverStates) {
        let queued = driver.resident(source, &id).map(|r| r.queued);
        self.0
            .lock()
            .unwrap()
            .push(format!("turn {source}/{id} {outcome:?} {error:?} {queued:?}"));
    }

    fn question(&self, _: Arc<Paths>, source: Source, id: String, question: String) {
        self.0.lock().unwrap().push(format!("question {source}/{id} {question}"));
    }

    fn rotation(&self, _: Arc<Paths>, source: Source, id: String, outcome: RotationOutcome, trigger: RotationTrigger, text: String) {
        let outcome = matches!(outcome, RotationOutcome::Switched);
        let trigger = matches!(trigger, RotationTrigger::Limit);
        self.0.lock().unwrap().push(format!("rotation {source}/{id} {outcome} {trigger} {text}"));
    }
}

#[tokio::test]
async fn the_push_alerts_get_every_call_unchanged() {
    let (_dir, state, _cfg) = build_harness();
    let push = Arc::new(Recorded::default());
    let alerts = status::alerts(push.clone(), &state.drive);
    let paths = state.paths.clone();

    alerts.turn(
        paths.clone(),
        Source::Claude,
        "x".into(),
        InjectionRunState::Ok,
        None,
        DriverStates::default(),
    );
    alerts.turn(
        paths.clone(),
        Source::Codex,
        "y".into(),
        InjectionRunState::Failed,
        Some("boom".into()),
        DriverStates::default(),
    );
    alerts.turn(
        paths.clone(),
        Source::Claude,
        "x".into(),
        InjectionRunState::Running,
        None,
        DriverStates::default(),
    );
    alerts.question(paths.clone(), Source::Claude, "x".into(), "why?".into());
    alerts.rotation(
        paths,
        Source::Claude,
        "x".into(),
        RotationOutcome::Switched,
        RotationTrigger::Limit,
        "moved".into(),
    );

    assert_eq!(
        *push.0.lock().unwrap(),
        vec![
            "turn claude/x Ok None None".to_string(),
            "turn codex/y Failed Some(\"boom\") None".to_string(),
            "turn claude/x Running None None".to_string(),
            "question claude/x why?".to_string(),
            "rotation claude/x true true moved".to_string(),
        ]
    );
}
