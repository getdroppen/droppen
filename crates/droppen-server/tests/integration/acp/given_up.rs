//! A message whose sender goes away while its session reopens, over a real
//! HTTP connection: the client closes its side while the agent still reloads
//! the session, and the server, reading that, lets the request go before the
//! session is open. The message is delivered all the same, once, by the
//! process that reopened the session, which is not ended for it and takes the
//! next message without reloading again; and it is settled as if its sender
//! had stayed: a person's message keeps the model it ran on, a cross-session
//! send is audited. A send made again under its key is answered as the
//! first, delivering nothing twice. A start given up on while its agent opens
//! the session is started all the same: its first message run once, by the
//! process that opened it, and the start settled.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::*;

/// The file in the target's working directory that lets its agent's held
/// `session/load` go on.
const LOAD_GOES_ON: &str = "load-goes-on";

/// Two sessions, a caller and a target, whose processes went with a restart:
/// the next message to the target reopens it, and its agent holds that
/// `session/load` until [`Reopening::let_load_go`].
struct Reopening {
    server: TestServer,
    caller: String,
    target: String,
    target_dir: PathBuf,
    _home: tempfile::TempDir,
}

impl Reopening {
    async fn new() -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        let program = install_fake(home.path());
        let dirs = workdirs(home.path(), &["work-caller", "work-target"]);
        let server = TestServer::start_at(home.path(), None).await;
        configure(&server, &program).await;
        configure_env(&server, "held", &program, &format!("FAKE_AGENT_HOLD=session/load={LOAD_GOES_ON}")).await;
        let caller = start(&server, "fake", &dirs[0], "caller ready").await;
        let target = start(&server, "held", &dirs[1], "target ready").await;
        for id in [&caller, &target] {
            wait_for(&server, id, "the first turn", finished).await;
        }
        server.stop().await;
        let server = TestServer::start_at(home.path(), None).await;
        Self {
            server,
            caller,
            target,
            target_dir: dirs[1].clone(),
            _home: home,
        }
    }

    /// What the target's agent was sent of `method`, in order.
    fn target_calls(&self, method: &str) -> Vec<Value> {
        calls(&self.target_dir).into_iter().filter(|call| call["method"] == method).collect()
    }

    /// The bus sends to the target that were audited, newest first.
    fn audited_sends(&self) -> Vec<droppen_instance::db::AgentAuditEntry> {
        let db = droppen_instance::db::at(self.server.paths.instance_db());
        let target = format!("acp/{}", self.target);
        db.list_agent_audit(Some(&target), 20)
            .into_iter()
            .filter(|entry| entry.action == "send_message")
            .collect()
    }

    /// The model kept for the target, as a later reopen would run it.
    async fn kept_model(&self) -> Value {
        let prefs = self.server.get_json("/api/composer-prefs").await;
        prefs["sessions"][format!("acp/{}", self.target)]["model"].clone()
    }

    /// The target's prompts with `text` in them, in order.
    fn prompts_with(&self, text: &str) -> Vec<Value> {
        self.target_calls("session/prompt")
            .into_iter()
            .filter(|call| call["params"]["prompt"][0]["text"].as_str().unwrap_or_default().contains(text))
            .collect()
    }

    /// Wait for the target's agent to be reloading the session.
    async fn reloading(&self) {
        until("session/load", || !self.target_calls("session/load").is_empty()).await;
    }

    fn let_load_go(&self) {
        std::fs::write(self.target_dir.join(LOAD_GOES_ON), "").expect("let go");
    }

    /// The caller's `Authorization` header on the agent bus.
    async fn caller_bearer(&self) -> String {
        let secret = droppen_notify::notify::store::secret(&self.server.paths).await.expect("agent bus secret");
        let source = droppen_sessions::Source::parse("acp").expect("acp source");
        let token = droppen_drive::agents::mint_token_with_secret(&secret, self.server.paths.instance(), source, &self.caller);
        format!("Bearer {token}")
    }

    /// The target ran `text` once, in the process that reloaded the session,
    /// which reloaded it once; that process takes the next message too,
    /// without reloading it again.
    async fn delivered_once_by_the_reopening_process(&self, text: &str) {
        until("the message's turn", || self.prompts_with(text).len() == 1).await;
        wait_for(&self.server, &self.target, "the message's turn to end", finished).await;
        let loads = self.target_calls("session/load");
        assert_eq!(loads.len(), 1, "one reload: {loads:?}");
        let pid = &loads[0]["pid"];
        let ran = self.prompts_with(text);
        assert_eq!(ran.len(), 1, "delivered once: {ran:?}");
        assert_eq!(&ran[0]["pid"], pid, "by the process that reloaded the session");

        let (status, body) = self
            .server
            .json(
                "POST",
                &format!("/api/sessions/acp/{}/message", self.target),
                &json!({"text": "and the next"}),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        until("the next turn", || self.prompts_with("and the next").len() == 1).await;
        assert_eq!(&self.prompts_with("and the next")[0]["pid"], pid, "in the same process");
        assert_eq!(self.target_calls("session/load").len(), 1, "not reloaded again");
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

/// `POST path` with `body`, on a connection of its own that is left open:
/// the caller gives up on it ([`give_up`]).
async fn post_held(server: &TestServer, path: &str, headers: &[(&str, &str)], body: &Value) -> TcpStream {
    let body = serde_json::to_vec(body).expect("encode body");
    let addr = server.addr;
    let mut head = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(head.as_bytes()).await.expect("the request's head");
    stream.write_all(&body).await.expect("its body");
    stream
}

/// Give up on the request `stream` carries: close the client's side, and read
/// until the server closes its own. No answer comes: the server let the
/// request go, the session still reloading.
async fn give_up(mut stream: TcpStream) {
    stream.shutdown().await.expect("our side closed");
    let mut answer = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut answer))
        .await
        .expect("the server closes its side while the session still reloads");
    match read {
        Ok(_) => assert!(answer.is_empty(), "no answer: {}", String::from_utf8_lossy(&answer)),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset, "{error}"),
    }
}

