//! A send whose caller goes away before the target takes it, as an MCP client
//! that gives up on a target still reopening its session does: the delivery
//! goes on, and is counted, audited and settled as it ends — or given back,
//! when the target refuses it then — as if the caller had waited. A person's
//! message is settled the same way, keeping a pick made meanwhile, as is the
//! answer to an expired question, which goes out as a message; and a send
//! made again under its key waits for the first, or is answered as it was
//! whatever has become of its target, and delivers nothing twice.

use std::time::SystemTime;

use gotcha::Json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::*;
use crate::agents::routes::keyed::{fingerprint, REUSED};

/// Hold `MockProvider::send` for `id` at its gate: told when the send
/// reaches the provider, and released when the target is to take it.
fn gate_send(cfg: &Arc<Mutex<HarnessConfig>>, id: &str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    cfg.lock()
        .unwrap()
        .send_gates
        .insert((Source::Claude, id.to_string()), (entered_tx, release_rx));
    (entered_rx, release_tx)
}

/// Hold the next lookup of session `id` ([`HarnessConfig::find_gates`]):
/// told when it begins, and released when it is to find the session.
fn gate_find(cfg: &Arc<Mutex<HarnessConfig>>, id: &str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    cfg.lock()
        .unwrap()
        .find_gates
        .insert((Source::Claude, id.to_string()), (entered_tx, release_rx));
    (entered_rx, release_tx)
}

/// A send of `message` to `claude/target`, under `key` if one is given.
fn to_target(message: &str, delivery: SendDeliveryMode, key: Option<&str>) -> SendAgentMessageBody {
    SendAgentMessageBody {
        target: "claude/target".to_string(),
        message: message.to_string(),
        delivery,
        queue_position: None,
        reason: None,
        idempotency_key: key.map(str::to_string),
    }
}

/// `from` sends `body`, on a task of its own: a request in flight.
fn sending(state: &DriveState, from: &str, body: SendAgentMessageBody) -> JoinHandle<Result<Json<SendAgentMessageResponse>, ApiError>> {
    tokio::spawn(send_agent_message(State(state.clone()), caller_of(from), ApiJson(body)))
}

/// Once the send has reached the provider, the caller's connection drops,
/// and the handler's future with it.
async fn given_up<T>(handler: JoinHandle<T>, entered: oneshot::Receiver<()>) {
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("the send reached the provider")
        .expect("entered");
    handler.abort();
    match handler.await {
        Err(error) => assert!(error.is_cancelled(), "{error}"),
        Ok(_) => panic!("the handler finished before it was given up on"),
    }
}

/// Wait for `what` to hold, polling.
async fn settled(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// What a message handed over says, out of the envelope a cross-session
/// message comes in.
fn said(sent: &str) -> &str {
    match sent.strip_prefix("<cross-session-message").and_then(|rest| rest.split_once(">\n\n")) {
        Some((_, body)) => body.strip_suffix("\n</cross-session-message>").unwrap_or(body),
        None => sent,
    }
}

/// How many times a message saying exactly `text` was handed to session `id`.
fn delivered(cfg: &Arc<Mutex<HarnessConfig>>, id: &str, text: &str) -> usize {
    let cfg = cfg.lock().unwrap();
    cfg.delivered_texts.iter().filter(|(to, sent)| to == id && said(sent) == text).count()
}

/// A harness with sessions `sender` and `target`.
fn sender_and_target() -> (tempfile::TempDir, DriveState, Arc<Mutex<HarnessConfig>>) {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "sender", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "target", SessionScope::Owned, "/repo");
    (dir, state, cfg)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_whose_caller_goes_away_is_delivered_once_and_settled() {
    let (_dir, state, cfg) = sender_and_target();
    let (entered, release) = gate_send(&cfg, "target");
    let handler = sending(&state, "sender", to_target("while you were away", SendDeliveryMode::Queue, None));
    given_up(handler, entered).await;
    assert_eq!(
        state.drive.agents.rate_spent("claude/sender", "claude/target"),
        1,
        "its slot is held meanwhile"
    );
    let _ = release.send(());

    settled("the delivery's audit entry", || {
        !store::list_audit(&state.paths, Some("claude/target"), 5).is_empty()
    })
    .await;
    let audit = store::list_audit(&state.paths, Some("claude/target"), 5);
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].action, "send_message");
    assert_eq!(audit[0].content_sha256, sha256_hex(b"while you were away"));
    assert!(audit[0].summary.contains("status=delivered"), "{}", audit[0].summary);
    assert_eq!(state.drive.agents.hop_for("claude/target"), Some(1), "its hop is kept");
    assert_eq!(state.drive.agents.rate_spent("claude/sender", "claude/target"), 1, "its slot stays spent");
    assert_eq!(delivered(&cfg, "target", "while you were away"), 1, "delivered once");
    assert_eq!(
        state.drive.agent_status.inputs_waiting("claude/target"),
        vec![audit[0].request_id.clone()],
        "its input waits for its own turn"
    );
}

/// One the target refuses once its caller has gone gives back what it took:
/// its rate slot, and no hop and no audit entry are left of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_refused_after_its_caller_went_away_gives_its_slot_back() {
    let (_dir, state, cfg) = sender_and_target();
    let (entered, release) = gate_send(&cfg, "target");
    let handler = sending(&state, "sender", to_target("refused later", SendDeliveryMode::Queue, None));
    given_up(handler, entered).await;
    cfg.lock().unwrap().fail_send = true;
    let _ = release.send(());

    // Nor is an input of it left for the target's next turn to take as its own.
    settled("its slot given back and its input forgotten", || {
        state.drive.agents.rate_spent("claude/sender", "claude/target") == 0 && state.drive.agent_status.inputs_waiting("claude/target").is_empty()
    })
    .await;
    assert_eq!(state.drive.agents.hop_for("claude/target"), None);
    assert!(store::list_audit(&state.paths, Some("claude/target"), 5).is_empty());
    assert_eq!(delivered(&cfg, "target", "refused later"), 0);
}

