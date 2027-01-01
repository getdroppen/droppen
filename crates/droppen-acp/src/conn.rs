//! The JSON-RPC connection to one agent process: one message per line, both
//! ways, over the agent's stdio.
//!
//! One task reads everything the agent writes, in order, and turns it into an
//! [`Event`] on one channel — so a turn's last `session/update` is always read
//! before the answer that ends the turn:
//!
//! * `session/update` notifications become [`Event::Update`];
//! * the answer to each `session/prompt` becomes [`Event::Prompted`], under the
//!   id the prompt was sent with;
//! * the answers to the other requests go to whoever is awaiting them;
//! * requests the agent makes of this client go to [`super::client`], each on
//!   a task of its own, because `terminal/wait_for_exit` is answered only when
//!   the command ends;
//! * the end of the agent's output becomes [`Event::Closed`].
//!
//! Anything on stdout that is not a JSON object is skipped: it is a plugin
//! printing to the wrong stream, not the protocol.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::{
    CancelNotification, ClientCapabilities, CloseSessionRequest, ContentBlock, EnvVariable, Error as RpcError, ErrorCode, FileSystemCapabilities,
    Implementation, InitializeRequest, JsonRpcMessage, LoadSessionRequest, McpServer, McpServerStdio, NewSessionRequest, Notification,
    PromptRequest, Request, RequestId, SetSessionConfigOptionRequest, SetSessionModeRequest, AGENT_METHOD_NAMES,
};
use agent_client_protocol_schema::ProtocolVersion;
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot};

use crate::client::Client;
use crate::protocol::{available_model_ids, config_options, session_modes, ConfigOption, InitializeResponse, PromptCapabilities, PromptResponse, SessionModes, SessionNotification};
use crate::{absolute, Replay};
use droppen_provider::InjectError;

/// How long a write to the agent's stdin may block.
const WRITE_TIMEOUT: std::time::Duration = if cfg!(any(test, feature = "test-support")) {
    std::time::Duration::from_secs(5)
} else {
    std::time::Duration::from_secs(30)
};

/// Maximum concurrent agent-initiated JSON-RPC requests (`terminal/*`, `fs/*`,
/// `session/request_permission`) handled in parallel per connection.
const MAX_INFLIGHT_REQUESTS: usize = 64;

/// Bounded capacity of the agent-to-driver event queue; applies backpressure on
/// stdout reads when a driver falls behind instead of growing unboundedly.
const EVENT_CHANNEL_CAPACITY: usize = 4096;

/// The most of a reopened session's replay [`Conn::open`] keeps, for a
/// session whose own history is gone ([`Opened::replay`]); the rest is read
/// and let go.
const REPLAY_KEPT_MAX: usize = 4 * EVENT_CHANNEL_CAPACITY;

/// Something the agent said, in the order it said it.
#[allow(clippy::large_enum_variant)]
pub enum Event {
    /// A `session/update`.
    Update(SessionNotification),
    /// The answer to a `session/prompt`: how it ended, or the agent's error.
    Prompted {
        /// The prompt answered, as [`Conn::prompt`] named it.
        id: PromptId,
        /// The answer.
        result: Result<PromptResponse, String>,
    },
    /// The agent's output ended: it exited, or closed it.
    Closed,
}

/// The id one `session/prompt` was sent under, which its answer comes back
/// with: more than one can be in flight on a connection.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PromptId(String);

/// The agent's stdin, shared by the driver and the tasks answering its
/// requests; `None` once closed, which is how an agent is told to exit, or
/// once a write broke off, after which the agent would misread the next.
#[derive(Clone)]
struct Writer(Arc<tokio::sync::Mutex<Option<ChildStdin>>>);

/// Why a message did not reach the agent.
enum Unsent {
    /// It will not encode (a path that is not UTF-8).
    Unencodable,
    /// The input is closed, or the write failed.
    Closed,
    /// The write did not finish within [`WRITE_TIMEOUT`]: the agent is there,
    /// and has stopped reading. It can still be written to if it was sent no
    /// part of the message.
    Unread,
}

impl From<Unsent> for InjectError {
    fn from(unsent: Unsent) -> InjectError {
        InjectError::message(match unsent {
            Unsent::Unencodable => "a message to the agent would not encode".to_string(),
            Unsent::Closed => "the agent closed its input".to_string(),
            Unsent::Unread => format!("the agent did not read its input within {}s", WRITE_TIMEOUT.as_secs()),
        })
    }
}