/// A person's message, with no `clientMessageId`.
#[tokio::test]
async fn a_message_given_up_on_while_its_session_reopens_is_delivered_once_by_the_process_that_reopened_it() {
    let reopening = Reopening::new().await;
    let path = format!("/api/sessions/acp/{}/message", reopening.target);
    let body = json!({"text": "a message given up on", "model": "openrouter:vendor/big"});
    let request = post_held(&reopening.server, &path, &[], &body).await;
    reopening.reloading().await;
    give_up(request).await;

    reopening.let_load_go();
    reopening.delivered_once_by_the_reopening_process("a message given up on").await;
    let detail = reopening.server.get_json(&format!("/api/sessions/acp/{}", reopening.target)).await;
    let shown = texts(&detail).into_iter().filter(|item| item.2 == "a message given up on").count();
    assert_eq!(shown, 1, "in the transcript once: {detail:#}");
    assert_eq!(reopening.kept_model().await, "openrouter:vendor/big", "the model it ran on is kept");
    reopening.server.stop().await;
}

/// A cross-session send, with no `idempotencyKey`.
#[tokio::test]
async fn a_send_given_up_on_while_its_target_reopens_is_delivered_once_by_the_process_that_reopened_it() {
    let reopening = Reopening::new().await;
    let bearer = reopening.caller_bearer().await;
    let body = json!({"target": format!("acp/{}", reopening.target), "message": "a send given up on"});
    let request = post_held(&reopening.server, "/api/agents/send", &[("Authorization", &bearer)], &body).await;
    reopening.reloading().await;
    give_up(request).await;

    reopening.let_load_go();
    reopening.delivered_once_by_the_reopening_process("a send given up on").await;
    let audited = reopening.audited_sends();
    assert_eq!(audited.len(), 1, "audited once: {audited:?}");
    assert_eq!(audited[0].caller_ref, format!("acp/{}", reopening.caller));
    reopening.server.stop().await;
}