/// A steer whose caller goes away is still steered once the target takes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steer_whose_caller_goes_away_is_steered() {
    let (_dir, state, cfg) = sender_and_target();
    cfg.lock().unwrap().busy_sessions.insert((Source::Claude, "target".to_string()));
    let (entered, release) = gate_send(&cfg, "target");
    let handler = sending(&state, "sender", to_target("change of plan", SendDeliveryMode::Steer, None));
    given_up(handler, entered).await;
    let _ = release.send(());

    settled("the delivery's audit entry", || {
        !store::list_audit(&state.paths, Some("claude/target"), 5).is_empty()
    })
    .await;
    let audit = store::list_audit(&state.paths, Some("claude/target"), 5);
    assert!(
        audit[0].summary.contains("delivery=steer") && audit[0].summary.contains("status=steered"),
        "{}",
        audit[0].summary
    );
    let queue = cfg.lock().unwrap().queues[&(Source::Claude, "target".to_string())].clone();
    assert_eq!(queue.len(), 1);
    assert!(queue[0].steered, "{queue:?}");
    assert_eq!(audit[0].request_id.as_deref(), Some(queue[0].id.as_str()));
}

/// A send made again under its key while the first is still on its way
/// waits for it, and is answered as it is: one delivery, one audit entry,
/// one rate slot. Made again once it is in, it is answered at once; a key is
/// for one message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_made_again_under_its_key_waits_for_the_first_and_delivers_once() {
    let (_dir, state, cfg) = sender_and_target();
    let (entered, release) = gate_send(&cfg, "target");
    let first = sending(&state, "sender", to_target("just once", SendDeliveryMode::Queue, Some("job-1")));
    given_up(first, entered).await;

    let again = sending(&state, "sender", to_target("just once", SendDeliveryMode::Queue, Some("job-1")));
    settled("the send made again to wait for the first", || state.drive.agents.keyed.joined() == 1).await;
    assert!(!again.is_finished(), "it waits for the first, still held");
    let _ = release.send(());
    let answer = tokio::time::timeout(Duration::from_secs(5), again)
        .await
        .expect("answered once the first is")
        .expect("joined")
        .expect("the first's answer")
        .0;
    assert_eq!(answer.duplicate, Some(true));
    let audit = store::list_audit(&state.paths, Some("claude/target"), 5);
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].request_id.as_deref(), Some(answer.qid.as_str()), "the first's message");
    assert_eq!(delivered(&cfg, "target", "just once"), 1);
    assert_eq!(state.drive.agents.rate_spent("claude/sender", "claude/target"), 1);
    assert_eq!(
        state.drive.agents.keyed.kept(),
        [fingerprint("claude/target", "just once")],
        "what it was is kept as a digest"
    );

    let later = send_agent_message(
        State(state.clone()),
        caller_of("sender"),
        ApiJson(to_target("just once", SendDeliveryMode::Queue, Some("job-1"))),
    )
    .await
    .expect("replayed")
    .0;
    assert_eq!((later.duplicate, later.qid.as_str()), (Some(true), answer.qid.as_str()));
    assert_eq!(delivered(&cfg, "target", "just once"), 1);

    let reused = send_agent_message(
        State(state.clone()),
        caller_of("sender"),
        ApiJson(to_target("something else", SendDeliveryMode::Queue, Some("job-1"))),
    )
    .await
    .expect_err("a key is for one message");
    assert_eq!((reused.status(), reused.body()["error"].as_str()), (StatusCode::CONFLICT, Some(REUSED)));
    assert_eq!(delivered(&cfg, "target", "something else"), 0);
}

/// A refusal is not kept: the send made again under its key is a new one.
#[tokio::test]
async fn a_send_refused_under_a_key_can_be_made_again_under_it() {
    let (_dir, state, cfg) = sender_and_target();
    cfg.lock().unwrap().fail_send = true;
    let send = || {
        send_agent_message(
            State(state.clone()),
            caller_of("sender"),
            ApiJson(to_target("try again", SendDeliveryMode::Queue, Some("job-2"))),
        )
    };
    let refused = send().await.expect_err("refused");
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    cfg.lock().unwrap().fail_send = false;
    let sent = send().await.expect("sent").0;
    assert_eq!(sent.duplicate, None, "a send of its own, not a replay of the refusal");
    assert_eq!(delivered(&cfg, "target", "try again"), 1);
}

/// A send made again under its key once its target can no longer take
/// messages is answered as the first was, with its message's id; a new send
/// to that target is still refused.
#[tokio::test]
async fn a_send_made_again_under_its_key_after_its_target_went_is_answered_as_the_first() {
    let (_dir, state, cfg) = sender_and_target();
    let send = |message: &'static str, key: &'static str| {
        send_agent_message(
            State(state.clone()),
            caller_of("sender"),
            ApiJson(to_target(message, SendDeliveryMode::Queue, Some(key))),
        )
    };
    let first = send("before it went", "job-3").await.expect("sent").0;
    cfg.lock().unwrap().archived.insert((Source::Claude, "target".to_string()));

    let again = send("before it went", "job-3").await.expect("answered as the first was").0;
    assert_eq!((again.qid.as_str(), again.duplicate), (first.qid.as_str(), Some(true)));
    assert_eq!(delivered(&cfg, "target", "before it went"), 1);
    send("after it went", "job-4").await.expect_err("a new send to it is refused");
    assert_eq!(delivered(&cfg, "target", "after it went"), 0);
}