impl Writer {
    /// Write one message. A message is a line, so one that broke off part way
    /// would run into the next and spoil both: the input is closed instead.
    async fn send(&self, message: &impl Serialize) -> Result<(), Unsent> {
        let mut line = serde_json::to_string(message).map_err(|_| Unsent::Unencodable)?;
        line.push('\n');
        let mut stdin = self.0.lock().await;
        let pipe = stdin.as_mut().ok_or(Unsent::Closed)?;
        let mut written = 0;
        let sent = tokio::time::timeout(WRITE_TIMEOUT, async {
            while written < line.len() {
                match pipe.write(&line.as_bytes()[written..]).await? {
                    0 => return Err(std::io::ErrorKind::WriteZero.into()),
                    count => written += count,
                }
            }
            pipe.flush().await
        })
        .await;
        let (unsent, usable) = match sent {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(_)) => (Unsent::Closed, false),
            Err(_) => (Unsent::Unread, written == 0),
        };
        if !usable {
            *stdin = None;
        }
        Err(unsent)
    }

    async fn close(&self) {
        drop(self.0.lock().await.take());
    }
}

/// Requests awaiting an answer, by id, and the `session/prompt`s whose answers
/// are [`Event`]s rather than replies.
#[derive(Default)]
struct Pending {
    /// The answer to each: its result, or the error object the agent sent.
    replies: HashMap<String, oneshot::Sender<Result<Value, Value>>>,
    prompts: HashSet<PromptId>,
}

/// A session [`Conn::open`] created or reopened.
pub struct Opened {
    /// Its id.
    pub id: String,
    /// The history the agent replayed while reopening it.
    pub replay: Replay,
    /// Its configuration options as they stand.
    pub options: Vec<ConfigOption>,
    /// Legacy `models.availableModels[].modelId` entries, when the agent reports
    /// them alongside `configOptions` (used to infer per-model effort ladders).
    pub available_models: Vec<String>,
    /// Legacy top-level `modes` block, when the agent reports one.
    pub modes: Option<SessionModes>,
    /// The extra MCP servers it was opened without, because the agent would
    /// not open it with them.
    pub dropped: Vec<String>,
    /// What keeps the extra MCP servers' tokens good, for the process to hold
    /// ([`droppen_provider::McpLease`]); the caller fills it in.
    pub lease: Option<std::sync::Arc<dyn droppen_provider::McpLease>>,
}

/// One agent's connection.
pub struct Conn {
    writer: Writer,
    pending: Arc<Mutex<Pending>>,
    next: AtomicU64,
    /// The agent can close a session (`session/close`).
    can_close: bool,
    /// Multimodal prompt capabilities advertised by the agent in `initialize`.
    prompt_capabilities: PromptCapabilities,
    /// The version the agent says it is in `initialize`.
    agent_version: Option<String>,
    /// What the agent says; see [`Event`].
    pub events: mpsc::Receiver<Event>,
    /// Background stdout reader task; aborted when the connection is dropped.
    reader: tokio::task::JoinHandle<()>,
    /// Whether [`Conn::open`] keeps what a reopened session replays; see
    /// [`Conn::keep_replay`].
    keep_replay: bool,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// A line the agent wrote that is a JSON-RPC message.
fn parse(line: &str) -> Option<Map<String, Value>> {
    if !line.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str(line).ok()
}

/// The message an error answer carries.
fn error_text(error: &Value) -> String {
    error["message"].as_str().map(str::to_owned).unwrap_or_else(|| error.to_string())
}

/// What the answer to a `method` request says: its result, the agent's error
/// under the method's name, or that the agent exited before it answered.
fn answered(method: &str, answer: Result<Result<Value, Value>, oneshot::error::RecvError>) -> Result<Value, InjectError> {
    match answer {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(error)) => Err(InjectError::message(format!("{method} failed: {}", error_text(&error)))),
        Err(_) => Err(InjectError::message("the agent exited")),
    }
}

impl Conn {
    /// Connect to the agent behind these pipes.
    pub async fn start(stdin: ChildStdin, stdout: ChildStdout, client: Arc<Client>) -> Result<Conn, InjectError> {
        let writer = Writer(Arc::new(tokio::sync::Mutex::new(Some(stdin))));
        let pending = Arc::new(Mutex::new(Pending::default()));
        let (events_tx, events) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let reader = tokio::spawn(read(stdout, writer.clone(), pending.clone(), events_tx, client));
        Ok(Conn {
            writer,
            pending,
            next: AtomicU64::new(0),
            can_close: false,
            prompt_capabilities: PromptCapabilities::default(),
            agent_version: None,
            events,
            reader,
            keep_replay: true,
        })
    }

    /// Whether [`Conn::open`] keeps what a reopened session replays
    /// ([`Opened::replay`]), up to [`REPLAY_KEPT_MAX`] updates. It does unless
    /// told not to. A caller that has the session's history already has no use
    /// for it, and a long one is then read and let go update by update rather
    /// than held only to be thrown away.
    pub fn keep_replay(&mut self, keep: bool) {
        self.keep_replay = keep;
    }