/// A cross-session send under an `idempotencyKey`, as the MCP client makes
/// every send, and as it is cut off when that client exits: made again under
/// its key, it is answered as the first and delivered nothing twice.
#[tokio::test]
async fn a_send_given_up_on_under_its_key_is_delivered_once_and_answered_again_as_the_first() {
    let reopening = Reopening::new().await;
    let bearer = reopening.caller_bearer().await;
    let body = json!({
        "target": format!("acp/{}", reopening.target),
        "message": "a keyed send given up on",
        "idempotencyKey": "send-once",
    });
    let request = post_held(&reopening.server, "/api/agents/send", &[("Authorization", &bearer)], &body).await;
    reopening.reloading().await;
    give_up(request).await;

    reopening.let_load_go();
    reopening.delivered_once_by_the_reopening_process("a keyed send given up on").await;
    assert_eq!(reopening.audited_sends().len(), 1, "audited once");
    let (status, again) = post_as_acp_agent(&reopening.server, &reopening.caller, "/api/agents/send", &body).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["duplicate"], true, "{again}");
    assert_eq!(reopening.prompts_with("a keyed send given up on").len(), 1, "nothing delivered twice");
    assert_eq!(
        again["qid"].as_str(),
        reopening.audited_sends()[0].request_id.as_deref(),
        "the first send's answer"
    );
    reopening.server.stop().await;
}

/// The file in a new session's working directory that holds its agent's
/// `session/new` while it is there. A probe of what the agent offers runs
/// elsewhere, and is not held.
const NEW_HELD: &str = "new-held";

/// A server with the stand-in as the agent `fake`, a caller session on it,
/// and as the agent `held-new`, which holds `session/new` while [`NEW_HELD`]
/// is in its working directory; and that directory, for the session to
/// start, with the file in it.
async fn starting() -> (tempfile::TempDir, TestServer, String, PathBuf) {
    let home = tempfile::tempdir().expect("tempdir");
    let program = install_fake(home.path());
    let dirs = workdirs(home.path(), &["work-caller", "work-new"]);
    let server = TestServer::start_at(home.path(), None).await;
    configure(&server, &program).await;
    configure_env(&server, "held-new", &program, &format!("FAKE_AGENT_HOLD_WHILE=session/new={NEW_HELD}")).await;
    let caller = start(&server, "fake", &dirs[0], "caller ready").await;
    wait_for(&server, &caller, "the caller's turn", finished).await;
    std::fs::write(dirs[1].join(NEW_HELD), "").expect("held");
    (home, server, caller, dirs[1].clone())
}