/// A person's message, with an attachment, whose client goes away before the
/// session takes it is settled once the session does: the attachment marked
/// sent, so the uploads sweep keeps it with the session; the settings it was
/// sent with kept; and the session's run of agent messages ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_whose_client_goes_away_is_settled_with_its_attachment() {
    let (_dir, state, cfg) = sender_and_target();
    send_agent_message(
        State(state.clone()),
        caller_of("sender"),
        ApiJson(to_target("from an agent", SendDeliveryMode::Queue, None)),
    )
    .await
    .expect("an agent's message first");
    assert_eq!(state.drive.agents.hop_for("claude/target"), Some(1));
    let uploads = state.drive.paths.uploads_dir();
    let upload = uploads.join(uuid::Uuid::new_v4().to_string()).join("shot.png");
    let unsent = uploads.join(uuid::Uuid::new_v4().to_string()).join("other.png");
    for file in [&upload, &unsent] {
        std::fs::create_dir_all(file.parent().expect("its directory")).expect("upload dir");
        std::fs::write(file, b"png").expect("upload");
    }

    let (entered, release) = gate_send(&cfg, "target");
    let handler = tokio::spawn(send_message(
        State(state.clone()),
        droppen_auth::MaybeIdentity(None),
        None,
        ApiPath((Source::Claude, "target".to_string())),
        ApiJson(SendMessage {
            text: "look at this".to_string(),
            model: Optional(Some("model-from-the-composer".to_string())),
            effort: Default::default(),
            permission: Default::default(),
            account_id: None,
            images: Optional(Some(vec![upload.to_string_lossy().into_owned()])),
            files: Default::default(),
            client_message_id: Default::default(),
        }),
    ));
    given_up(handler, entered).await;
    let _ = release.send(());

    settled("its settings kept", || {
        state
            .drive
            .composer
            .session(Source::Claude, "target")
            .is_some_and(|choice| choice.model.0.as_deref() == Some("model-from-the-composer"))
    })
    .await;
    assert_eq!(delivered(&cfg, "target", "look at this"), 1);
    assert_eq!(state.drive.agents.hop_for("claude/target"), None, "a person's message ends the run");
    // A day and more later, the sweep takes what no message was sent with.
    let long_ago = SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60);
    for file in [&upload, &unsent] {
        std::fs::File::open(file.parent().expect("its directory"))
            .and_then(|dir| dir.set_modified(long_ago))
            .expect("aged");
    }
    droppen_workbench::files::FileRoots::of(&state.drive.paths).sweep_uploads().await;
    assert!(upload.exists(), "the attachment sent is kept");
    assert!(!unsent.exists(), "one never sent is swept");
}

/// One the session refuses once its client has gone gives back what it
/// took: no input of it is left for the session's next turn to take as a
/// person's, and its attachment stays unsent, for the uploads sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_refused_after_its_client_went_away_leaves_nothing_behind() {
    let (_dir, state, cfg) = sender_and_target();
    let upload = state.drive.paths.uploads_dir().join(uuid::Uuid::new_v4().to_string()).join("shot.png");
    std::fs::create_dir_all(upload.parent().expect("its directory")).expect("upload dir");
    std::fs::write(&upload, b"png").expect("upload");

    let (entered, release) = gate_send(&cfg, "target");
    let handler = tokio::spawn(send_message(
        State(state.clone()),
        droppen_auth::MaybeIdentity(None),
        None,
        ApiPath((Source::Claude, "target".to_string())),
        ApiJson(SendMessage {
            text: "refused later".to_string(),
            model: Default::default(),
            effort: Default::default(),
            permission: Default::default(),
            account_id: None,
            images: Optional(Some(vec![upload.to_string_lossy().into_owned()])),
            files: Default::default(),
            client_message_id: Default::default(),
        }),
    ));
    given_up(handler, entered).await;
    assert_eq!(
        state.drive.agent_status.inputs_waiting("claude/target").len(),
        1,
        "on record while it is on its way"
    );
    cfg.lock().unwrap().fail_send = true;
    let _ = release.send(());

    settled("its input forgotten", || {
        state.drive.agent_status.inputs_waiting("claude/target").is_empty()
    })
    .await;
    assert_eq!(delivered(&cfg, "target", "refused later"), 0);
    let long_ago = SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60);
    std::fs::File::open(upload.parent().expect("its directory"))
        .and_then(|dir| dir.set_modified(long_ago))
        .expect("aged");
    droppen_workbench::files::FileRoots::of(&state.drive.paths).sweep_uploads().await;
    assert!(!upload.exists(), "an attachment never sent is swept");
}