    fn next_id(&self) -> String {
        format!("droppen-{}", self.next.fetch_add(1, Ordering::Relaxed) + 1)
    }

    /// Send a request and wait for its answer.
    async fn call(&self, method: &str, params: impl Serialize) -> Result<Value, InjectError> {
        let answer = self.request(method, params).await?;
        answered(method, answer.await)
    }

    /// Send a request; what its answer arrives on ([`answered`] reads it).
    async fn request(&self, method: &str, params: impl Serialize) -> Result<oneshot::Receiver<Result<Value, Value>>, InjectError> {
        let id = self.next_id();
        let (reply, answer) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replies
            .insert(id.clone(), reply);
        let request = Request {
            id: RequestId::Str(id.clone()),
            method: method.into(),
            params: Some(params),
        };
        if let Err(unsent) = self.writer.send(&JsonRpcMessage::wrap(request)).await {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .replies
                .remove(&id);
            return Err(unsent.into());
        }
        Ok(answer)
    }

    /// Say who this client is and what it can do; the agent's answer.
    pub async fn initialize(&mut self) -> Result<Value, InjectError> {
        let init = self
            .call(
                AGENT_METHOD_NAMES.initialize,
                InitializeRequest::new(ProtocolVersion::V1)
                    .client_capabilities(
                        ClientCapabilities::new()
                            .fs(FileSystemCapabilities::new().read_text_file(true).write_text_file(true))
                            .terminal(true),
                    )
                    .client_info(Implementation::new("droppen", droppen_http::PACKAGE_VERSION).title("Droppen")),
            )
            .await?;
        self.can_close = init["agentCapabilities"]["sessionCapabilities"]["close"].is_object();
        let said = InitializeResponse::read(&init);
        self.prompt_capabilities = said.agent_capabilities.prompt_capabilities;
        self.agent_version = said.agent_info.and_then(|info| info.version);
        Ok(init)
    }

    /// The multimodal prompt capabilities advertised by this agent during `initialize`.
    pub fn prompt_capabilities(&self) -> PromptCapabilities {
        self.prompt_capabilities.clone()
    }

    /// The version this agent said it is during `initialize`, if it said.
    pub fn agent_version(&self) -> Option<&str> {
        self.agent_version.as_deref()
    }

    /// Initialize, then create or reopen the session, attaching the host's MCP
    /// servers and `extra`, the instance's own. An agent that will not open the
    /// session with `extra` is asked again, at most twice, so a failing extra
    /// server never costs the session; [`Opened::dropped`] says which it runs
    /// without. A refusal that names some of them (quoted, or as
    /// `MCP server <id>`) leaves those out, then all; any other is tried again
    /// as it was once, then without any. A try with `extra` has
    /// `try_timeout`; one that runs out of it is [`OPEN_TIMED_OUT`], and no
    /// other is made on this connection: the agent may still be on it, and
    /// its process is the caller's to replace.
    pub async fn open(
        &mut self,
        id: Option<&str>,
        workdir: &Path,
        mcp_servers: Vec<droppen_provider::StdioMcpServer>,
        extra: Vec<droppen_provider::StdioMcpServer>,
        try_timeout: std::time::Duration,
    ) -> Result<Opened, InjectError> {
        let init = self.initialize().await?;
        let mut attempt = extra;
        let mut dropped: Vec<String> = Vec::new();
        let mut tries = 0;
        loop {
            tries += 1;
            let mut all = mcp_servers.clone();
            all.extend(attempt.iter().cloned());
            let opening = self.open_with(&init, id, workdir, all);
            let error = if attempt.is_empty() {
                match opening.await {
                    Ok(mut opened) => {
                        opened.dropped = dropped;
                        return Ok(opened);
                    }
                    Err(error) => return Err(error),
                }
            } else {
                match tokio::time::timeout(try_timeout, opening).await {
                    Ok(Ok(mut opened)) => {
                        opened.dropped = dropped;
                        return Ok(opened);
                    }
                    Ok(Err(error)) => error,
                    Err(_) => return Err(InjectError::message(OPEN_TIMED_OUT)),
                }
            };
            // What a failed reload replayed is not this session's history
            // twice. Nothing but updates comes before a session is open, and
            // the end of the agent, which ends this too.
            while let Ok(event) = self.events.try_recv() {
                if matches!(event, Event::Closed) {
                    return Err(error);
                }
            }
            let said = agent_said(&error.to_string());
            let named = |server: &droppen_provider::StdioMcpServer| names_server(&said, &server.name);
            let keep: Vec<droppen_provider::StdioMcpServer> = if tries == 1 && attempt.iter().any(named) {
                attempt.iter().filter(|server| !named(server)).cloned().collect()
            } else if tries == 1 {
                // Not about the servers: once more as it was, then without.
                tracing::warn!("acp: the agent would not open the session; trying once more");
                continue;
            } else {
                Vec::new()
            };
            let left_out: Vec<String> = attempt
                .iter()
                .filter(|server| !keep.iter().any(|kept| kept.name == server.name))
                .map(|server| server.name.clone())
                .collect();
            tracing::warn!(servers = %left_out.join(","), "acp: the agent would not open the session with these extra MCP servers; trying without them");
            dropped.extend(left_out);
            attempt = keep;
        }
    }

