//! One Antigravity (`agy`) session driver: manages the `agy acp` child
//! process, message queue, tool permissions, Turbo mode, transcript recording,
//! rate-limit detection, hold queue, and automatic / ahead-of-limit account
//! rotation.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use agent_client_protocol_schema::v1::{
    ContentBlock as WireContentBlock, RequestPermissionOutcome, SelectedPermissionOutcome, TextContent,
};
use droppen_accounts::rest::{self, Observation};
use droppen_accounts::rotation::{self, AheadGuards, AheadPlan, Decision, Plan};
use droppen_accounts::store::AccountProvider;
use droppen_acp::client::{Client, IncomingPermission};
use droppen_acp::conn::{Conn, Event};
use droppen_acp::protocol::{category, option_for, ConfigOption, PermissionOptionKindWire, SessionModes};
use droppen_acp::transcript::{recent_handoff_context, Record, Translator};
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Nullable;
use droppen_provider::models::TURBO_PERMISSION;
use droppen_provider::permissions::{self, PermissionSpec};
use droppen_provider::{
    InjectError, PermissionOutcome, PermissionReply, Phase, Placement, QueueOutcome, ResidentState, RunHost, Sent,
};
use droppen_sessions::account::{AccountRef, LimitClass, RotationOutcome, RotationTrigger};
use droppen_sessions::delivery::{PermissionOption, PermissionOptionKind, PermissionState};
use droppen_sessions::{Injection, InjectionRunState, Source, TurboLive};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot};

use crate::limits::classify_agy_error;
use crate::login::agy_model_family;
use crate::{launch_agy, AgyLaunchSpec};

const STDERR_TAIL: usize = 4 * 1024;
const CONFIG_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(5) } else { Duration::from_secs(60) };
const TURBO_FLAG: &str = "--dangerously-skip-permissions";
const TURBO_MODE: &str = "auto";
const HANDOFF_CONTEXT_CHARS: usize = 6_000;

/// Rolling tail of stderr from the `agy acp` child process.
#[derive(Clone)]
pub(crate) struct StderrTail(Arc<Mutex<Vec<u8>>>);

impl StderrTail {
    pub(crate) fn follow(mut stderr: tokio::process::ChildStderr) -> Self {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let writer = buf.clone();
        tokio::spawn(async move {
            let mut chunk = [0u8; 1024];
            while let Ok(n) = stderr.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                if let Ok(mut guard) = writer.lock() {
                    guard.extend_from_slice(&chunk[..n]);
                    if guard.len() > STDERR_TAIL {
                        let drop_n = guard.len() - STDERR_TAIL;
                        guard.drain(..drop_n);
                    }
                }
            }
        });
        Self(buf)
    }

    pub(crate) fn text(&self) -> String {
        self.0
            .lock()
            .map(|guard| String::from_utf8_lossy(&guard).trim().to_string())
            .unwrap_or_default()
    }
}

/// Owned child process handle that terminates its process group on drop.
pub(crate) struct Process {
    child: Child,
}

impl Process {
    pub(crate) fn new(child: Child) -> Self {
        Self { child }
    }