/// A pick saved while a person's message is still being looked up, before
/// it is handed over, and after its client went away, stays: the message is
/// on its way from the moment it comes, so the pick comes after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pick_saved_while_a_message_given_up_on_is_looked_up_stays() {
    let (_dir, state, cfg) = sender_and_target();
    let (entered, release) = gate_find(&cfg, "target");
    let handler = tokio::spawn(send_message(
        State(state.clone()),
        droppen_auth::MaybeIdentity(None),
        None,
        ApiPath((Source::Claude, "target".to_string())),
        ApiJson(SendMessage {
            text: "looked up slowly".to_string(),
            model: Optional(Some("model-it-carries".to_string())),
            effort: Default::default(),
            permission: Default::default(),
            account_id: None,
            images: Default::default(),
            files: Default::default(),
            client_message_id: Default::default(),
        }),
    ));
    given_up(handler, entered).await;
    let picked = ComposerChoice {
        model: Optional(Some("model-picked-after".to_string())),
        ..Default::default()
    };
    state
        .drive
        .composer
        .update(Source::Claude, ModelRule::NAMED, Some("target"), &picked)
        .await
        .expect("picked");
    let _ = release.send(());

    let on_its_way =
        || droppen_instance::db::at(state.drive.paths.config_db()).kv_get(droppen_instance::db::scope::COMPOSER_SENDING, "claude/target");
    settled("the message delivered and settled", || {
        delivered(&cfg, "target", "looked up slowly") == 1 && on_its_way().is_none()
    })
    .await;
    assert_eq!(
        state
            .drive
            .composer
            .session(Source::Claude, "target")
            .and_then(|choice| choice.model.0)
            .as_deref(),
        Some("model-picked-after")
    );
}

/// A pick saved while a person's message is on its way stays as it was
/// saved once the session takes the message: the message's own settings
/// are kept only where no pick came after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pick_saved_while_a_message_is_on_its_way_stays() {
    let (_dir, state, cfg) = sender_and_target();
    let (entered, release) = gate_send(&cfg, "target");
    let handler = tokio::spawn(send_message(
        State(state.clone()),
        droppen_auth::MaybeIdentity(None),
        None,
        ApiPath((Source::Claude, "target".to_string())),
        ApiJson(SendMessage {
            text: "with these".to_string(),
            model: Optional(Some("model-it-was-sent-with".to_string())),
            effort: Optional(Some("high".to_string())),
            permission: Default::default(),
            account_id: None,
            images: Default::default(),
            files: Default::default(),
            client_message_id: Default::default(),
        }),
    ));
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("the message reached the session")
        .expect("entered");
    let picked = ComposerChoice {
        model: Optional(Some("model-picked-meanwhile".to_string())),
        ..Default::default()
    };
    state
        .drive
        .composer
        .update(Source::Claude, state.drive.providers.model_rule(Source::Claude), Some("target"), &picked)
        .await
        .expect("picked");
    let _ = release.send(());
    tokio::time::timeout(Duration::from_secs(5), handler)
        .await
        .expect("in time")
        .expect("joined")
        .expect("sent");

    let choice = state.drive.composer.session(Source::Claude, "target").expect("its choice");
    assert_eq!(choice.model.0.as_deref(), Some("model-picked-meanwhile"), "the pick stays");
    assert_eq!(choice.effort.0.as_deref(), Some("high"), "what no pick came after is the message's");
    assert_eq!(delivered(&cfg, "target", "with these"), 1);
}

/// `POST path` with `body` to the server at `addr`, on a connection of its
/// own that is left open, to be given up on ([`hang_up`]).
async fn post_held(addr: std::net::SocketAddr, path: &str, body: &Value) -> tokio::net::TcpStream {
    let body = serde_json::to_vec(body).expect("encode body");
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    stream.write_all(head.as_bytes()).await.expect("the request's head");
    stream.write_all(&body).await.expect("its body");
    stream
}

/// Close the client's side of `stream`, and read until the server closes
/// its own, with no answer: it let the request go.
async fn hang_up(mut stream: tokio::net::TcpStream) {
    stream.shutdown().await.expect("our side closed");
    let mut answer = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut answer))
        .await
        .expect("the server closes its side");
    match read {
        Ok(_) => assert!(answer.is_empty(), "no answer: {}", String::from_utf8_lossy(&answer)),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset, "{error}"),
    }
}

/// The answer to an expired question goes out as a message. Answered over a
/// real connection whose client goes away before the session takes that
/// message — the server reads the client's end and drops the request — the
/// answer is delivered all the same, once, and the question stays answered;
/// one the session refuses then leaves its question open again, to be
/// answered once more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_questions_answer_whose_client_goes_away_is_delivered_once_or_given_back() {
    let (_dir, state, cfg) = sender_and_target();
    let questions = state.drive.injections.host.questions();
    let now = droppen_provider::questions::now_ms();
    for (request, asked) in [("req-delivered", "Retry?"), ("req-refused", "Try again?")] {
        questions.open(request, "target", None, &make_question(asked), now);
        questions.close(request, QuestionState::Expired, now + 1);
    }
    let app = gotcha::axum::Router::new()
        .route(
            "/api/sessions/{source}/{id}/questions/{requestId}/answer",
            gotcha::axum::routing::post(answer_question),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });
    let state_of = |request: &str| questions.get(request).map(|stored| stored.state);

    let (entered, release) = gate_send(&cfg, "target");
    let answer = serde_json::json!({"answers": {"Retry?": "Yes"}});
    let request = post_held(addr, "/api/sessions/claude/target/questions/req-delivered/answer", &answer).await;
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("the answer reached the session")
        .expect("entered");
    hang_up(request).await;
    let _ = release.send(());
    settled("the answer delivered", || {
        delivered(&cfg, "target", "Answer to your question \"Retry?\": Yes") == 1
    })
    .await;
    assert_eq!(state_of("req-delivered"), Some(QuestionState::Answered));

    let (entered, release) = gate_send(&cfg, "target");
    let answer = serde_json::json!({"answers": {"Try again?": "Yes"}});
    let request = post_held(addr, "/api/sessions/claude/target/questions/req-refused/answer", &answer).await;
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("the answer reached the session")
        .expect("entered");
    hang_up(request).await;
    cfg.lock().unwrap().fail_send = true;
    let _ = release.send(());
    settled("the question open again", || state_of("req-refused") == Some(QuestionState::Expired)).await;
    let handed: Vec<String> = cfg.lock().unwrap().delivered_texts.iter().map(|(_, sent)| sent.clone()).collect();
    assert_eq!(
        handed,
        ["Answer to your question \"Retry?\": Yes"],
        "the other refused, so never handed over"
    );
    server.abort();
}