    /// Create or reopen the session with exactly `mcp_servers`.
    async fn open_with(
        &mut self,
        init: &Value,
        id: Option<&str>,
        workdir: &Path,
        mcp_servers: Vec<droppen_provider::StdioMcpServer>,
    ) -> Result<Opened, InjectError> {
        let cwd = absolute(workdir);
        let wire_mcp: Vec<McpServer> = mcp_servers
            .into_iter()
            .map(|server| {
                let env: Vec<EnvVariable> = server
                    .env
                    .into_iter()
                    .map(|(name, value)| EnvVariable::new(name, value))
                    .collect();
                McpServer::Stdio(McpServerStdio::new(server.name, server.command).args(server.args).env(env))
            })
            .collect();
        match id {
            None => {
                let created = self
                    .call(AGENT_METHOD_NAMES.session_new, NewSessionRequest::new(cwd).mcp_servers(wire_mcp))
                    .await?;
                let id = created["sessionId"]
                    .as_str()
                    .filter(|id| crate::transcript::valid_id(id))
                    .ok_or_else(|| InjectError::message("the agent returned no usable session id"))?;
                Ok(Opened {
                    id: id.to_string(),
                    replay: Vec::new(),
                    options: config_options(&created),
                    available_models: available_model_ids(&created),
                    modes: session_modes(&created),
                    dropped: Vec::new(),
                    lease: None,
                })
            }
            Some(id) => {
                if init["agentCapabilities"]["loadSession"].as_bool() != Some(true) {
                    return Err(InjectError::message(CANNOT_REOPEN));
                }
                let method = AGENT_METHOD_NAMES.session_load;
                let mut answer = self
                    .request(method, LoadSessionRequest::new(id.to_owned(), cwd).mcp_servers(wire_mcp))
                    .await?;
                // The agent replays the whole history before it answers, and
                // the one reader puts every update on the channel ahead of
                // the answer. They are taken off as they come: left there, a
                // history longer than the channel holds would stop the reader
                // short of the answer it is waited on for.
                //
                // The answer is looked at first. The reader gives up on every
                // request before it says the agent is gone, so when the agent
                // exits the answer says so first, and the end of the agent
                // stays on the channel for whoever reads next.
                let keep = self.keep_replay;
                let mut replayed = Vec::new();
                let mut let_go = 0usize;
                let mut take = |update| {
                    if keep && replayed.len() < REPLAY_KEPT_MAX {
                        replayed.push(update);
                    } else {
                        let_go += 1;
                    }
                };
                let loaded = loop {
                    tokio::select! {
                        biased;
                        said = &mut answer => break match said {
                            Ok(Err(error)) if no_such_session(&error) => {
                                return Err(InjectError::message(format!("{NO_SUCH_SESSION}: {}", error_text(&error))))
                            }
                            said => answered(method, said)?,
                        },
                        event = self.events.recv() => match event {
                            Some(Event::Update(notification)) if notification.session_id == id => take(notification.update),
                            Some(Event::Closed) | None => return Err(InjectError::message("the agent exited")),
                            Some(_) => {}
                        },
                    }
                };
                // Every update the replay sent was read before the answer
                // that ended it, so the rest is on the channel already.
                while let Ok(event) = self.events.try_recv() {
                    match event {
                        Event::Update(notification) if notification.session_id == id => take(notification.update),
                        Event::Closed => return Err(InjectError::message("the agent exited")),
                        _ => {}
                    }
                }
                if keep && let_go > 0 {
                    tracing::warn!(
                        session = %id,
                        kept = replayed.len(),
                        let_go,
                        "acp: the reopened session replayed more than is kept of it; the rest is not in its transcript"
                    );
                }
                Ok(Opened {
                    id: id.to_string(),
                    replay: replayed,
                    options: config_options(&loaded),
                    available_models: available_model_ids(&loaded),
                    modes: session_modes(&loaded),
                    dropped: Vec::new(),
                    lease: None,
                })
            }
        }
    }

    /// Set one configuration option; the session's options as they now stand.
    pub async fn set_config_option(&self, id: &str, config_id: &str, value: &str) -> Result<Vec<ConfigOption>, InjectError> {
        let answer = self
            .call(
                AGENT_METHOD_NAMES.session_set_config_option,
                SetSessionConfigOptionRequest::new(id.to_owned(), config_id.to_owned(), value),
            )
            .await?;
        Ok(config_options(&answer))
    }