/// The start in `workdir` that was given up on: its agent's `session/new`
/// is let go, and its first message, `text`, runs once, in the process that
/// opened the session. That session is on record, and takes its next message
/// in the same process. Its id.
async fn started_all_the_same(server: &TestServer, workdir: &Path, text: &str) -> String {
    std::fs::remove_file(workdir.join(NEW_HELD)).expect("let go");
    let prompts = || -> Vec<Value> {
        calls(workdir)
            .into_iter()
            .filter(|call| call["method"] == "session/prompt")
            .filter(|call| call["params"]["prompt"][0]["text"].as_str().unwrap_or_default().contains(text))
            .collect()
    };
    until("the first message's turn", || prompts().len() == 1).await;
    let opened: Vec<Value> = calls(workdir).into_iter().filter(|call| call["method"] == "session/new").collect();
    assert_eq!(opened.len(), 1, "one session opened: {opened:?}");
    assert_eq!(prompts()[0]["pid"], opened[0]["pid"], "by the process that opened it");

    let list = server.get_json("/api/sessions?source=acp").await;
    let workdir = workdir.to_string_lossy();
    let on_record: Vec<&Value> = list["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .filter(|session| session["cwd"] == *workdir)
        .collect();
    assert_eq!(on_record.len(), 1, "the session is on record: {list:#}");
    let id = on_record[0]["id"].as_str().expect("its id").to_string();
    wait_for(server, &id, "the first turn to end", finished).await;
    let (status, body) = server
        .json("POST", &format!("/api/sessions/acp/{id}/message"), &json!({"text": "and the next"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let workdir = Path::new(workdir.as_ref());
    until("the next turn", || {
        calls(workdir).iter().any(|call| {
            call["method"] == "session/prompt" && call["params"]["prompt"][0]["text"].as_str().unwrap_or_default().contains("and the next")
        })
    })
    .await;
    let next = calls(workdir)
        .into_iter()
        .rev()
        .find(|call| call["method"] == "session/prompt")
        .expect("the next prompt");
    assert_eq!(next["pid"], opened[0]["pid"], "in the same process");
    let reopened = calls(workdir).into_iter().filter(|call| call["method"] == "session/load").count();
    assert_eq!(reopened, 0, "not reopened");
    id
}

/// A start from New Session, with no `clientMessageId`, and an attachment.
#[tokio::test]
async fn a_start_given_up_on_while_its_agent_opens_the_session_is_started_and_settled() {
    let (_home, server, _caller, workdir) = starting().await;
    let upload = server.paths.uploads_dir().join(uuid::Uuid::new_v4().to_string()).join("note.txt");
    std::fs::create_dir_all(upload.parent().expect("its directory")).expect("upload dir");
    std::fs::write(&upload, "a note").expect("upload");
    let body = json!({
        "source": "acp",
        "acpAgent": "held-new",
        "cwd": workdir,
        "text": "a start given up on",
        "files": [upload],
    });
    let request = post_held(&server, "/api/sessions/new", &[], &body).await;
    until("session/new", || calls(&workdir).iter().any(|call| call["method"] == "session/new")).await;
    give_up(request).await;

    started_all_the_same(&server, &workdir, "a start given up on").await;
    assert!(
        upload.parent().expect("its directory").join(".sent").exists(),
        "its attachment is marked sent, so the uploads sweep keeps it"
    );
    server.stop().await;
}

/// A start over the agent bus, with no `idempotencyKey`.
#[tokio::test]
async fn a_start_session_given_up_on_while_its_agent_opens_the_session_is_started_and_on_record_as_the_callers() {
    let (_home, server, caller, workdir) = starting().await;
    let secret = droppen_notify::notify::store::secret(&server.paths).await.expect("agent bus secret");
    let source = droppen_sessions::Source::parse("acp").expect("acp source");
    let token = droppen_drive::agents::mint_token_with_secret(&secret, server.paths.instance(), source, &caller);
    let bearer = format!("Bearer {token}");
    let body = json!({
        "source": "acp",
        "acpAgent": "held-new",
        "cwd": workdir,
        "initialPrompt": "a bus start given up on",
        "statusReceipts": false,
    });
    let request = post_held(&server, "/api/agents/sessions", &[("Authorization", &bearer)], &body).await;
    until("session/new", || calls(&workdir).iter().any(|call| call["method"] == "session/new")).await;
    give_up(request).await;

    let id = started_all_the_same(&server, &workdir, "a bus start given up on").await;
    let (status, listed) = server
        .request("GET", "/api/agents?createdBy=self", &[("Authorization", &bearer)], &[])
        .await;
    assert_eq!(status, 200, "{listed}");
    let listed: Value = serde_json::from_str(&listed).expect("json");
    let spawned = listed["agents"].as_array().expect("agents");
    assert_eq!(spawned.len(), 1, "{listed:#}");
    assert_eq!(spawned[0]["createdBy"], format!("acp/{caller}"), "{listed:#}");
    assert_eq!(spawned[0]["id"], id, "{listed:#}");
    server.stop().await;
}