/// Every answer, refusal, envelope and audit entry of `send_message`, whole:
/// what a session reads of its own send does not change with who else sends
/// the same way.
#[tokio::test]
async fn what_a_send_answers_wraps_and_records_word_for_word() {
    let (dir, state, cfg) = sender_and_target();
    let chats = chats_cwd(&state.paths).to_string_lossy().into_owned();
    add_session(dir.path(), &cfg, "chat", SessionScope::Owned, &chats);
    add_session(dir.path(), &cfg, "archived", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "external", SessionScope::External, "/repo");
    add_session(dir.path(), &cfg, "stubborn", SessionScope::Owned, "/repo");
    {
        let mut cfg = cfg.lock().unwrap();
        cfg.archived.insert((Source::Claude, "archived".to_string()));
        for busy in ["target", "stubborn"] {
            cfg.busy_sessions.insert((Source::Claude, busy.to_string()));
            cfg.residents.insert((Source::Claude, busy.to_string()));
        }
        cfg.refuse_steer_for
            .insert((Source::Claude, "stubborn".to_string()), "no steering here".to_string());
    }
    let answer = |to: &'static str, message: &'static str, delivery: SendDeliveryMode, reason: Option<&'static str>| {
        let body = SendAgentMessageBody {
            target: to.to_string(),
            message: message.to_string(),
            delivery,
            queue_position: None,
            reason: reason.map(str::to_string),
            idempotency_key: None,
        };
        let state = state.clone();
        async move {
            match send_agent_message(State(state), caller_of("sender"), ApiJson(body)).await {
                Ok(sent) => {
                    let mut said = serde_json::to_value(sent.0).expect("json");
                    assert!(said["qid"].take().is_string());
                    format!("200 {said}")
                }
                Err(refused) => format!("{} {}", refused.status().as_u16(), refused.body()),
            }
        }
    };
    use SendDeliveryMode::{Interrupt, Queue, Steer};
    let expected = [
        (
            "claude/target",
            " one ",
            Queue,
            None,
            r#"200 {"accepted":true,"queued":true,"deliveryStatus":"queued","qid":null,"queuePosition":1,"queueEnd":"tail","target":"claude/target","hop":1}"#,
        ),
        (
            "claude/target",
            "two",
            Steer,
            Some(" why "),
            r#"200 {"accepted":true,"queued":false,"deliveryStatus":"steered","qid":null,"target":"claude/target","hop":1}"#,
        ),
        (
            "claude/target",
            "three",
            Interrupt,
            None,
            r#"200 {"accepted":true,"queued":true,"deliveryStatus":"queued","qid":null,"queuePosition":2,"queueEnd":"head","interrupted":true,"target":"claude/target","hop":1}"#,
        ),
        (
            "claude/stubborn",
            "four",
            Steer,
            None,
            r#"200 {"accepted":true,"queued":true,"deliveryStatus":"queued","qid":null,"queuePosition":1,"queueEnd":"head","steerNote":"no steering here; message remains queued (use delivery='interrupt' to cancel the active turn first)","target":"claude/stubborn","hop":1}"#,
        ),
        (
            "claude/sender",
            "five",
            Queue,
            None,
            r#"400 {"error":"cannot send a message to yourself"}"#,
        ),
        ("claude/target", "  ", Queue, None, r#"400 {"error":"message is empty"}"#),
        (
            "claude/nobody",
            "six",
            Queue,
            None,
            r#"404 {"error":"target session not found: claude/nobody"}"#,
        ),
        (
            "claude/archived",
            "six",
            Queue,
            None,
            r#"404 {"error":"target session not found: claude/archived"}"#,
        ),
        (
            "claude/chat",
            "six",
            Queue,
            None,
            r#"404 {"error":"target session not found: claude/chat"}"#,
        ),
        (
            "claude/external",
            "six",
            Queue,
            None,
            r#"404 {"error":"target session not found: claude/external"}"#,
        ),
        ("@nobody", "six", Queue, None, r#"404 {"error":"target agent not found: @nobody"}"#),
    ];
    for (to, message, delivery, reason, words) in expected {
        assert_eq!(answer(to, message, delivery, reason).await, words, "{to} {message}");
    }
    cfg.lock().unwrap().fail_send = true;
    assert_eq!(
        answer("claude/target", "seven", Queue, None).await,
        r#"409 {"error":"simulated send failure"}"#,
        "refused by the target"
    );
    cfg.lock().unwrap().fail_send = false;
    for _ in 0..3 {
        assert!(answer("claude/target", "again", Queue, None).await.starts_with("200 "));
    }
    assert_eq!(
        answer("claude/target", "eight", Queue, None).await,
        r#"429 {"error":"cross-session rate limit reached for this target; wait before sending again"}"#,
        "three before, three again, and none for the refused one"
    );

    let sent = cfg.lock().unwrap().delivered_texts.clone();
    assert_eq!(
        sent[0],
        (
            "target".to_string(),
            "<cross-session-message from=\"claude/sender\" from-name=\"claude: session sender\" hop=\"1\">\n\none\n</cross-session-message>"
                .to_string()
        )
    );
    let mut rows = store::list_audit(&state.paths, None, 100);
    rows.sort_by_key(|row| row.id);
    let rows: Vec<String> = rows
        .iter()
        .map(|row| {
            assert!(row.request_id.is_some(), "the queue id");
            format!(
                "{} {} {} {} | {}",
                row.caller_ref,
                row.action,
                row.target_ref.as_deref().unwrap_or("-"),
                row.summary,
                row.reason.as_deref().unwrap_or("-")
            )
        })
        .collect();
    let queued = "claude/sender send_message claude/target sent cross-session message (delivery=queue, queue=tail, status=queued, hop=1, interrupted=false) | -";
    assert_eq!(
        rows,
        [
            queued,
            "claude/sender send_message claude/target sent cross-session message (delivery=steer, queue=head, status=steered, hop=1, interrupted=false) | why",
            "claude/sender send_message claude/target sent cross-session message (delivery=interrupt, queue=head, status=queued, hop=1, interrupted=true) | -",
            "claude/sender send_message claude/stubborn sent cross-session message (delivery=steer, queue=head, status=queued, hop=1, interrupted=false) | -",
            queued,
            queued,
            queued,
        ],
        "and none for what was refused"
    );
}

/// Run `req` on a spawned task while holding `MockReader::find` for `id`,
/// invoke `land` once the request enters the recheck window (after `listed()`
/// has already returned), release the gate, and return the handler's result.
async fn resolve_with_transcript_landing<F, T>(cfg: &Arc<Mutex<HarnessConfig>>, id: &str, req: F, land: impl FnOnce()) -> T
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (entered, release) = gate_find(cfg, id);
    let handle = tokio::spawn(req);
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("recheck reached find_summary")
        .expect("entered");
    land();
    let _ = release.send(());
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("request finished in time")
        .expect("joined")
}