    pub(crate) fn kill(&mut self) {
        if let Some(pid) = self.child.id() {
            // SAFETY: pid belongs to a child spawned in its own process group.
            unsafe {
                let _ = libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
        let _ = self.child.start_kill();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

/// One queued user message or internal rotation continuation.
#[derive(Clone, Debug)]
pub(crate) struct Message {
    pub(crate) id: String,
    pub(crate) text: String,
    pub(crate) images: Vec<String>,
    pub(crate) files: Vec<String>,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    pub(crate) permission: Option<String>,
    pub(crate) account: Option<String>,
    pub(crate) switches: u8,
    pub(crate) is_continuation: bool,
}

/// A queue held after a limit with no candidate account available.
#[derive(Clone, Debug)]
struct Hold {
    account_id: String,
    class: LimitClass,
    scope: String,
    switches: u8,
}

/// Snapshot of driver state readable without awaiting the driver task.
#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    pub(crate) active: bool,
    pub(crate) preparing: bool,
    pub(crate) turns: u64,
    pub(crate) turn_started_at: Option<String>,
    pub(crate) queue: VecDeque<Message>,
    pub(crate) injection: Option<Injection>,
    pub(crate) options: Vec<ConfigOption>,
    pub(crate) modes: Option<SessionModes>,
    pub(crate) available_models: Vec<String>,
    pub(crate) permission: Option<String>,
    pub(crate) turbo: bool,
    pub(crate) account_id: Option<String>,
    pub(crate) holding: bool,
}

impl State {
    pub(crate) fn opened(
        options: Vec<ConfigOption>,
        modes: Option<SessionModes>,
        available_models: Vec<String>,
        turbo: bool,
        account_id: Option<String>,
    ) -> Self {
        Self {
            options,
            modes,
            available_models,
            turbo,
            account_id,
            ..Self::default()
        }
    }

    pub(crate) fn current_model(&self) -> Option<String> {
        option_for(&self.options, category::MODEL).and_then(|opt| opt.current_value.clone())
    }

    pub(crate) fn current_effort(&self) -> Option<String> {
        option_for(&self.options, category::THOUGHT_LEVEL).and_then(|opt| opt.current_value.clone())
    }

    pub(crate) fn current_permission(&self) -> Option<String> {
        if self.turbo {
            return Some(TURBO_PERMISSION.to_string());
        }
        option_for(&self.options, category::MODE)
            .and_then(|opt| opt.current_value.clone())
            .or_else(|| {
                self.modes
                    .as_ref()
                    .map(|m| m.current_mode_id.clone())
                    .filter(|s| !s.is_empty())
            })
    }
}

pub(crate) enum Cmd {
    Send {
        message: Message,
        placement: Placement,
        reply: oneshot::Sender<Result<Sent, InjectError>>,
    },
    DropQueued {
        qid: String,
        reply: oneshot::Sender<QueueOutcome>,
    },
    SteerQueued {
        qid: String,
        reply: oneshot::Sender<QueueOutcome>,
    },
    Interrupt,
    PermissionPicked {
        permission: String,
    },
    RespondPermission {
        request_id: String,
        reply_action: PermissionReply,
        by: Option<String>,
        reply: oneshot::Sender<PermissionOutcome>,
    },
    RecheckHold,
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Handle held by [`crate::AgyRuns`] to talk to a live session driver.
#[derive(Clone)]
pub(crate) struct Handle {
    tx: mpsc::UnboundedSender<Cmd>,
    state: Arc<Mutex<State>>,
}

impl Handle {
    pub(crate) fn new(tx: mpsc::UnboundedSender<Cmd>, state: Arc<Mutex<State>>) -> Self {
        Self { tx, state }
    }

    pub(crate) fn is_alive(&self) -> bool {
        !self.tx.is_closed()
    }

    pub(crate) fn state(&self) -> ResidentState {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let phase = if guard.active {
            Phase::Working
        } else if guard.preparing {
            Phase::Starting
        } else {
            Phase::Idle
        };
        ResidentState {
            phase,
            stalled: false,
            queued: guard.queue.len(),
            queued_messages: guard
                .queue
                .iter()
                .filter(|m| !m.is_continuation)
                .map(|m| droppen_sessions::QueuedMessage {
                    id: m.id.clone(),
                    text: droppen_base::text::clip(&m.text, 200),
                    steered: false,
                })
                .collect(),
            background: 0,
            tasks: Vec::new(),
            awaiting_background: false,
            turn_started_at: guard.turn_started_at.clone(),
            question: None,
            permission: guard.permission.clone(),
            model: guard.current_model(),
            turbo: Some(TurboLive {
                on: guard.turbo,
                wanted: guard.turbo,
                unavailable: false,
                mode: Nullable(guard.current_permission()),
            }),
        }
    }

    pub(crate) fn injection(&self) -> Option<Injection> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).injection.clone()
    }

    pub(crate) fn model_and_effort(&self) -> (Option<String>, Option<String>) {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (guard.current_model(), guard.current_effort())
    }

    pub(crate) async fn send(&self, message: Message, placement: Placement) -> Result<Sent, InjectError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Send { message, placement, reply })
            .map_err(|_| InjectError::message("session driver stopped"))?;
        rx.await.map_err(|_| InjectError::message("session driver stopped"))?
    }

    pub(crate) async fn drop_queued(&self, qid: &str) -> QueueOutcome {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::DropQueued { qid: qid.to_owned(), reply }).is_err() {
            return QueueOutcome::NoResident;
        }
        rx.await.unwrap_or(QueueOutcome::NoResident)
    }

    pub(crate) async fn steer_queued(&self, qid: &str) -> QueueOutcome {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::SteerQueued { qid: qid.to_owned(), reply }).is_err() {
            return QueueOutcome::NoResident;
        }
        rx.await.unwrap_or(QueueOutcome::NoResident)
    }

    pub(crate) fn interrupt(&self) -> bool {
        self.tx.send(Cmd::Interrupt).is_ok()
    }

    pub(crate) fn permission_picked(&self, permission: &str) {
        let _ = self.tx.send(Cmd::PermissionPicked {
            permission: permission.to_owned(),
        });
    }

    pub(crate) async fn respond_permission(&self, request_id: &str, reply_action: PermissionReply, by: Option<String>) -> PermissionOutcome {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(Cmd::RespondPermission {
                request_id: request_id.to_owned(),
                reply_action,
                by,
                reply,
            })
            .is_err()
        {
            return PermissionOutcome::NoResident;
        }
        rx.await.unwrap_or(PermissionOutcome::NoResident)
    }

    pub(crate) fn recheck_hold(&self) {
        let _ = self.tx.send(Cmd::RecheckHold);
    }

    pub(crate) async fn shutdown(&self) {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::Shutdown { reply }).is_ok() {
            let _ = rx.await;
        }
    }
}

struct PendingPermission {
    request_id: String,
    wire_options: Vec<(String, PermissionOptionKindWire)>,
    reply: oneshot::Sender<RequestPermissionOutcome>,
}

/// Live session driver owning one `agy acp` process and orchestrating turns,
/// permissions, Turbo, transcript writes, and account rotation.
pub(crate) struct Driver {
    pub(crate) session_id: String,
    pub(crate) agent_session_id: String,
    pub(crate) workdir: PathBuf,
    pub(crate) transcript: PathBuf,
    pub(crate) host: Arc<RunHost>,
    pub(crate) state: Arc<Mutex<State>>,
    pub(crate) cmds: mpsc::UnboundedReceiver<Cmd>,
    pub(crate) perms_rx: mpsc::UnboundedReceiver<IncomingPermission>,
    pub(crate) process: Process,
    pub(crate) stderr: StderrTail,
    pub(crate) client: Arc<Client>,
    pub(crate) conn: Conn,
    pub(crate) translator: Translator,
    pub(crate) account_id: Option<String>,
    pub(crate) turbo: bool,
    pub(crate) on_exit: Box<dyn FnOnce() + Send + Sync>,
    pending_permissions: VecDeque<PendingPermission>,
    in_flight: Option<Message>,
    hold: Option<Hold>,
    last_ahead_ms: Option<i64>,
    idle_since: Instant,
}