    /// Set the session's mode via the legacy `session/set_mode` method.
    pub async fn set_mode(&self, id: &str, mode_id: &str) -> Result<(), InjectError> {
        self.call(
            AGENT_METHOD_NAMES.session_set_mode,
            SetSessionModeRequest::new(id.to_owned(), mode_id.to_owned()),
        )
        .await?;
        Ok(())
    }

    /// Forget a session, where the agent can: what a probe opened only to read
    /// its options is not a conversation anybody should find later.
    pub async fn close_session(&self, id: &str) {
        if self.can_close
            && self
                .call(AGENT_METHOD_NAMES.session_close, CloseSessionRequest::new(id.to_owned()))
                .await
                .is_err()
        {
            // Not what it said: the agent's own words are not logged.
            tracing::debug!("the agent did not close a probe session");
        }
    }

    /// Send a prompt. Its answer arrives as [`Event::Prompted`] under the id
    /// returned, after the updates the agent sent before it. One that was not
    /// sent is not waited for.
    pub async fn prompt(&self, id: &str, content: Vec<ContentBlock>) -> Result<PromptId, InjectError> {
        let sent = PromptId(self.next_id());
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prompts
            .insert(sent.clone());
        let prompt = Request {
            id: RequestId::Str(sent.0.clone()),
            method: AGENT_METHOD_NAMES.session_prompt.into(),
            params: Some(PromptRequest::new(id.to_owned(), content)),
        };
        if let Err(unsent) = self.writer.send(&JsonRpcMessage::wrap(prompt)).await {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .prompts
                .remove(&sent);
            return Err(unsent.into());
        }
        Ok(sent)
    }

    /// Ask the agent to end the turn in flight.
    pub async fn cancel(&self, id: &str) -> Result<(), InjectError> {
        let cancel = Notification {
            method: AGENT_METHOD_NAMES.session_cancel.into(),
            params: Some(CancelNotification::new(id.to_owned())),
        };
        Ok(self.writer.send(&JsonRpcMessage::wrap(cancel)).await?)
    }

    /// Whether the agent can still be sent anything: not once its stdin was
    /// closed, or a write to it broke off part way.
    pub async fn takes_input(&self) -> bool {
        self.writer.0.lock().await.is_some()
    }

    /// Close the agent's stdin: how an ACP agent over stdio is told to exit.
    pub async fn close(&mut self) {
        self.writer.close().await;
    }
}

/// The longest line read from an agent: far more than a message carries — a
/// whole file the agent writes through the client is one line — and a bound on
/// what a program that is not speaking ACP can make this server hold.
const MAX_LINE: usize = 64 * 1024 * 1024;
/// What the line buffer keeps between lines: one long line is not held on to.
const KEEP_LINE: usize = 64 * 1024;

/// The agent's stdout, a line at a time, none longer than `max`.
struct Lines<R> {
    reader: BufReader<R>,
    max: usize,
    line: Vec<u8>,
}

impl<R: tokio::io::AsyncRead + Unpin> Lines<R> {
    fn new(output: R, max: usize) -> Self {
        Self {
            reader: BufReader::new(output),
            max,
            line: Vec::new(),
        }
    }

    /// The next line, without its line ending; `None` at the end of the
    /// output. A line longer than `max` ends it too: nothing after it can be
    /// trusted to be in step, and holding it would be unbounded. A line that is
    /// not UTF-8 is skipped, as anything else that is not the protocol is.
    async fn next(&mut self) -> Option<String> {
        loop {
            self.line.clear();
            self.line.shrink_to(KEEP_LINE);
            let read = (&mut self.reader)
                .take(self.max as u64 + 1)
                .read_until(b'\n', &mut self.line)
                .await
                .ok()?;
            if read == 0 {
                return None;
            }
            if self.line.len() > self.max && !self.line.ends_with(b"\n") {
                tracing::warn!("an ACP agent wrote a line longer than {} bytes; reading no more of it", self.max);
                return None;
            }
            let end = self.line.strip_suffix(b"\n").unwrap_or(&self.line);
            let end = end.strip_suffix(b"\r").unwrap_or(end);
            if let Ok(line) = std::str::from_utf8(end) {
                return Some(line.to_string());
            }
        }
    }
}

/// An answer to one of the agent's own requests, under the id it came with.
/// Not the crate's `Response`: its id takes neither a fraction nor an
/// integer past `i64`, and JSON-RPC allows both.
#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Result { id: Value, result: Value },
    Error { id: Value, error: RpcError },
}