/// Seed a mock session file with customizable `cwd` and `parent_id` fields.
fn add_session_with_fields(dir: &Path, cfg: &Arc<Mutex<HarnessConfig>>, id: &str, scope: SessionScope, cwd: Option<&str>, parent_id: Option<&str>) {
    let file = dir.join(format!("claude-{id}.jsonl"));
    std::fs::write(&file, format!("hello from {id}\n")).expect("write transcript");
    cfg.lock().unwrap().sessions.insert(
        (Source::Claude, id.to_string()),
        MockSession {
            source: Source::Claude,
            id: id.to_string(),
            scope,
            cwd: cwd.map(str::to_owned),
            parent_id: parent_id.map(str::to_owned),
            file,
            agent_name: None,
            status: SessionStatus::Idle,
            updated_at: "2026-10-10T00:00:00.000Z".to_string(),
        },
    );
}

/// A freshly started owned session whose transcript hits disk after `listed()`
/// ran and before `resolve_target`'s `find_summary` recheck is still admitted
/// under the list's rules rather than rejected as 404.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fresh_resident_whose_transcript_lands_before_recheck_is_delivered() {
    use crate::agents::status::{subscribe_agent_status, SubscribeStatusBody};

    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "sender", SessionScope::Owned, "/repo");
    cfg.lock().unwrap().residents.insert((Source::Claude, "target".to_string()));

    let sent = resolve_with_transcript_landing(
        &cfg,
        "target",
        send_agent_message(
            State(state.clone()),
            caller_of("sender"),
            ApiJson(to_target("arrived mid-resolve", SendDeliveryMode::Queue, None)),
        ),
        || add_session(dir.path(), &cfg, "target", SessionScope::Owned, "/repo"),
    )
    .await
    .expect("owned transcript landing before recheck must not 404")
    .0;
    assert!(sent.accepted);
    assert_eq!(sent.target, "claude/target");
    assert_eq!(delivered(&cfg, "target", "arrived mid-resolve"), 1);

    // A freshly started session with known non-chat `meta.cwd` is still
    // admitted when its on-disk transcript lands before writing its `cwd` line.
    cfg.lock().unwrap().residents.insert((Source::Claude, "meta-no-cwd".to_string()));
    store::save_meta(
        &state.paths,
        Source::Claude,
        "meta-no-cwd",
        &AgentSessionMeta {
            created_by: "claude/sender".to_string(),
            report_to: "claude/sender".to_string(),
            cwd: Some("/repo".to_string()),
            agent_name: None,
            account: None,
            permission: None,
            permission_source: None,
            created_at: "2026-10-10T00:00:00.000Z".to_string(),
        },
    );
    let sent_meta = resolve_with_transcript_landing(
        &cfg,
        "meta-no-cwd",
        send_agent_message(
            State(state.clone()),
            caller_of("sender"),
            ApiJson(SendAgentMessageBody {
                target: "claude/meta-no-cwd".to_string(),
                message: "meta cwd covers early transcript".to_string(),
                delivery: SendDeliveryMode::Queue,
                queue_position: None,
                reason: None,
                idempotency_key: None,
            }),
        ),
        || add_session_with_fields(dir.path(), &cfg, "meta-no-cwd", SessionScope::Owned, None, None),
    )
    .await
    .expect("owned resident with known non-chat meta.cwd must be admitted")
    .0;
    assert!(sent_meta.accepted);
    assert_eq!(delivered(&cfg, "meta-no-cwd", "meta cwd covers early transcript"), 1);

    // The `ScopeFilter::All` callers (`read_session` and `subscribe_status`)
    // admit an owned resident landing in the same window too.
    for id in ["read-fresh", "watch-fresh"] {
        cfg.lock().unwrap().residents.insert((Source::Claude, id.to_string()));
    }

    let read_resp = resolve_with_transcript_landing(
        &cfg,
        "read-fresh",
        read_agent_transcript_by_target(
            State(state.clone()),
            caller_of("sender"),
            ApiQuery(ReadAgentTranscriptByTargetQuery {
                target: "claude/read-fresh".to_string(),
                limit: None,
                include_tools: None,
            }),
        ),
        || add_session(dir.path(), &cfg, "read-fresh", SessionScope::Owned, "/repo"),
    )
    .await
    .expect("owned transcript landing before recheck must be readable")
    .0;
    assert_eq!(read_resp.target, "claude/read-fresh");

    let sub_resp = resolve_with_transcript_landing(
        &cfg,
        "watch-fresh",
        subscribe_agent_status(
            State(state.clone()),
            caller_of("sender"),
            ApiJson(SubscribeStatusBody {
                target: "claude/watch-fresh".to_string(),
                events: vec!["waiting".to_string()],
                waiting_after_seconds: None,
            }),
        ),
        || add_session(dir.path(), &cfg, "watch-fresh", SessionScope::Owned, "/repo"),
    )
    .await
    .expect("owned transcript landing before recheck must be subscribable")
    .0;
    assert_eq!(sub_resp.target, "claude/watch-fresh");
}