impl Driver {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        session_id: String,
        agent_session_id: String,
        workdir: PathBuf,
        transcript: PathBuf,
        host: Arc<RunHost>,
        state: Arc<Mutex<State>>,
        cmds: mpsc::UnboundedReceiver<Cmd>,
        perms_rx: mpsc::UnboundedReceiver<IncomingPermission>,
        process: Process,
        stderr: StderrTail,
        client: Arc<Client>,
        conn: Conn,
        account_id: Option<String>,
        turbo: bool,
        on_exit: Box<dyn FnOnce() + Send + Sync>,
    ) -> Self {
        Self {
            session_id,
            agent_session_id,
            workdir,
            transcript,
            host,
            state,
            cmds,
            perms_rx,
            process,
            stderr,
            client,
            conn,
            translator: Translator::default(),
            account_id,
            turbo,
            on_exit,
            pending_permissions: VecDeque::new(),
            in_flight: None,
            hold: None,
            last_ahead_ms: None,
            idle_since: Instant::now(),
        }
    }

    pub(crate) async fn run(mut self) {
        let idle_grace = droppen_provider::idle_exit::DEFAULT_IDLE_EXIT;
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                cmd = self.cmds.recv() => {
                    match cmd {
                        Some(Cmd::Shutdown { reply }) => {
                            let _ = reply.send(());
                            break;
                        }
                        Some(other) => self.handle_cmd(other).await,
                        None => break,
                    }
                }
                perm = self.perms_rx.recv() => {
                    if let Some(incoming) = perm {
                        self.handle_incoming_permission(incoming).await;
                    }
                }
                event = self.conn.events.recv() => {
                    match event {
                        Some(Event::Update(note)) => {
                            let records = self.translator.update(&note.update);
                            self.append_records(&records).await;
                            self.apply_config_update(&note.update);
                        }
                        Some(Event::Prompted(result)) => {
                            self.handle_turn_end(result).await;
                        }
                        Some(Event::Closed) | None => {
                            if self.in_flight.is_some() {
                                let err = self.stderr.text();
                                let msg = if err.is_empty() {
                                    "Antigravity exited during the turn".to_string()
                                } else {
                                    self.host.redact(&err)
                                };
                                self.handle_turn_end(Err(msg)).await;
                            }
                            if self.in_flight.is_none() && self.queue_is_empty() && self.hold.is_none() {
                                break;
                            }
                        }
                    }
                }
                _ = tick.tick() => {
                    if self.hold.is_some() {
                        self.try_release_hold().await;
                    }
                    if self.in_flight.is_none()
                        && self.queue_is_empty()
                        && self.hold.is_none()
                        && !self.client.has_running_terminals()
                        && self.idle_since.elapsed() >= idle_grace
                    {
                        break;
                    }
                }
            }
        }

        self.cancel_all_permissions().await;
        self.client.kill_all();
        self.conn.close().await;
        self.process.kill();
        (self.on_exit)();
    }

    fn queue_is_empty(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).queue.is_empty()
    }

    async fn handle_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Send { message, placement, reply } => {
                if placement.interrupt && self.in_flight.is_some() {
                    let _ = self.conn.cancel(&self.agent_session_id).await;
                }
                // A user sending a message on a different account lifts a hold.
                if let Some(hold) = &self.hold {
                    if message.account.as_deref().is_some_and(|acc| acc != hold.account_id) {
                        self.hold = None;
                        self.set_holding(false);
                    }
                }
                let (queued, position) = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let busy = guard.active || guard.preparing || self.hold.is_some();
                    let idx = placement.index(0, guard.queue.len());
                    guard.queue.insert(idx, message);
                    (busy, busy.then_some(idx + 1))
                };
                let _ = reply.send(Ok(Sent {
                    queued,
                    position,
                    interrupted: placement.interrupt && self.in_flight.is_some(),
                }));
                if self.in_flight.is_none() && self.hold.is_none() {
                    self.pump().await;
                }
            }
            Cmd::DropQueued { qid, reply } => {
                let outcome = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(pos) = guard.queue.iter().position(|m| m.id == qid) {
                        guard.queue.remove(pos);
                        QueueOutcome::Done
                    } else {
                        QueueOutcome::Unknown
                    }
                };
                let _ = reply.send(outcome);
            }
            Cmd::SteerQueued { qid, reply } => {
                let found = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(pos) = guard.queue.iter().position(|m| m.id == qid) {
                        if let Some(msg) = guard.queue.remove(pos) {
                            guard.queue.push_front(msg);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if found {
                    if self.hold.is_some() {
                        self.hold = None;
                        self.set_holding(false);
                    }
                    if self.in_flight.is_some() {
                        let _ = self.conn.cancel(&self.agent_session_id).await;
                    } else {
                        self.pump().await;
                    }
                    let _ = reply.send(QueueOutcome::Done);
                } else {
                    let _ = reply.send(QueueOutcome::Unknown);
                }
            }
            Cmd::Interrupt => {
                if self.in_flight.is_some() {
                    let _ = self.conn.cancel(&self.agent_session_id).await;
                }
            }
            Cmd::PermissionPicked { permission } => {
                let want_turbo = permission == TURBO_PERMISSION;
                if want_turbo != self.turbo && self.in_flight.is_none() {
                    let _ = self.respawn(self.account_id.clone(), want_turbo, false).await;
                }
            }
            Cmd::RespondPermission {
                request_id,
                reply_action,
                by,
                reply,
            } => {
                let outcome = self.resolve_permission(&request_id, reply_action, by).await;
                let _ = reply.send(outcome);
            }
            Cmd::RecheckHold => {
                self.try_release_hold().await;
            }
            Cmd::Shutdown { .. } => {}
        }
    }

    async fn pump(&mut self) {
        if self.in_flight.is_some() || self.hold.is_some() {
            return;
        }
        let next = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(msg) = guard.queue.pop_front() else {
                return;
            };
            guard.preparing = true;
            msg
        };

        // Check if session account binding changed (manual switch or explicit
        // account on this message) or Turbo flag changed.
        let desired_account = match &next.account {
            Some(explicit) => Some(explicit.clone()),
            None => self
                .host
                .accounts
                .session_account_id_for(&self.session_id, AccountProvider::Agy)
                .await
                .or_else(|| self.account_id.clone()),
        };
        let desired_turbo = next
            .permission
            .as_deref()
            .map(|p| p == TURBO_PERMISSION)
            .unwrap_or(self.turbo);

        let account_changed = desired_account != self.account_id;
        let turbo_changed = desired_turbo != self.turbo;
        if account_changed || turbo_changed {
            if let Err(error) = self.respawn(desired_account, desired_turbo, account_changed).await {
                self.finish_failed(&next, &error.to_string()).await;
                return;
            }
        }

        // Apply model, effort, and permission mode if requested.
        if let Err(error) = self.configure_turn(&next).await {
            self.finish_failed(&next, &error.to_string()).await;
            return;
        }

        // Write user record unless this is an internal rotation continuation.
        if !next.is_continuation {
            self.append_records(&[Record::User {
                text: &next.text,
                images: &next.images,
                files: &next.files,
            }
            .stamped()])
            .await;
        }

        // Build ACP prompt content blocks.
        let prompt_text = if next.images.is_empty() && next.files.is_empty() {
            next.text.clone()
        } else {
            let attached: Vec<&String> = next.images.iter().chain(&next.files).collect();
            let list = attached.iter().map(|p| format!("- {p}")).collect::<Vec<_>>().join("\n");
            format!("{}\n\n[{} attached file(s):]\n{list}", next.text, attached.len())
        };
        let content = vec![WireContentBlock::Text(TextContent::new(prompt_text))];

        let started_at = iso8601(SystemTime::now());
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.preparing = false;
            guard.active = true;
            guard.turns += 1;
            guard.turn_started_at = Some(started_at.clone());
            guard.injection = Some(Injection {
                state: InjectionRunState::Running,
                started_at,
                finished_at: Nullable(None),
                error: Nullable(None),
                interrupted: false,
            });
        }

        if let Err(error) = self.conn.prompt(&self.agent_session_id, content).await {
            self.in_flight = Some(next);
            Box::pin(self.handle_turn_end(Err(error.to_string()))).await;
            return;
        }
        self.in_flight = Some(next);
    }

    async fn configure_turn(&mut self, msg: &Message) -> Result<(), InjectError> {
        let mut changed = false;
        if let Some(model) = msg.model.as_deref() {
            let (cfg_id, current) = {
                let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                option_for(&guard.options, category::MODEL)
                    .map(|o| (o.id.clone(), o.current_value.clone()))
                    .unwrap_or_default()
            };
            if !cfg_id.is_empty() && current.as_deref() != Some(model) {
                let updated = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_config_option(&self.agent_session_id, &cfg_id, model))
                    .await
                    .map_err(|_| InjectError::message("timed out switching Antigravity model"))??;
                self.state.lock().unwrap_or_else(|e| e.into_inner()).options = updated;
                changed = true;
            }
        }
        if let Some(effort) = msg.effort.as_deref() {
            let (cfg_id, current) = {
                let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                option_for(&guard.options, category::THOUGHT_LEVEL)
                    .map(|o| (o.id.clone(), o.current_value.clone()))
                    .unwrap_or_default()
            };
            if !cfg_id.is_empty() && current.as_deref() != Some(effort) {
                let updated = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_config_option(&self.agent_session_id, &cfg_id, effort))
                    .await
                    .map_err(|_| InjectError::message("timed out switching Antigravity effort"))??;
                self.state.lock().unwrap_or_else(|e| e.into_inner()).options = updated;
                changed = true;
            }
        }
        if let Some(permission) = msg.permission.as_deref().filter(|p| *p != TURBO_PERMISSION) {
            let (cfg_id, current) = {
                let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                option_for(&guard.options, category::MODE)
                    .map(|o| (o.id.clone(), o.current_value.clone()))
                    .unwrap_or_default()
            };
            if !cfg_id.is_empty() && current.as_deref() != Some(permission) {
                let updated = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_config_option(&self.agent_session_id, &cfg_id, permission))
                    .await
                    .map_err(|_| InjectError::message("timed out switching Antigravity permission mode"))??;
                self.state.lock().unwrap_or_else(|e| e.into_inner()).options = updated;
                changed = true;
            } else if cfg_id.is_empty() {
                let _ = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_mode(&self.agent_session_id, permission)).await;
                changed = true;
            }
        }
        if changed {
            let (model, effort, permission) = {
                let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                (guard.current_model(), guard.current_effort(), guard.current_permission())
            };
            self.append_records(&[Record::Config {
                model: model.as_deref(),
                effort: effort.as_deref(),
                permission: permission.as_deref(),
            }
            .stamped()])
            .await;
        }
        Ok(())
    }

    async fn handle_turn_end(&mut self, result: Result<droppen_acp::protocol::PromptResponse, String>) {
        let flushed = self.translator.flush();
        self.append_records(&flushed).await;

        let finished_msg = self.in_flight.take();
        let current_model = self.state.lock().unwrap_or_else(|e| e.into_inner()).current_model();
        let finished_at = iso8601(SystemTime::now());
        self.idle_since = Instant::now();

        match result {
            Ok(resp) => {
                let stop = resp.stop_reason.as_str();
                self.append_records(&[Record::TurnEnd { stop_reason: stop }.stamped()]).await;
                let interrupted = stop == "cancelled";
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.active = false;
                    guard.preparing = false;
                    let started_at = guard.turn_started_at.clone().unwrap_or_else(|| finished_at.clone());
                    guard.injection = Some(Injection {
                        state: InjectionRunState::Ok,
                        started_at,
                        finished_at: Nullable(Some(finished_at)),
                        error: Nullable(None),
                        interrupted,
                    });
                }
                if let Some(account_id) = self.account_id.as_deref() {
                    self.host.credential_accepted(account_id, &self.session_id);
                }
                self.notify_turn(InjectionRunState::Ok, None, interrupted);
                if !interrupted {
                    self.maybe_rotate_ahead(current_model.as_deref()).await;
                }
                self.pump().await;
            }
            Err(raw_error) => {
                let error = self.host.redact(&raw_error);
                let verdict = classify_agy_error(&error, current_model.as_deref());
                let switches = finished_msg.as_ref().map_or(0, |m| m.switches);

                // Record limit observation (both stored accounts and local:agy).
                if let Some(verdict) = &verdict {
                    let key = rest::account_key(self.account_id.as_deref(), AccountProvider::Agy);
                    self.host.record_limit(Observation {
                        account_id: key,
                        session_id: Some(self.session_id.clone()),
                        source: "agy:prompt",
                        model: current_model.clone(),
                        verdict: verdict.clone(),
                        raw: error.clone(),
                        reason: String::new(),
                        may_rest: true,
                    });
                }

                // Attempt automatic account rotation if this was a rotating limit
                // on a pooled AGY account.
                if let Some(verdict) = &verdict {
                    if self.try_rotate_after_limit(verdict, current_model.as_deref(), switches, finished_msg.as_ref()).await {
                        return;
                    }
                }

                self.append_records(&[Record::Error { message: &error }.stamped()]).await;
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.active = false;
                    guard.preparing = false;
                    let started_at = guard.turn_started_at.clone().unwrap_or_else(|| finished_at.clone());
                    guard.injection = Some(Injection {
                        state: InjectionRunState::Failed,
                        started_at,
                        finished_at: Nullable(Some(finished_at)),
                        error: Nullable(Some(error.clone())),
                        interrupted: false,
                    });
                }
                self.notify_turn(InjectionRunState::Failed, Some(error), false);
                self.pump().await;
            }
        }
    }

    async fn try_rotate_after_limit(
        &mut self,
        verdict: &droppen_accounts::limits::Verdict,
        current_model: Option<&str>,
        switches: u8,
        failed_msg: Option<&Message>,
    ) -> bool {
        let Some(from_id) = self.account_id.clone() else {
            return false;
        };
        let accounts = &self.host.accounts;
        let from = accounts.get(&from_id).await;
        let bound = accounts.session_account_id_for(&self.session_id, AccountProvider::Agy).await;
        let rebound = bound.as_deref().is_some_and(|b| b != from_id);
        if !rotation::triggers(accounts.logins(), verdict.class, from.as_ref(), rebound) {
            return false;
        }
        let Some(from) = from else { return false };
        let now_ms = rest::now_ms();
        let until_ms = accounts
            .limit_log()
            .rest_until(&from_id, &verdict.scope, now_ms)
            .flatten()
            .or(verdict.until_ms);
        let from_ref = AccountRef {
            id: from.id.clone(),
            label: from.label.clone(),
        };
        let pool = rotation::pool_of(accounts, &self.host.quota, AccountProvider::Agy).await;
        let family = agy_model_family(current_model);
        let plan = rotation::choose(&pool, &from_id, bound.as_deref(), family, switches, now_ms);

        match plan {
            Plan::Switch(to_id) => {
                let to_ref = pool
                    .iter()
                    .find(|a| a.id == to_id)
                    .map(|a| AccountRef {
                        id: a.id.clone(),
                        label: a.label.clone(),
                    })
                    .unwrap_or_else(|| AccountRef {
                        label: to_id.clone(),
                        id: to_id.clone(),
                    });
                if self.execute_account_switch(&from_ref, &to_ref, verdict, until_ms, RotationTrigger::Limit, None, switches, failed_msg).await {
                    return true;
                }
                self.enter_hold(from_ref, verdict, until_ms, switches, RotationOutcome::NoCandidate).await;
                true
            }
            Plan::NoCandidate => {
                self.enter_hold(from_ref, verdict, until_ms, switches, RotationOutcome::NoCandidate).await;
                true
            }
            Plan::CapReached => {
                self.enter_hold(from_ref, verdict, until_ms, switches, RotationOutcome::CapReached).await;
                true
            }
        }
    }

    async fn maybe_rotate_ahead(&mut self, current_model: Option<&str>) {
        let Some(from_id) = self.account_id.clone() else { return };
        let Some(threshold) = rotation::ahead_threshold_from_env() else { return };
        if self.client.has_running_terminals() {
            return;
        }
        let now_ms = rest::now_ms();
        let pool = rotation::pool_of(&self.host.accounts, &self.host.quota, AccountProvider::Agy).await;
        let family = agy_model_family(current_model);
        let guards = AheadGuards {
            background: false,
            last_ahead_ms: self.last_ahead_ms,
            bound_by_hand_ms: None,
        };
        if let AheadPlan::Switch(to_id, near) = rotation::plan_ahead(&pool, &from_id, family, threshold, guards, now_ms) {
            let from_ref = pool
                .iter()
                .find(|a| a.id == from_id)
                .map(|a| AccountRef {
                    id: a.id.clone(),
                    label: a.label.clone(),
                })
                .unwrap_or_else(|| AccountRef {
                    label: from_id.clone(),
                    id: from_id.clone(),
                });
            let to_ref = pool
                .iter()
                .find(|a| a.id == to_id)
                .map(|a| AccountRef {
                    id: a.id.clone(),
                    label: a.label.clone(),
                })
                .unwrap_or_else(|| AccountRef {
                    label: to_id.clone(),
                    id: to_id.clone(),
                });
            let verdict = droppen_accounts::limits::Verdict {
                class: near.class,
                scope: near.scope.clone(),
                until_ms: near.resets_at_ms,
            };
            if self
                .execute_account_switch(
                    &from_ref,
                    &to_ref,
                    &verdict,
                    near.resets_at_ms,
                    RotationTrigger::Ahead,
                    Some(near.used_percent),
                    0,
                    None,
                )
                .await
            {
                self.last_ahead_ms = Some(now_ms);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_account_switch(
        &mut self,
        from: &AccountRef,
        to: &AccountRef,
        verdict: &droppen_accounts::limits::Verdict,
        until_ms: Option<i64>,
        trigger: RotationTrigger,
        used_percent: Option<f64>,
        switches: u8,
        failed_msg: Option<&Message>,
    ) -> bool {
        if let Err(error) = self
            .host
            .accounts
            .bind_session_account(&self.session_id, Some(&to.id), AccountProvider::Agy)
            .await
        {
            tracing::warn!(session = %self.session_id, %error, "cannot rebind AGY session during rotation");
            return false;
        }
        if let Err(error) = self.respawn(Some(to.id.clone()), self.turbo, true).await {
            tracing::warn!(session = %self.session_id, %error, "cannot respawn AGY process on target account");
            let _ = self
                .host
                .accounts
                .bind_session_account(&self.session_id, Some(&from.id), AccountProvider::Agy)
                .await;
            return false;
        }

        let now_ms = rest::now_ms();
        let decision = Decision {
            session_id: self.session_id.clone(),
            at_ms: now_ms,
            from: from.clone(),
            to: to.clone(),
            class: verdict.class,
            scope: verdict.scope.clone(),
            until_ms,
            interrupted_tasks: 0,
            outcome: RotationOutcome::Switched,
            trigger,
            used_percent,
        };
        let _ = self.host.accounts.rotation_log().record(&decision);

        let reason = rotation::reason(verdict.class, &verdict.scope);
        let until_text = rotation::until_text_local(until_ms);
        let notice_text = match trigger {
            RotationTrigger::Ahead => format!("Switched Antigravity account from {} to {} ahead of {reason}", from.label, to.label),
            RotationTrigger::Limit => format!("Switched Antigravity account from {} to {} after {reason}", from.label, to.label),
        };
        self.append_records(&[Record::Notice { message: &notice_text }.stamped()]).await;
        if let Some(alerts) = self.host.alerts.get() {
            alerts.rotation(
                self.host.paths.clone(),
                Source::Agy,
                self.session_id.clone(),
                RotationOutcome::Switched,
                trigger,
                notice_text,
            );
        }

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            for queued in &mut guard.queue {
                queued.account = Some(to.id.clone());
            }
        }

        // For a limit hit, push a continuation carrying recent context so the
        // new account finishes the interrupted turn seamlessly.
        if trigger == RotationTrigger::Limit {
            let mut prompt = rotation::continuation_prompt(&from.label, &to.label, &reason, until_text.as_deref(), &[]);
            if let Some(recap) = recent_handoff_context(&self.transcript, HANDOFF_CONTEXT_CHARS).await {
                prompt.push_str("\n\nRecent conversation context before account switch:\n");
                prompt.push_str(&recap);
            }
            if let Some(failed) = failed_msg {
                if !failed.is_continuation && !failed.text.trim().is_empty() {
                    prompt.push_str("\n\nLast user request to complete:\n");
                    prompt.push_str(failed.text.trim());
                }
            }
            let cont = Message {
                id: droppen_provider::common::new_uuid(),
                text: prompt,
                images: Vec::new(),
                files: Vec::new(),
                model: failed_msg.and_then(|m| m.model.clone()),
                effort: failed_msg.and_then(|m| m.effort.clone()),
                permission: failed_msg.and_then(|m| m.permission.clone()),
                account: Some(to.id.clone()),
                switches: switches.saturating_add(1),
                is_continuation: true,
            };
            self.state.lock().unwrap_or_else(|e| e.into_inner()).queue.push_front(cont);
            self.pump().await;
        }
        true
    }

    async fn enter_hold(
        &mut self,
        from: AccountRef,
        verdict: &droppen_accounts::limits::Verdict,
        until_ms: Option<i64>,
        switches: u8,
        outcome: RotationOutcome,
    ) {
        self.hold = Some(Hold {
            account_id: from.id.clone(),
            class: verdict.class,
            scope: verdict.scope.clone(),
            switches,
        });
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            guard.holding = true;
        }
        let decision = Decision {
            session_id: self.session_id.clone(),
            at_ms: rest::now_ms(),
            from: from.clone(),
            to: from.clone(),
            class: verdict.class,
            scope: verdict.scope.clone(),
            until_ms,
            interrupted_tasks: 0,
            outcome,
            trigger: RotationTrigger::Limit,
            used_percent: None,
        };
        let _ = self.host.accounts.rotation_log().record(&decision);
        let reason = rotation::reason(verdict.class, &verdict.scope);
        let notice = format!("Holding queue on {} ({reason}; waiting for an available Antigravity account)", from.label);
        self.append_records(&[Record::Notice { message: &notice }.stamped()]).await;
    }

    async fn try_release_hold(&mut self) {
        let Some(hold) = self.hold.clone() else { return };
        let now_ms = rest::now_ms();
        let current_model = self.state.lock().unwrap_or_else(|e| e.into_inner()).current_model();
        let family = agy_model_family(current_model.as_deref());
        let pool = rotation::pool_of(&self.host.accounts, &self.host.quota, AccountProvider::Agy).await;
        let bound = self
            .host
            .accounts
            .session_account_id_for(&self.session_id, AccountProvider::Agy)
            .await;

        // 1. Check if another account in the pool is now available.
        if let Plan::Switch(to_id) = rotation::choose(&pool, &hold.account_id, bound.as_deref(), family, hold.switches, now_ms) {
            self.hold = None;
            self.set_holding(false);
            let from_ref = pool
                .iter()
                .find(|a| a.id == hold.account_id)
                .map(|a| AccountRef {
                    id: a.id.clone(),
                    label: a.label.clone(),
                })
                .unwrap_or_else(|| AccountRef {
                    label: hold.account_id.clone(),
                    id: hold.account_id.clone(),
                });
            let to_ref = pool
                .iter()
                .find(|a| a.id == to_id)
                .map(|a| AccountRef {
                    id: a.id.clone(),
                    label: a.label.clone(),
                })
                .unwrap_or_else(|| AccountRef {
                    label: to_id.clone(),
                    id: to_id.clone(),
                });
            let verdict = droppen_accounts::limits::Verdict {
                class: hold.class,
                scope: hold.scope.clone(),
                until_ms: None,
            };
            let _ = self
                .execute_account_switch(&from_ref, &to_ref, &verdict, None, RotationTrigger::Limit, None, hold.switches, None)
                .await;
            return;
        }

        // 2. Check if the held account's own rest has lifted or been cleared.
        let still_resting = self
            .host
            .accounts
            .limit_log()
            .rest_until(&hold.account_id, &hold.scope, now_ms)
            .is_some();
        if !still_resting {
            self.hold = None;
            self.set_holding(false);
            self.pump().await;
        }
    }

    fn set_holding(&self, holding: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).holding = holding;
    }

    async fn respawn(&mut self, next_account: Option<String>, next_turbo: bool, new_native_session: bool) -> Result<(), InjectError> {
        self.client.kill_all();
        self.conn.close().await;
        self.process.kill();

        let launch_spec = AgyLaunchSpec::resolve(&self.host, next_account.as_deref(), next_turbo).await?;
        let mut started = launch_agy(&launch_spec, &self.workdir, &self.host.paths.home).await?;
        let (perms_tx, perms_rx) = mpsc::unbounded_channel();
        started.client.attach_permissions(perms_tx);

        let reopen_id = (!new_native_session).then_some(self.agent_session_id.as_str());
        let opened = tokio::time::timeout(
            Duration::from_secs(120),
            started.conn.open(reopen_id, &self.workdir, Vec::new()),
        )
        .await
        .map_err(|_| InjectError::message("timed out reopening Antigravity session"))??;

        if next_turbo {
            let _ = started.conn.set_mode(&opened.id, TURBO_MODE).await;
        }

        let turbo_changed = next_turbo != self.turbo;
        self.process = started.process;
        self.stderr = started.stderr;
        self.client = started.client;
        self.conn = started.conn;
        self.perms_rx = perms_rx;
        self.agent_session_id = opened.id.clone();
        self.account_id = next_account.clone();
        self.turbo = next_turbo;

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.options = opened.options;
            guard.modes = opened.modes;
            guard.available_models = opened.available_models;
            guard.turbo = next_turbo;
            guard.account_id = next_account.clone();
        }

        if new_native_session {
            self.append_records(&[Record::SessionSwitch {
                agent_session_id: &opened.id,
                account_id: next_account.as_deref(),
            }
            .stamped()])
            .await;
        }
        if turbo_changed {
            self.append_records(&[Record::Turbo {
                on: next_turbo,
                flag: TURBO_FLAG,
                mode: next_turbo.then_some(TURBO_MODE),
            }
            .stamped()])
            .await;
        }
        Ok(())
    }

    async fn finish_failed(&mut self, _msg: &Message, error: &str) {
        let error = self.host.redact(error);
        self.append_records(&[Record::Error { message: &error }.stamped()]).await;
        let finished_at = iso8601(SystemTime::now());
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.preparing = false;
            guard.injection = Some(Injection {
                state: InjectionRunState::Failed,
                started_at: finished_at.clone(),
                finished_at: Nullable(Some(finished_at)),
                error: Nullable(Some(error.clone())),
                interrupted: false,
            });
        }
        self.notify_turn(InjectionRunState::Failed, Some(error), false);
    }

    fn apply_config_update(&mut self, update: &droppen_acp::protocol::SessionUpdate) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match update {
            droppen_acp::protocol::SessionUpdate::ConfigOptionUpdate(cfg) => {
                let parsed: Vec<ConfigOption> = cfg
                    .config_options
                    .iter()
                    .filter_map(|v| serde_json::from_value(v.clone()).ok())
                    .collect();
                if !parsed.is_empty() {
                    guard.options = parsed;
                }
            }
            droppen_acp::protocol::SessionUpdate::CurrentModeUpdate(mode) => {
                if let Some(modes) = guard.modes.as_mut() {
                    modes.current_mode_id = mode.current_mode_id.clone();
                }
            }
            _ => {}
        }
    }

    async fn handle_incoming_permission(&mut self, incoming: IncomingPermission) {
        let request_id = droppen_provider::common::new_uuid();
        let options: Vec<PermissionOption> = incoming
            .params
            .options
            .iter()
            .map(|opt| PermissionOption {
                id: opt.option_id.clone(),
                name: opt.name.clone(),
                kind: match opt.kind {
                    PermissionOptionKindWire::AllowOnce => PermissionOptionKind::AllowOnce,
                    PermissionOptionKindWire::AllowAlways => PermissionOptionKind::AllowAlways,
                    PermissionOptionKindWire::RejectOnce => PermissionOptionKind::RejectOnce,
                    PermissionOptionKindWire::RejectAlways => PermissionOptionKind::RejectAlways,
                    PermissionOptionKindWire::Other => PermissionOptionKind::RejectOnce,
                },
            })
            .collect();
        let wire_options: Vec<(String, PermissionOptionKindWire)> = incoming
            .params
            .options
            .iter()
            .map(|opt| (opt.option_id.clone(), opt.kind))
            .collect();

        let tool_call = incoming.params.tool_call.as_ref();
        let title = tool_call
            .and_then(|tc| tc.title.as_deref())
            .filter(|t| !t.is_empty())
            .unwrap_or("Tool permission")
            .to_string();
        let spec = PermissionSpec {
            request_id: request_id.clone(),
            session_id: self.session_id.clone(),
            tool_call_id: tool_call.map(|tc| tc.tool_call_id.clone()),
            title,
            tool_name: tool_call
                .and_then(|tc| tc.kind)
                .map(|k| format!("{k:?}").to_lowercase()),
            reason: None,
            input: tool_call
                .and_then(|tc| tc.raw_input.as_ref())
                .and_then(|v| permissions::format_input_preview(v, |s| self.host.redact(s))),
            options: options.clone(),
        };
        self.host.permissions().open(&spec, rest::now_ms());

        self.pending_permissions.push_back(PendingPermission {
            request_id: request_id.clone(),
            wire_options,
            reply: incoming.reply,
        });
        self.sync_permission_state();
    }

    async fn resolve_permission(&mut self, request_id: &str, reply_action: PermissionReply, by: Option<String>) -> PermissionOutcome {
        let Some(pos) = self.pending_permissions.iter().position(|p| p.request_id == request_id) else {
            return PermissionOutcome::Unknown;
        };
        let Some(pending) = self.pending_permissions.remove(pos) else {
            return PermissionOutcome::Unknown;
        };
        let (outcome, state, selected_id) = match &reply_action {
            PermissionReply::Select(option_id) => {
                if !pending.wire_options.iter().any(|(id, _)| id == option_id) {
                    self.pending_permissions.insert(pos, pending);
                    return PermissionOutcome::Invalid("unknown permission option".to_string());
                }
                (
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id.clone())),
                    PermissionState::Resolved,
                    Some(option_id.as_str()),
                )
            }
            PermissionReply::DenyWithReason { option_id: Some(id), .. } => {
                if !pending.wire_options.iter().any(|(known, _)| known == id) {
                    self.pending_permissions.insert(pos, pending);
                    return PermissionOutcome::Invalid("unknown permission option".to_string());
                }
                (
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id.clone())),
                    PermissionState::Resolved,
                    Some(id.as_str()),
                )
            }
            PermissionReply::DenyWithReason { option_id: None, .. } | PermissionReply::Cancel => {
                (RequestPermissionOutcome::Cancelled, PermissionState::Cancelled, None)
            }
        };
        let _ = pending.reply.send(outcome);
        let stored = self.host.permissions().resolve(
            request_id,
            state,
            selected_id,
            None,
            by.as_deref(),
            rest::now_ms(),
        );
        self.sync_permission_state();
        match stored {
            Ok(row) => PermissionOutcome::Delivered(row.wire()),
            Err(_) => PermissionOutcome::Unknown,
        }
    }

    async fn cancel_all_permissions(&mut self) {
        while let Some(pending) = self.pending_permissions.pop_front() {
            let _ = pending.reply.send(RequestPermissionOutcome::Cancelled);
            self.host
                .permissions()
                .close(&pending.request_id, PermissionState::Cancelled, rest::now_ms());
        }
        self.sync_permission_state();
    }

    fn sync_permission_state(&self) {
        let next = self.pending_permissions.front().map(|p| p.request_id.clone());
        self.state.lock().unwrap_or_else(|e| e.into_inner()).permission = next;
    }

    async fn append_records(&self, records: &[Value]) {
        if records.is_empty() {
            return;
        }
        let mut buf = String::new();
        for record in records {
            if let Ok(line) = serde_json::to_string(record) {
                buf.push_str(&line);
                buf.push('\n');
            }
        }
        if buf.is_empty() {
            return;
        }
        if let Ok(mut file) = tokio::fs::OpenOptions::new().create(true).append(true).open(&self.transcript).await {
            let _ = file.write_all(buf.as_bytes()).await;
        }
    }

    fn notify_turn(&self, outcome: InjectionRunState, error: Option<String>, interrupted: bool) {
        if let Some(alerts) = self.host.alerts.get() {
            let driver = droppen_sessions::DriverStates::default();
            alerts.turn(
                self.host.paths.clone(),
                Source::Agy,
                self.session_id.clone(),
                outcome,
                error,
                interrupted,
                driver,
            );
        }
    }
}