/// Read everything the agent writes; see the module note.
async fn read(stdout: ChildStdout, writer: Writer, pending: Arc<Mutex<Pending>>, events: mpsc::Sender<Event>, client: Arc<Client>) {
    let mut lines = Lines::new(stdout, MAX_LINE);
    let inflight = Arc::new(tokio::sync::Semaphore::new(MAX_INFLIGHT_REQUESTS));
    while let Some(line) = lines.next().await {
        let Some(message) = parse(&line) else { continue };
        match (message.get("method").and_then(Value::as_str), message.get("id")) {
            // A request this client is to answer.
            (Some(method), Some(id)) => {
                let (method, id, params) = (method.to_string(), id.clone(), message.get("params").cloned().unwrap_or(Value::Null));
                let (client, writer) = (client.clone(), writer.clone());
                let Ok(permit) = inflight.clone().try_acquire_owned() else {
                    tracing::warn!(%method, limit = MAX_INFLIGHT_REQUESTS, "rejecting ACP client request: concurrency limit reached");
                    let reply = Reply::Error {
                        id: if matches!(id, Value::String(_) | Value::Number(_) | Value::Null) {
                            id
                        } else {
                            Value::Null
                        },
                        error: RpcError::new(-32000, "too many concurrent client requests"),
                    };
                    let _ = writer.send(&JsonRpcMessage::wrap(reply)).await;
                    continue;
                };
                tokio::spawn(async move {
                    let _permit = permit;
                    // JSON-RPC allows a string, a number or null as an id. A
                    // request with any other is not run, and is answered as an
                    // invalid request.
                    let reply = if matches!(id, Value::String(_) | Value::Number(_) | Value::Null) {
                        match client.handle(&method, params).await {
                            Ok(result) => Reply::Result { id, result },
                            Err(error) => Reply::Error {
                                id,
                                error: RpcError::new(error.code, error.message),
                            },
                        }
                    } else {
                        Reply::Error {
                            id: Value::Null,
                            error: RpcError::invalid_request(),
                        }
                    };
                    let _ = writer.send(&JsonRpcMessage::wrap(reply)).await;
                });
            }
            (Some("session/update"), None) => match serde_json::from_value(message.get("params").cloned().unwrap_or(Value::Null)) {
                Ok(notification) => {
                    if events.send(Event::Update(notification)).await.is_err() {
                        break;
                    }
                }
                // Where it failed, not the message: serde quotes the values it saw.
                Err(error) => tracing::debug!(
                    category = ?error.classify(),
                    column = error.column(),
                    "skipping a session/update this build cannot read"
                ),
            },
            (Some(_), None) => {}
            // An answer to one of this client's requests.
            (None, Some(id)) => {
                let id = PromptId(id.as_str().map(str::to_owned).unwrap_or_else(|| id.to_string()));
                let outcome = match (message.get("error"), message.get("result")) {
                    (Some(error), _) => Err(error.clone()),
                    (None, result) => Ok(result.cloned().unwrap_or(Value::Null)),
                };
                let (prompted, reply) = {
                    let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
                    if pending.prompts.remove(&id) {
                        let result = outcome
                            .map_err(|error| error_text(&error))
                            .and_then(|result| serde_json::from_value(result).map_err(|error| error.to_string()));
                        (Some(Event::Prompted { id, result }), None)
                    } else {
                        (None, pending.replies.remove(&id.0).map(|tx| (tx, outcome)))
                    }
                };
                if let Some(prompted) = prompted {
                    if events.send(prompted).await.is_err() {
                        break;
                    }
                } else if let Some((reply, outcome)) = reply {
                    let _ = reply.send(outcome);
                }
            }
            (None, None) => {}
        }
    }
    // Whatever was still waiting will not be answered now.
    {
        let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.replies.clear();
        pending.prompts.clear();
    }
    let _ = events.send(Event::Closed).await;
}


/// What [`Conn::open`] says of a try with the extra MCP servers that ran out
/// of time.
pub const OPEN_TIMED_OUT: &str = "the agent did not open the session in time with its extra MCP servers";

/// Whether `error` is [`OPEN_TIMED_OUT`].
pub fn timed_out(error: &InjectError) -> bool {
    error.to_string() == OPEN_TIMED_OUT
}

/// What [`Conn::open`] says of an agent that does not reopen sessions at all.
const CANNOT_REOPEN: &str = "this agent cannot reopen a session";

/// What [`Conn::open`] says of an agent that answers it has no session of the
/// id it was to reopen ([`no_such_session`]), before the agent's own words.
const NO_SUCH_SESSION: &str = "the agent has no such session";