/// An instant chat (direct path, symlinked path, or opening lines before `cwd`
/// is written) whose transcript lands between `listed()` and `resolve_target`'s
/// `find_summary` recheck is still rejected with 404.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instant_chat_whose_transcript_lands_before_recheck_still_returns_404() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "sender", SessionScope::Owned, "/repo");

    let chats = chats_cwd(&state.paths);
    std::fs::create_dir_all(&chats).expect("chats dir");
    let linked = dir.path().join("chat-link");
    std::os::unix::fs::symlink(&chats, &linked).expect("chat symlink");

    let direct = chats.to_string_lossy().into_owned();
    let symlinked = linked.to_string_lossy().into_owned();

    for (id, cwd) in [
        ("chat-fresh", Some(direct.as_str())),
        ("chat-link-fresh", Some(symlinked.as_str())),
        ("chat-no-cwd-yet", None),
    ] {
        cfg.lock().unwrap().residents.insert((Source::Claude, id.to_string()));
        let err = resolve_with_transcript_landing(
            &cfg,
            id,
            send_agent_message(
                State(state.clone()),
                caller_of("sender"),
                ApiJson(SendAgentMessageBody {
                    target: format!("claude/{id}"),
                    message: "must not reach instant chat".to_string(),
                    delivery: SendDeliveryMode::Queue,
                    queue_position: None,
                    reason: None,
                    idempotency_key: None,
                }),
            ),
            || add_session_with_fields(dir.path(), &cfg, id, SessionScope::Owned, cwd, None),
        )
        .await
        .expect_err("instant chat must stay 404");
        assert_eq!(err.status(), StatusCode::NOT_FOUND, "{id}: {}", err.body());
        assert_eq!(
            err.body()["error"].as_str(),
            Some(format!("target session not found: claude/{id}").as_str())
        );
        assert_eq!(delivered(&cfg, id, "must not reach instant chat"), 0);
    }
}

/// An external session whose transcript lands between `listed()` and
/// `resolve_target`'s `find_summary` recheck is still rejected with 404 on
/// owned-only routes, and rejected as external on status subscriptions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_session_whose_transcript_lands_before_recheck_still_returns_404() {
    use crate::agents::status::{subscribe_agent_status, SubscribeStatusBody};

    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "sender", SessionScope::Owned, "/repo");
    cfg.lock().unwrap().residents.insert((Source::Claude, "ext-fresh".to_string()));

    let err = resolve_with_transcript_landing(
        &cfg,
        "ext-fresh",
        send_agent_message(
            State(state.clone()),
            caller_of("sender"),
            ApiJson(SendAgentMessageBody {
                target: "claude/ext-fresh".to_string(),
                message: "must not reach external".to_string(),
                delivery: SendDeliveryMode::Queue,
                queue_position: None,
                reason: None,
                idempotency_key: None,
            }),
        ),
        || add_session(dir.path(), &cfg, "ext-fresh", SessionScope::External, "/repo"),
    )
    .await
    .expect_err("external session must stay 404 on send");
    assert_eq!(err.status(), StatusCode::NOT_FOUND, "{}", err.body());
    assert_eq!(err.body()["error"].as_str(), Some("target session not found: claude/ext-fresh"));
    assert_eq!(delivered(&cfg, "ext-fresh", "must not reach external"), 0);

    // On `ScopeFilter::All` (`subscribe_status`), an external session landing
    // in the same window must still hit the external-session refusal rather
    // than falling through to `FreshResident`.
    cfg.lock().unwrap().residents.insert((Source::Claude, "ext-sub".to_string()));
    let err = resolve_with_transcript_landing(
        &cfg,
        "ext-sub",
        subscribe_agent_status(
            State(state.clone()),
            caller_of("sender"),
            ApiJson(SubscribeStatusBody {
                target: "claude/ext-sub".to_string(),
                events: vec!["waiting".to_string()],
                waiting_after_seconds: None,
            }),
        ),
        || add_session(dir.path(), &cfg, "ext-sub", SessionScope::External, "/repo"),
    )
    .await
    .expect_err("external session must still be refused for status subscription");
    assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{}", err.body());
    assert_eq!(
        err.body()["error"].as_str(),
        Some("an external session is not driven by Droppen and never sends status events")
    );
}

/// A delegated subagent thread (`parent_id` set) whose transcript lands before
/// `resolve_target`'s `find_summary` recheck is still rejected with 404.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delegated_subagent_whose_transcript_lands_before_recheck_still_returns_404() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "sender", SessionScope::Owned, "/repo");
    cfg.lock().unwrap().residents.insert((Source::Claude, "subagent-fresh".to_string()));

    let err = resolve_with_transcript_landing(
        &cfg,
        "subagent-fresh",
        send_agent_message(
            State(state.clone()),
            caller_of("sender"),
            ApiJson(SendAgentMessageBody {
                target: "claude/subagent-fresh".to_string(),
                message: "must not reach subagent".to_string(),
                delivery: SendDeliveryMode::Queue,
                queue_position: None,
                reason: None,
                idempotency_key: None,
            }),
        ),
        || add_session_with_fields(dir.path(), &cfg, "subagent-fresh", SessionScope::Owned, Some("/repo"), Some("parent-1")),
    )
    .await
    .expect_err("delegated subagent must stay 404");
    assert_eq!(err.status(), StatusCode::NOT_FOUND, "{}", err.body());
    assert_eq!(err.body()["error"].as_str(), Some("target session not found: claude/subagent-fresh"));
    assert_eq!(delivered(&cfg, "subagent-fresh", "must not reach subagent"), 0);
}

/// A summary admitted via `find_summary` receives the live driver state overlay
/// (`status`, `activity`, `resident`) matching rows from `listed()`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fresh_resident_summary_landing_before_recheck_gets_driver_overlay() {
    use droppen_sessions::{ScopeFilter, SessionActivity};

    let (dir, state, cfg) = build_harness();
    {
        let mut guard = cfg.lock().unwrap();
        guard.residents.insert((Source::Claude, "busy-fresh".to_string()));
        guard.busy_sessions.insert((Source::Claude, "busy-fresh".to_string()));
    }

    let drive = state.drive.clone();
    let resolved = resolve_with_transcript_landing(
        &cfg,
        "busy-fresh",
        async move { resolve_target(&drive, "claude/busy-fresh", ScopeFilter::Owned, &[], &HashMap::new()).await },
        || add_session(dir.path(), &cfg, "busy-fresh", SessionScope::Owned, "/repo"),
    )
    .await
    .expect("busy fresh resident must resolve to Summary");

    let ResolvedTarget::Summary(summary) = resolved else {
        panic!("expected ResolvedTarget::Summary after transcript landed");
    };
    assert_eq!(summary.status, SessionStatus::Running);
    assert_eq!(summary.activity, SessionActivity::Working);
    assert!(summary.resident.0.is_some(), "live resident overlay must be populated");
}

/// `list_pending` filtered by `target` includes a session resolved through the
/// `find_summary` recheck even when it was absent from the earlier `listed()`
/// snapshot and has no `agent-meta` entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_pending_includes_target_whose_transcript_lands_before_recheck() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "sender", SessionScope::Owned, "/repo");
    cfg.lock().unwrap().residents.insert((Source::Claude, "pending-fresh".to_string()));
    state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-fresh", "pending-fresh", "Bash: ls"), 10_000);

    let resp = resolve_with_transcript_landing(
        &cfg,
        "pending-fresh",
        list_pending(
            State(state.clone()),
            caller_of("sender"),
            ApiQuery(ListPendingQuery {
                target: Some("claude/pending-fresh".to_string()),
                cwd: None,
            }),
        ),
        || add_session(dir.path(), &cfg, "pending-fresh", SessionScope::Owned, "/repo"),
    )
    .await
    .expect("list_pending must resolve and return pending prompt")
    .0;
    assert_eq!(resp.total, 1);
    assert_eq!(resp.permissions.len(), 1);
    assert_eq!(resp.permissions[0].request_id, "perm-fresh");
    assert_eq!(resp.permissions[0].session_ref, "claude/pending-fresh");

    // An unwritten live resident with no `agent-meta` (indistinguishable from
    // an instant chat before its transcript lands) stays excluded (`total == 0`),
    // while an unwritten resident spawned via `start_session` (`agent-meta`
    // present) continues to report its pending prompt.
    {
        let mut guard = cfg.lock().unwrap();
        guard.residents.insert((Source::Claude, "unwritten-no-meta".to_string()));
        guard.residents.insert((Source::Claude, "unwritten-with-meta".to_string()));
    }
    store::save_meta(
        &state.paths,
        Source::Claude,
        "unwritten-with-meta",
        &AgentSessionMeta {
            created_by: "claude/sender".to_string(),
            report_to: "claude/sender".to_string(),
            cwd: Some("/repo".to_string()),
            agent_name: None,
            account: None,
            permission: None,
            permission_source: None,
            created_at: "2026-10-10T00:00:00.000Z".to_string(),
        },
    );
    state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-no-meta", "unwritten-no-meta", "Bash: id"), 10_000);
    state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-with-meta", "unwritten-with-meta", "Bash: pwd"), 10_000);

    let without_meta = list_pending(
        State(state.clone()),
        caller_of("sender"),
        ApiQuery(ListPendingQuery {
            target: Some("claude/unwritten-no-meta".to_string()),
            cwd: None,
        }),
    )
    .await
    .expect("list_pending without meta succeeds")
    .0;
    assert_eq!(without_meta.total, 0);
    assert!(without_meta.permissions.is_empty());

    let with_meta = list_pending(
        State(state.clone()),
        caller_of("sender"),
        ApiQuery(ListPendingQuery {
            target: Some("claude/unwritten-with-meta".to_string()),
            cwd: None,
        }),
    )
    .await
    .expect("list_pending with meta succeeds")
    .0;
    assert_eq!(with_meta.total, 1);
    assert_eq!(with_meta.permissions[0].request_id, "perm-with-meta");
}