/// Whether an error answer to `session/load` says the agent has no session of
/// that id. ACP's resource-not-found code says so, and is what Antigravity
/// answers an unknown id with; an agent that answers with another code says so
/// in as many words: the session, conversation or trajectory, then that it is
/// not found or does not exist (one word, the id, may come between), or that
/// there is no such one or it is unknown.
///
/// Every other error is not that answer: the agent failed to load a session
/// it may well have (an internal error, a busy store, an expired login, a
/// limit), and the next try may reach it.
fn no_such_session(error: &Value) -> bool {
    let code = error["code"].as_i64().and_then(|code| i32::try_from(code).ok()).map(ErrorCode::from);
    if code == Some(ErrorCode::ResourceNotFound) {
        return true;
    }
    let message = error_text(error).to_lowercase();
    let words: Vec<&str> = message
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\''))
        .collect();
    (0..words.len()).any(|at| match &words[at..] {
        ["no", "such", what, ..] | ["unknown", what, ..] => names_a_session(what),
        [what, rest @ ..] if names_a_session(what) => [rest, rest.get(1..).unwrap_or_default()].into_iter().any(not_there),
        _ => false,
    })
}

/// Whether `word` is what an agent calls a session it was asked to reopen.
fn names_a_session(word: &str) -> bool {
    matches!(word, "session" | "conversation" | "trajectory")
}

/// Whether `words` start by saying the thing before them is not there.
fn not_there(words: &[&str]) -> bool {
    matches!(
        words,
        ["not", "found", ..] | ["was", "not", "found", ..] | ["does", "not", "exist", ..] | ["doesn't", "exist", ..]
    )
}

/// Whether a failed reopen is the agent's own answer that it will not reopen
/// the session: it has no session of that id ([`no_such_session`]), or cannot
/// reopen sessions at all. Asking a new process again gets the same answer.
///
/// Anything else is not that answer: another error the agent answered
/// `session/load` with, a try that ran out of time, an agent that exited or
/// stopped reading its input. The session may well be there, only not
/// reached this time.
///
/// Read off the first line, as [`Conn::open`] words the failure and
/// [`crate::launch::StartedAcp::fail`] passes it on (`cannot start <agent>:
/// <reason>`): what comes after it is the agent's own stderr, which can say
/// anything.
pub fn refused_reopen(error: &InjectError) -> bool {
    let said = error.to_string();
    let first = said.lines().next().unwrap_or_default();
    let reason = first
        .split_once(": ")
        .filter(|(lead, _)| lead.starts_with("cannot start "))
        .map_or(first, |(_, reason)| reason);
    reason.starts_with(NO_SUCH_SESSION) || reason == CANNOT_REOPEN
}

/// What the agent itself said in a refusal: the message, without the
/// `"session/new failed: "` or `"session/load failed: "` this client put in
/// front of it, and nothing else taken off.
fn agent_said(error: &str) -> String {
    [AGENT_METHOD_NAMES.session_new, AGENT_METHOD_NAMES.session_load]
        .iter()
        .find_map(|method| error.strip_prefix(&format!("{method} failed: ")))
        .unwrap_or(error)
        .to_string()
}

/// Whether what the agent said names the server `name` as one: in quotes
/// (`"name"`, `'name'`, `` `name` ``), or as "server name" ("MCP server
/// name"), "server" and the name words of their own. A word that only
/// happens to be the same, or a mention of MCP in passing, does not.
fn names_server(said: &str, name: &str) -> bool {
    let quoted = ['"', '\'', '`'].iter().any(|quote| said.contains(&format!("{quote}{name}{quote}")));
    let lower = said.to_ascii_lowercase();
    let marked = lower.match_indices("server ").any(|(at, mark)| {
        let rest = &said[at + mark.len()..];
        !said[..at].chars().next_back().is_some_and(char::is_alphanumeric)
            && rest.starts_with(name)
            && !rest[name.len()..].chars().next().is_some_and(part_of_id)
    });
    quoted || marked
}

/// Whether `c` can be part of a server id.
fn part_of_id(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_json_objects_reach_the_protocol() {
        assert!(parse(r#"{"jsonrpc":"2.0","method":"x"}"#).is_some());
        assert!(parse(r#"  {"jsonrpc":"2.0","id":1,"result":{}}"#).is_some());
        assert!(parse("Loading plugins...").is_none());
        assert!(parse("[1, 2]").is_none());
        assert!(parse("{not json").is_none());
    }

    #[tokio::test]
    async fn a_line_too_long_ends_the_output_and_one_that_is_not_text_is_skipped() {
        let output: &[u8] = b"one\r\n\xff\xfe\ntwo\nlast";
        let mut lines = Lines::new(output, 8);
        assert_eq!(lines.next().await.as_deref(), Some("one"));
        assert_eq!(lines.next().await.as_deref(), Some("two"), "not UTF-8: skipped");
        assert_eq!(lines.next().await.as_deref(), Some("last"), "the end of the output ends a line");
        assert_eq!(lines.next().await, None);

        let output: &[u8] = b"12345678\n123456789\nafter\n";
        let mut lines = Lines::new(output, 8);
        assert_eq!(lines.next().await.as_deref(), Some("12345678"), "at the bound: kept");
        assert_eq!(lines.next().await, None, "past it: the end");
    }

    /// A write to an agent that has exited, or whose input this side closed,
    /// says the input is closed: not that the agent stopped reading, which is
    /// what a write that runs out of time says.
    #[tokio::test]
    async fn a_write_to_an_agent_that_is_gone_says_its_input_is_closed() {
        let mut child = tokio::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("spawn");
        let stdin = child.stdin.take().expect("its input");
        let write_end = {
            use std::os::fd::AsRawFd;
            stdin.as_raw_fd()
        };
        child.wait().await.expect("exited");
        read_end_gone(write_end).await;
        let writer = Writer(Arc::new(tokio::sync::Mutex::new(Some(stdin))));
        let said = |unsent: Unsent| InjectError::from(unsent).to_string();
        let closed = Err("the agent closed its input".to_string());
        assert_eq!(writer.send(&"hello").await.map_err(said), closed, "nobody reads the pipe");
        assert!(writer.0.lock().await.is_none(), "a write that failed is the last");
        writer.close().await;
        assert_eq!(writer.send(&"hello").await.map_err(said), closed, "this side closed it");
    }

    /// Wait until the pipe whose write end is `fd` has no holder but this
    /// side's.
    ///
    /// `child.wait()` says the agent is gone, and with it the read end its
    /// stdin was — but not that every copy of that read end is gone. A child
    /// forked by another test of this binary while this one spawns inherits
    /// this process's descriptors, and a close-on-exec descriptor survives the
    /// fork until that child execs. While such a copy lives the pipe still
    /// has a reader, and a write lands in its buffer and says it was sent.
    /// The copies are visible in `/proc`; on a platform without it they are
    /// not, and the write is taken as it comes.
    async fn read_end_gone(fd: std::os::fd::RawFd) {
        #[cfg(target_os = "linux")]
        {
            let pipe = std::fs::read_link(format!("/proc/self/fd/{fd}")).expect("the write end's pipe");
            let me = std::process::id();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while let Some((pid, comm)) = holder_of(&pipe, me, fd) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for the agent's input to have no reader: {pid} (`{comm}`) holds it"
                );
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = fd;
    }

    /// A process other than this one, or a descriptor other than `own`, that
    /// holds a copy of the pipe `pipe`: its pid and the name it runs under.
    #[cfg(target_os = "linux")]
    fn holder_of(pipe: &Path, me: u32, own: std::os::fd::RawFd) -> Option<(u32, String)> {
        for entry in std::fs::read_dir("/proc").ok()?.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
            let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else { continue };
            for fd in fds.flatten() {
                if pid == me && fd.file_name().to_string_lossy().parse::<std::os::fd::RawFd>() == Ok(own) {
                    continue;
                }
                if std::fs::read_link(fd.path()).is_ok_and(|target| target == pipe) {
                    let comm = std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
                    return Some((pid, comm.trim().to_owned()));
                }
            }
        }
        None
    }

    #[test]
    fn a_refusal_names_a_server_only_quoted_or_marked_and_as_a_word_of_its_own() {
        let said = agent_said("session/new failed: MCP server example-broken failed to start (example-memory-two is fine)");
        assert!(names_server(&said, "example-broken"), "marked");
        assert!(!names_server(&said, "example-memory"), "part of a longer id");
        assert!(!names_server(&said, "example-memory-two"), "mentioned, not marked");
        assert!(!names_server(&said, "broken"));
        assert!(names_server("\"example-broken\": initialize failed", "example-broken"), "quoted");
        assert!(names_server("cannot start `example-git`", "example-git"));
        // r2 N5: MCP mentioned in passing, and this client's own prefix
        // inside what the agent said, name nothing.
        let said = agent_said("session/new failed: rate limited (see https://example.test/docs/mcp-limits)");
        assert!(!names_server(&said, "mcp-limits") && !names_server(&said, "example-memory"));
        let said = agent_said("session/load failed: session/load failed: mcp init");
        assert_eq!(said, "session/load failed: mcp init", "only the prefix this client added");
        assert!(!names_server(&said, "session") && !names_server(&said, "load"));
        // r3 L-d (S12): what does not start with that prefix is all the
        // agent's, a server it names before a "failed: " of its own included.
        let said = agent_said("server example-a failed: to start");
        assert_eq!(said, "server example-a failed: to start");
        assert!(names_server(&said, "example-a"));
        // r3 L-b: "server" as a word of its own, not the end of another.
        assert!(!names_server("the observer memory is full", "memory"));
        assert!(!names_server("webserver example-a is down", "example-a"));
        assert!(names_server("mcp-server example-a is down", "example-a"));
        assert!(names_server("Server example-a is down", "example-a"), "at the start");
    }
}

#[cfg(test)]
mod load_tests;
#[cfg(test)]
mod prompt_tests;
