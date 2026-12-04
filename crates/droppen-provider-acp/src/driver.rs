//! One ACP session's driver: its queue, its turns, its transcript, and the
//! agent process behind them.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use agent_client_protocol_schema::v1::{
    ContentBlock as WireContentBlock, EmbeddedResource, EmbeddedResourceResource, ImageContent, RequestPermissionOutcome,
    ResourceLink, SelectedPermissionOutcome, TextContent, TextResourceContents,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot};

use super::client::{Client, IncomingPermission};
use super::conn::{Conn, Event};
use crate::protocol::{category, option_for, ConfigOption, PermissionOptionKindWire, PromptCapabilities, SessionModes, SessionUpdate, ToolKind};
use crate::agents::AcpAgent;
use droppen_provider::permissions::{self, PermissionSpec};
use droppen_provider::{InjectError, PermissionOutcome, PermissionReply, Phase, Placement, QueueOutcome, ResidentState, Sent};
use crate::sessions::{Record, Translator};
use droppen_sessions::delivery::{PermissionOption, PermissionOptionKind, PermissionState};
use droppen_sessions::{Injection, InjectionRunState, Source};
use droppen_base::time::iso8601;

/// How much of the agent's stderr is kept for the message a failure is
/// reported with.
const STDERR_TAIL: usize = 4 * 1024;
/// How long a model or effort switch may take before the agent is taken for
/// dead: nothing else reaches it until that answer comes.
const CONFIG_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(5) } else { Duration::from_secs(60) };

/// The driver's state, readable without awaiting it.
#[derive(Clone, Debug, Default)]
pub(super) struct State {
    /// A `session/prompt` is in flight.
    active: bool,
    /// The driver has taken a message off the queue and is preparing its
    /// turn: setting the model and effort it asks for, which can take as long
    /// as `CONFIG_TIMEOUT`. The session reads as starting meanwhile.
    preparing: bool,
    /// How many turns this driver has started: the one in flight, when
    /// `active`, is the last of them. What a Stop names ([`Cmd::Interrupt`]).
    turns: u64,
    /// When it was sent.
    turn_started_at: Option<String>,
    /// Messages waiting for the turn in flight to end, in order.
    queue: VecDeque<Message>,
    /// The last turn this driver ran, as the session row reports it.
    injection: Option<Injection>,
    /// The session's configuration options as they stand: what its model,
    /// effort and mode are, and may be set to.
    options: Vec<ConfigOption>,
    /// Legacy top-level `modes` block, when the agent reported one.
    modes: Option<SessionModes>,
    /// The `models.availableModels` the agent opened the session with: each
    /// model's own effort ladder, where it lists them so.
    available_models: Vec<String>,
    /// Oldest pending permission prompt's request id, if any.
    permission: Option<String>,
    /// The process runs with the agent's skip-all flag: the session is in
    /// Turbo ([`crate::turbo`]).
    turbo: bool,
    /// The agent offers Turbo at all ([`crate::turbo::skip`]).
    turbo_offered: bool,
}

/// What the session's picks say of Turbo: shared by its handle, which takes
/// them as they come — a pick in the composer, a message's mode — and its
/// driver, which acts on them between turns ([`Driver::respawn`]). The latest
/// word wins, whenever the driver gets to it.
#[derive(Debug, Default, Clone)]
pub(super) struct TurboWord {
    /// The session's latest pick wants Turbo.
    wanted: bool,
    /// The latest pick that was not Turbo: the mode leaving Turbo sets back.
    picked: Option<String>,
    /// The last try to run with the flag failed. A message's pick of Turbo
    /// does not try again; only a pick of it does.
    unavailable: bool,
}

impl State {
    /// A driver's state as its session opens: the options and legacy modes the
    /// agent reports, and the last turn as its handle kept it on view ([`Handle::new`]).
    pub(super) fn opened(options: Vec<ConfigOption>, modes: Option<SessionModes>, injection: Option<Injection>) -> Self {
        Self {
            options,
            modes,
            injection,
            ..Self::default()
        }
    }

    /// This state with the `models.availableModels` the agent opened the
    /// session with.
    pub(super) fn with_models(mut self, available_models: Vec<String>) -> Self {
        self.available_models = available_models;
        self
    }

    /// This state with the process's Turbo: whether it runs with the agent's
    /// skip-all flag, and whether the agent offers Turbo at all.
    pub(super) fn with_turbo(mut self, on: bool, offered: bool) -> Self {
        self.turbo = on;
        self.turbo_offered = offered;
        self
    }

    /// Apply a `current_mode_update` notification: keep both legacy `modes` and
    /// any `category::MODE` select in `options` in step so dual-protocol agents
    /// never desync.
    fn current_mode_changed(&mut self, mode_id: &str) {
        if let Some(modes) = self.modes.as_mut() {
            modes.current_mode_id = mode_id.to_string();
        }
        if let Some(option) = self
            .options
            .iter_mut()
            .find(|option| option.kind == "select" && option.is(category::MODE))
        {
            option.current_value = Some(mode_id.to_string());
        }
    }

    /// Keep legacy `modes.current_mode_id` aligned with `options`'s
    /// `category::MODE` select whenever `options` is updated.
    fn sync_modes_from_options(&mut self) {
        if let Some(current) = option_for(&self.options, category::MODE).and_then(|option| option.current_value.as_deref()) {
            if let Some(modes) = self.modes.as_mut() {
                modes.current_mode_id = current.to_string();
            }
        }
    }
}

/// One message on its way to the agent.
#[derive(Clone, Debug)]
pub(super) struct Message {
    pub(super) id: String,
    /// What the user typed, as the transcript shows it.
    pub(super) text: String,
    pub(super) images: Vec<String>,
    pub(super) files: Vec<String>,
    /// The model the turn is to run on, when the user picked one.
    pub(super) model: Option<String>,
    /// The effort it is to run at, when the user picked one.
    pub(super) effort: Option<String>,
    /// The permission/session mode it is to run in, when the user picked one.
    pub(super) permission: Option<String>,
}

/// What the send path and the routes hold on to.
#[derive(Clone)]
pub(crate) struct Handle {
    tx: mpsc::UnboundedSender<Cmd>,
    shared: Arc<Mutex<State>>,
    /// The id of the agent the session runs on.
    agent: Arc<str>,
    /// Messages sent to the driver that it has not taken yet.
    in_flight: Arc<AtomicUsize>,
    /// The agent's command line or environment changed: the process ends
    /// once it has nothing to do, and the next message starts a new one.
    retire: Arc<AtomicBool>,
    /// True strictly during `leave_if_idle`'s brief lock-free `Alerts::retired`
    /// window (between closing `rx` and removing from `acp_servers`, N1 + L5).
    leaving: Arc<AtomicBool>,
    /// What the session's picks say of Turbo ([`TurboWord`]).
    word: Arc<Mutex<TurboWord>>,
    /// The extra MCP servers its process was given changed: it is started
    /// anew, its session reloaded, before the next turn ([`Handle::refresh_mcp`]).
    mcp_refresh: Arc<AtomicBool>,
}

/// A message on its way to the driver: what its sender waits on.
pub(super) struct Delivery {
    reply: oneshot::Receiver<Sent>,
}

/// One message in [`Handle::in_flight`], for as long as this lives: it goes
/// with the message, and the driver lets go of it once the message is in its
/// queue. A driver that is gone drops it with the message.
pub(crate) struct InFlight(Arc<AtomicUsize>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Delivery {
    /// Wait for the driver to take the message. Not under the spawn gate: a
    /// driver may take a while to read it, and nothing else should wait on it.
    pub(super) async fn taken(self, name: &str) -> Result<Sent, InjectError> {
        self.reply
            .await
            .map_err(|_| InjectError::message(format!("{name} exited before it took the message")))
    }

    /// Raw receiver await so [`super::AcpRuns::acp_send`] can retry transparently
    /// if a warm driver retired cleanly on idle before receiving this message.
    pub(super) async fn taken_raw(self) -> Result<Sent, oneshot::error::RecvError> {
        self.reply.await
    }
}

impl Handle {
    /// The handle of a process about to start, in place of `before`: how the
    /// last turn ended stays on view until this process runs the next one, as
    /// it was while no process ran.
    pub(super) fn new(tx: mpsc::UnboundedSender<Cmd>, agent: &str, before: Option<&Handle>) -> Self {
        Self {
            tx,
            shared: Arc::new(Mutex::new(State {
                injection: before.and_then(Handle::injection),
                ..State::default()
            })),
            agent: agent.into(),
            in_flight: Arc::default(),
            retire: Arc::default(),
            leaving: Arc::default(),
            mcp_refresh: Arc::default(),
            // A failed Turbo outlives its process: a stale pick of it on the
            // next message starts no retry. What is wanted is the next pick's.
            word: Arc::new(Mutex::new(TurboWord {
                wanted: false,
                ..before.map(|before| before.word.lock().unwrap().clone()).unwrap_or_default()
            })),
        }
    }

    /// Take a pick of `permission` as the session's latest word on Turbo: in a
    /// message (`explicit` false) or on its own, in the composer (`explicit`).
    /// The driver acts on it once no turn is in flight; going in or out
    /// restarts the session's process. A message's pick of Turbo after Turbo
    /// failed is not taken: only an explicit pick tries the flag again.
    pub(crate) fn pick(&self, permission: &str, explicit: bool) {
        {
            let mut word = self.word.lock().unwrap();
            let on = crate::turbo::is(permission);
            if explicit {
                word.unavailable = false;
            } else if on && word.unavailable {
                return;
            }
            word.wanted = on;
            if !on {
                word.picked = Some(permission.to_string());
            }
        }
        let _ = self.tx.send(Cmd::Woken);
    }

    /// Whether the session's latest word wants Turbo.
    pub(super) fn wants_turbo(&self) -> bool {
        self.word.lock().unwrap().wanted
    }

    /// The word the driver shares.
    pub(super) fn turbo_word(&self) -> Arc<Mutex<TurboWord>> {
        self.word.clone()
    }

    /// Whether this is a session of the agent `agent`.
    pub(super) fn runs_on(&self, agent: &str) -> bool {
        &*self.agent == agent
    }

    /// A turn is running, or a message is waiting for one — in the driver's
    /// queue, on its way there, or being prepared.
    ///
    /// A permission prompt held open counts: the agent is mid-work, between
    /// turns too (a background task asking), and a restart or a removal would
    /// cut that work off.
    pub(super) fn busy(&self) -> bool {
        let state = self.shared.lock().unwrap();
        self.alive()
            && (self.in_flight.load(Ordering::Acquire) > 0
                || state.active
                || state.preparing
                || !state.queue.is_empty()
                || state.permission.is_some())
    }

    pub(super) fn shared(&self) -> Arc<Mutex<State>> {
        self.shared.clone()
    }

    /// Whether this handle is the one whose state is `shared`.
    pub(super) fn shares(&self, shared: &Arc<Mutex<State>>) -> bool {
        Arc::ptr_eq(&self.shared, shared)
    }

    /// Send the driver its next message, to go in its queue as `placement`
    /// says, counted as in flight until the driver has it there. A driver
    /// that is gone drops it, which [`Delivery::taken`] says.
    pub(super) fn deliver(&self, message: Message, placement: Placement) -> Delivery {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        let counted = InFlight(self.in_flight.clone());
        let (reply, taken) = oneshot::channel();
        let _ = self.tx.send(Cmd::Deliver(message, placement, reply, counted));
        Delivery { reply: taken }
    }

    /// Whether a message for this session goes to this process: it is alive
    /// and not on its way out. One retiring for a changed configuration runs
    /// only what it had when the configuration changed.
    pub(super) fn takes_messages(&self) -> bool {
        self.alive() && !self.retiring()
    }

    /// Ask the driver to end its process if it has nothing to do; the answer
    /// says whether it did. `None` when it is gone already.
    pub(super) fn request_stop(&self) -> Option<oneshot::Receiver<bool>> {
        let (reply, answer) = oneshot::channel();
        self.tx.send(Cmd::Stop(reply)).ok()?;
        Some(answer)
    }

    /// Give the process its extra MCP servers anew, a change of them being
    /// all it needs: with nothing to do and no terminal of its running, it
    /// ends now, and the next message starts one; otherwise it is started anew
    /// before its next turn, its session reloaded (`session/load`), as a
    /// switch of Turbo does. The turn running and the messages queued go on,
    /// and new ones are taken meanwhile. Like that switch, it needs the agent
    /// to reload a session: one that cannot, or fails to, ends the process
    /// with an error, as a changed agent does.
    pub(super) fn refresh_mcp(&self) {
        self.mcp_refresh.store(true, Ordering::Release);
        let _ = self.tx.send(Cmd::Woken);
    }

    /// The flag [`Handle::refresh_mcp`] sets, for the driver.
    pub(super) fn mcp_refresh(&self) -> Arc<AtomicBool> {
        self.mcp_refresh.clone()
    }

    /// End the process once it has nothing to do ([`Handle::retire`]).
    pub(super) fn retire(&self) {
        self.retire.store(true, Ordering::Release);
    }

    pub(super) fn retiring(&self) -> bool {
        self.retire.load(Ordering::Acquire)
    }

    /// Whether this handle is currently inside `leave_if_idle`'s brief lock-free
    /// `Alerts::retired` window (rx closed, awaiting removal from `acp_servers`, R3-B).
    pub(super) fn leaving(&self) -> bool {
        self.leaving.load(Ordering::Acquire)
    }

    /// What the driver reads of its handle.
    pub(super) fn counters(&self) -> (Arc<AtomicUsize>, Arc<AtomicBool>) {
        (self.in_flight.clone(), self.retire.clone())
    }

    /// The session's configuration options as they stand.
    pub(super) fn options(&self) -> Vec<ConfigOption> {
        self.shared.lock().unwrap().options.clone()
    }

    /// The session's legacy `modes` block as it stands, if any.
    pub(super) fn modes(&self) -> Option<SessionModes> {
        self.shared.lock().unwrap().modes.clone()
    }

    /// The `models.availableModels` the agent opened the session with.
    pub(super) fn available_models(&self) -> Vec<String> {
        self.shared.lock().unwrap().available_models.clone()
    }

    /// How many turns this handle's process has started, a message refused
    /// before its turn included: its own, never the last process's
    /// ([`Handle::new`] keeps only how that one's last turn ended).
    pub(super) fn turns(&self) -> u64 {
        self.shared.lock().unwrap().turns
    }

    /// Whether the agent said what the session offers: a process still
    /// starting has said nothing yet.
    pub(super) fn knows_options(&self) -> bool {
        let state = self.shared.lock().unwrap();
        !state.options.is_empty() || state.modes.is_some()
    }

    pub(crate) fn alive(&self) -> bool {
        !self.tx.is_closed()
    }

    /// Whether the session row should report this driver at all.
    ///
    /// Keeps reporting present while `leaving` is true so `leave_if_idle` can
    /// invoke `Alerts::retired` outside the `acp_servers` lock without exposing
    /// a `has_resident == false` gap to status polling (N1 + L5), while still
    /// reporting `false` for a dead config-retired handle kept only for its last
    /// turn summary.
    pub(crate) fn visible(&self) -> bool {
        self.alive() || self.leaving.load(Ordering::Acquire)
    }

    pub(crate) fn injection(&self) -> Option<Injection> {
        self.shared.lock().unwrap().injection.clone()
    }

    /// No turn running, and the next one on its way: the driver is preparing
    /// it ([`State::preparing`]), or a message is on its way that no driver
    /// has taken, with none waiting, and the agent is starting for it (its
    /// process, then the session's opening), which can take as long as
    /// `START_TIMEOUT`. A driver that is running takes one at once.
    fn starting(&self, state: &State) -> bool {
        !state.active && (state.preparing || (state.queue.is_empty() && self.in_flight.load(Ordering::Acquire) > 0))
    }

    pub(crate) fn state(&self) -> ResidentState {
        let state = self.shared.lock().unwrap();
        ResidentState {
            phase: if state.active {
                Phase::Working
            } else if self.starting(&state) {
                Phase::Starting
            } else {
                Phase::Idle
            },
            stalled: false,
            queued: state.queue.len(),
            queued_messages: state
                .queue
                .iter()
                .map(|message| droppen_sessions::QueuedMessage {
                    id: message.id.clone(),
                    text: message.text.chars().take(200).collect(),
                    steered: false,
                })
                .collect(),
            background: 0,
            tasks: vec![],
            awaiting_background: false,
            turn_started_at: state.turn_started_at.clone(),
            // ACP sessions have no AskUserQuestion; interactive tool approvals
            // travel in `permission`.
            question: None,
            permission: state.permission.clone(),
            // The agent states each reading's window itself.
            model: None,
            turbo: self.turbo_live(&state),
        }
    }

    pub(crate) fn info(&self) -> droppen_sessions::ResidentInfo {
        self.state().into()
    }

    /// The session's Turbo as its process runs it now, for an agent that
    /// offers Turbo: what a client shows, rather than the transcript's last
    /// `config` record.
    fn turbo_live(&self, state: &State) -> Option<droppen_sessions::TurboLive> {
        if !state.turbo_offered {
            return None;
        }
        let word = self.word.lock().unwrap();
        Some(droppen_sessions::TurboLive {
            on: state.turbo,
            wanted: word.wanted,
            unavailable: word.unavailable,
            mode: droppen_http::openapi_ext::Nullable(current_mode(&state.options, state.modes.as_ref())),
        })
    }

    /// Stop the turn running, or the one a starting agent is about to run:
    /// sent while the message is on its way, the interrupt waits behind it in
    /// the channel, and the driver cancels the turn as soon as it starts it.
    /// Either way it names that turn, so it stops no other: not the next one,
    /// if the turn it meant ends before the driver reads it.
    pub(crate) fn interrupt(&self) -> bool {
        let state = self.shared.lock().unwrap();
        let turn = if state.active {
            state.turns
        } else if self.starting(&state) {
            state.turns + 1
        } else {
            return false;
        };
        self.tx.send(Cmd::Interrupt(turn)).is_ok()
    }

    pub(super) async fn queue_action(&self, id: &str, steer: bool) -> QueueOutcome {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::Queue { id: id.into(), steer, reply }).is_err() {
            return QueueOutcome::Unreachable;
        }
        rx.await.unwrap_or(QueueOutcome::Unreachable)
    }

    pub(super) async fn respond_permission(&self, request_id: &str, reply: PermissionReply, by: Option<String>) -> PermissionOutcome {
        let (respond, rx) = oneshot::channel();
        if self
            .tx
            .send(Cmd::RespondPermission {
                request_id: request_id.to_string(),
                reply,
                by,
                respond,
            })
            .is_err()
        {
            return PermissionOutcome::NoResident;
        }
        rx.await.unwrap_or(PermissionOutcome::NoResident)
    }
}

pub(crate) enum Cmd {
    /// A message, where it goes in the queue, the reply its sender waits for,
    /// and its count in [`Handle::in_flight`].
    Deliver(Message, Placement, oneshot::Sender<Sent>, InFlight),
    /// Stop the driver's turn by this number ([`State::turns`]) if it is the
    /// one in flight; a turn that is over is not stopped, and neither is one
    /// after it.
    Interrupt(u64),
    Queue {
        id: String,
        steer: bool,
        reply: oneshot::Sender<QueueOutcome>,
    },
    /// Deliver the user's permission decision for a pending `session/request_permission`.
    RespondPermission {
        request_id: String,
        reply: PermissionReply,
        by: Option<String>,
        respond: oneshot::Sender<PermissionOutcome>,
    },
    /// End the process if nothing is in flight — no turn, no queue, no message
    /// on its way; `false` when something is.
    Stop(oneshot::Sender<bool>),
    /// The session's word on Turbo, or its extra MCP servers, changed
    /// ([`Handle::pick`], [`Handle::refresh_mcp`]): look at them.
    Woken,
}

/// One `session/request_permission` currently awaiting the user's choice.
pub(super) struct OpenPermission {
    request_id: String,
    options: Vec<PermissionOption>,
    reply: oneshot::Sender<RequestPermissionOutcome>,
}

/// The agent process, leading a process group of its own: what it starts — a
/// helper, a language server, a shell it forked — is stopped with it.
pub(super) struct Process(Child);

impl Process {
    pub(super) fn new(child: Child) -> Self {
        Self(child)
    }

    /// The OS process id of the agent process while it is alive.
    pub(super) fn pid(&self) -> Option<u32> {
        self.0.id()
    }

    /// Wait up to `grace` for it to exit on its own, then [`Process::kill`] it
    /// — exited or not, while it is unreaped, so what it left running in its
    /// group goes too.
    pub(super) async fn end(&mut self, grace: Duration) {
        let deadline = Instant::now() + grace;
        while !self.exited() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.kill().await;
    }

    /// Whether it has exited, seen without reaping it: `waitid` with
    /// `WNOWAIT` leaves it a zombie, so its pid still names its group.
    fn exited(&self) -> bool {
        let Some(pid) = self.0.id() else { return true };
        // SAFETY: a zeroed `siginfo_t` is a valid out-parameter, and `waitid`
        // with `WNOHANG | WNOWAIT` on a child of this process only reads its
        // state.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let found = libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT);
            // macOS reports a stopped child here too: only an exit counts.
            found == 0 && info.si_pid() != 0 && matches!(info.si_code, libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED)
        }
    }

    /// Kill it and everything in its group, and reap it.
    pub(super) async fn kill(&mut self) {
        self.kill_group();
        let _ = tokio::time::timeout(KILL_WAIT, self.0.wait()).await;
    }

    /// `SIGKILL` its group. Only while it is unreaped: until then its pid, and
    /// so the group's id, cannot be anybody else's.
    fn kill_group(&self) {
        if let Some(pid) = self.0.id() {
            droppen_base::procs::signal_group(pid, libc::SIGKILL);
        }
    }
}

impl Drop for Process {
    /// A process dropped before it was reaped — by a check whose request was
    /// cancelled, or a session the server stopped with — takes its group with
    /// it.
    fn drop(&mut self) {
        self.kill_group();
    }
}

/// How long a killed agent is waited for.
const KILL_WAIT: Duration = Duration::from_secs(5);
/// How long the end of the agent's stderr is waited for once it is gone: a
/// failure is reported with what it said last, which can still be in the pipe.
const STDERR_SETTLE: Duration = Duration::from_secs(2);

/// The last [`STDERR_TAIL`] bytes the agent wrote to stderr.
#[derive(Clone)]
pub(super) struct StderrTail {
    kept: Arc<Mutex<Ring>>,
    /// `true` once stderr is closed.
    ended: tokio::sync::watch::Receiver<bool>,
}

/// The bytes [`StderrTail`] keeps.
#[derive(Debug, Default)]
struct Ring {
    bytes: VecDeque<u8>,
    /// Bytes were dropped off the front: the first line is the end of one.
    wrapped: bool,
}

impl Ring {
    fn push(&mut self, read: &[u8]) {
        self.bytes.extend(read);
        let excess = self.bytes.len().saturating_sub(STDERR_TAIL);
        if excess > 0 {
            self.bytes.drain(..excess);
            self.wrapped = true;
        }
    }

    /// The last few non-empty lines. A line the ring cut is left out: the
    /// start of a value it held is gone, so the rest of it could not be
    /// recognised to be redacted.
    fn text(&self) -> String {
        let bytes: Vec<u8> = self.bytes.iter().copied().collect();
        let text = String::from_utf8_lossy(&bytes);
        let whole = if self.wrapped {
            text.split_once('\n').map_or("", |(_, rest)| rest)
        } else {
            &text
        };
        let lines: Vec<&str> = whole.lines().filter(|line| !line.trim().is_empty()).collect();
        lines[lines.len().saturating_sub(8)..].join("\n")
    }
}

impl StderrTail {
    pub(super) fn follow(mut stderr: tokio::process::ChildStderr) -> Self {
        let (ended_tx, ended) = tokio::sync::watch::channel(false);
        let tail = Self {
            kept: Arc::default(),
            ended,
        };
        let kept = tail.kept.clone();
        tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            while let Ok(read) = stderr.read(&mut buffer).await {
                if read == 0 {
                    break;
                }
                kept.lock().unwrap().push(&buffer[..read]);
            }
            let _ = ended_tx.send(true);
        });
        tail
    }

    /// The last few non-empty lines.
    pub(super) fn text(&self) -> String {
        self.kept.lock().unwrap().text()
    }

    /// [`StderrTail::text`] once stderr is closed, or [`STDERR_SETTLE`] has
    /// passed: for a process that is gone, what it wrote last.
    pub(super) async fn settled(&self) -> String {
        let mut ended = self.ended.clone();
        let _ = tokio::time::timeout(STDERR_SETTLE, ended.wait_for(|ended| *ended)).await;
        self.text()
    }
}

/// Build an RFC 8089 `file://` URI for an absolute local path, percent-encoding
/// characters outside the unreserved/path-safe set.
pub(super) fn file_uri(path: &str) -> String {
    let mut encoded = String::with_capacity("file://".len() + path.len());
    encoded.push_str("file://");
    for &byte in path.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn file_display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.to_string())
}

/// Build ACP `session/prompt` content blocks matching what the agent declared
/// in `initialize.agentCapabilities.promptCapabilities`:
///
/// * Images -> `ContentBlock::Image` (base64 + mimeType + `file://` URI) when
///   `caps.image` is true and the image is valid PNG/JPEG/GIF/WebP within caps;
///   otherwise `ContentBlock::ResourceLink` plus a concise path fallback.
/// * Files -> `ContentBlock::Resource(TextResourceContents)` when
///   `caps.embedded_context` is true and the file is UTF-8 within caps;
///   otherwise `ContentBlock::ResourceLink` plus a concise path fallback.
/// * Escaped or hard-linked uploads fail loudly.
pub(super) async fn build_prompt_blocks(
    paths: &droppen_instance::paths::Paths,
    message: &Message,
    caps: &PromptCapabilities,
) -> Result<Vec<WireContentBlock>, String> {
    use droppen_provider::chat_attachments::{
        read_chat_image, read_chat_text_file, ChatAttachmentError, MAX_IMAGE_TOTAL_BYTES,
    };

    if message.images.is_empty() && message.files.is_empty() {
        return Ok(vec![WireContentBlock::Text(TextContent::new(message.text.clone()))]);
    }

    let mut extra_blocks = Vec::new();
    let mut fallback_paths = Vec::new();
    let mut image_total = 0u64;
    let mut text_total = 0u64;

    for path in &message.images {
        let uri = file_uri(path);
        if caps.image {
            match read_chat_image(paths, path).await {
                Ok(img) if image_total.saturating_add(img.raw_len) <= MAX_IMAGE_TOTAL_BYTES => {
                    image_total = image_total.saturating_add(img.raw_len);
                    extra_blocks.push(WireContentBlock::Image(
                        ImageContent::new(img.data, img.media_type).uri(uri),
                    ));
                    continue;
                }
                Err(error @ (ChatAttachmentError::OutsideUploads | ChatAttachmentError::HardLinked { .. })) => {
                    return Err(error.to_string());
                }
                Ok(_) | Err(_) => {}
            }
        }
        extra_blocks.push(WireContentBlock::ResourceLink(ResourceLink::new(file_display_name(path), uri)));
        fallback_paths.push(path.clone());
    }

    for path in &message.files {
        let uri = file_uri(path);
        if caps.embedded_context {
            match read_chat_text_file(paths, path, &mut text_total).await {
                Ok(content) => {
                    extra_blocks.push(WireContentBlock::Resource(EmbeddedResource::new(
                        EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(content, uri)),
                    )));
                    continue;
                }
                Err(error @ (ChatAttachmentError::OutsideUploads | ChatAttachmentError::HardLinked { .. })) => {
                    return Err(error.to_string());
                }
                Err(_) => {}
            }
        }
        extra_blocks.push(WireContentBlock::ResourceLink(ResourceLink::new(file_display_name(path), uri)));
        fallback_paths.push(path.clone());
    }

    let text = if fallback_paths.is_empty() {
        message.text.clone()
    } else {
        let list = fallback_paths
            .iter()
            .map(|path| format!("- {path}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("{}\n\n[{} attached file(s):]\n{list}", message.text, fallback_paths.len())
    };
    let mut blocks = Vec::with_capacity(1 + extra_blocks.len());
    if !text.is_empty() || extra_blocks.is_empty() {
        blocks.push(WireContentBlock::Text(TextContent::new(text)));
    }
    blocks.extend(extra_blocks);
    Ok(blocks)
}

/// The transcript file, opened for appending.
pub(super) struct Transcript {
    file: tokio::fs::File,
}

impl Transcript {
    pub(super) async fn open(path: &Path) -> std::io::Result<Self> {
        let file = tokio::fs::OpenOptions::new().create(true).append(true).open(path).await?;
        Ok(Self { file })
    }

    /// Append records. They are in the file when this returns: the feed is
    /// poked, or the session seen gone, right after, and whoever reads the
    /// transcript then must find them. A failed write is logged and the turn
    /// goes on: losing a line of the view is better than stopping the work it
    /// describes.
    pub(super) async fn append(&mut self, records: &[Value]) {
        if records.is_empty() {
            return;
        }
        let mut text = String::new();
        for record in records {
            text.push_str(&record.to_string());
            text.push('\n');
        }
        // A tokio file's write only hands the bytes to a blocking task; the
        // flush waits for that write to finish.
        let written = async {
            self.file.write_all(text.as_bytes()).await?;
            self.file.flush().await
        };
        if let Err(error) = written.await {
            tracing::warn!(%error, "cannot write an ACP transcript");
        }
    }
}

/// Why a message's model or effort was not set.
enum Unset {
    /// The agent has no such value, or refused it: the message fails, and the
    /// session goes on.
    Refused(String),
    /// The agent did not answer: the message fails, and the agent is taken for
    /// dead.
    Silent(String),
}

pub(super) struct Driver {
    pub(super) runs: Arc<super::AcpRuns>,
    /// The agent the session runs on, as it was configured when this process
    /// started.
    pub(super) agent: AcpAgent,
    /// This server's id for the session: what the feed, the receipts and the
    /// session row know it by.
    pub(super) id: String,
    /// The agent's id for it: what every request to the agent names, and what
    /// its notifications carry.
    pub(super) agent_session: String,
    pub(super) process: Process,
    pub(super) conn: Conn,
    pub(super) client: Arc<Client>,
    pub(super) stderr: StderrTail,
    pub(super) transcript: Transcript,
    pub(super) translator: Translator,
    pub(super) state: State,
    pub(super) shared: Arc<Mutex<State>>,
    pub(super) rx: mpsc::UnboundedReceiver<Cmd>,
    /// Incoming `session/request_permission` requests from the ACP client task.
    pub(super) perm_rx: mpsc::UnboundedReceiver<IncomingPermission>,
    /// Permission prompts this session is currently blocked on, oldest first.
    pub(super) pending_permissions: Vec<OpenPermission>,
    /// Its handle's count of messages on their way ([`Handle::deliver`]).
    pub(super) in_flight: Arc<AtomicUsize>,
    /// Its handle's [`Handle::retire`].
    pub(super) retire: Arc<AtomicBool>,
    /// A cancel was sent for the turn in flight.
    pub(super) interrupted: bool,
    /// When the cancel was sent, for escalating to process termination if the
    /// agent ignores `session/cancel`.
    pub(super) interrupt_since: Option<Instant>,
    /// The model, effort and permission mode the transcript last recorded the
    /// session running on, so a `config` record is written only when they change.
    pub(super) recorded_choice: Option<(Option<String>, Option<String>, Option<String>)>,
    /// Where the session runs: where a restart reopens it.
    pub(super) workdir: PathBuf,
    /// What the session's picks say of Turbo; its handle's, shared.
    pub(super) word: Arc<Mutex<TurboWord>>,
    /// Whether an async idle guard (running terminal or non-MCP child) recently
    /// blocked retirement, so a full grace period runs once it clears.
    pub(super) was_blocked_by_async_guard: bool,
    /// Sorted PIDs of non-MCP children that last logged an idle-exit deferral.
    pub(super) last_child_block_pids: Option<Vec<u32>>,
    /// When this idle ACP agent was first continuously blocked solely by
    /// startup-era non-MCP child processes (N3 hard fallback ceiling).
    pub(super) child_block_since: Option<Instant>,
    /// Descendants already alive before the first turn; only these are eligible
    /// for the fallback ceiling (N3).
    pub(super) startup_children: Option<droppen_provider::children::StartupChildren>,
    /// Whether `startup_children` has been captured for the current process.
    pub(super) startup_children_captured: bool,
    /// Short retry deadline when all shared idle-retirement semaphore permits
    /// are busy (L12).
    pub(super) idle_retire_backoff: Option<tokio::time::Instant>,
    /// What keeps the tokens this process's extra MCP servers were given
    /// good; dropped with the process, which ends them.
    pub(super) mcp_lease: Option<Arc<dyn droppen_provider::McpLease>>,
    /// Its handle's [`Handle::refresh_mcp`].
    pub(super) mcp_refresh: Arc<AtomicBool>,
}

impl Driver {
    fn publish(&mut self) {
        *self.shared.lock().unwrap() = self.state.clone();
        self.runs.host.poke_feed(Source::Acp, &self.id);
    }

    /// Nothing to do: no turn, no queue, no message on its way, and no pending permission.
    fn idle(&self) -> bool {
        !self.state.active
            && self.state.queue.is_empty()
            && self.in_flight.load(Ordering::Acquire) == 0
            && self.pending_permissions.is_empty()
    }

    /// Atomically notify status tracking (`Alerts::retired`), remove this
    /// driver's handle from `acp_servers`, and close its inbox ONLY if nothing
    /// is in flight, queued, or waiting on permission/agent events (L4 + L5).
    /// Returns `false` if a concurrent send, permission prompt, or agent event
    /// arrived first.
    fn leave_if_idle(&mut self) -> bool {
        let key = self.runs.host.key_of(Source::Acp, &self.id);
        // Step 1: Under `acp_servers` lock, verify idle/empty, mark handle
        // retiring (so `visible()`/`has_resident()` stays true until step 3),
        // and close `rx`. Never invoke `alerts.retired` while holding
        // `acp_servers` to avoid lock-order inversion with `agent_status.tracker()` (N1).
        let claimed = {
            let servers = self.runs.acp_servers.lock().unwrap();
            if !self.idle()
                || !self.rx.is_empty()
                || !self.perm_rx.is_empty()
                || !self.conn.events.is_empty()
            {
                false
            } else {
                if let Some(handle) = servers.get(&key).filter(|h| h.shares(&self.shared)) {
                    handle.leaving.store(true, Ordering::Release);
                    handle.retire();
                }
                self.rx.close();
                true
            }
        };
        if !claimed {
            return false;
        }
        // Step 2: Notify status tracking with ZERO provider locks held (N1 + L5).
        if let Some(alerts) = self.runs.host.alerts.get() {
            alerts.retired(Source::Acp, &self.id);
        }
        // Step 3: Clear `leaving` and remove our handle from `acp_servers` if
        // no concurrent send has already replaced it with a fresh process.
        let mut servers = self.runs.acp_servers.lock().unwrap();
        if let Some(handle) = servers.get(&key).filter(|handle| handle.shares(&self.shared)) {
            handle.leaving.store(false, Ordering::Release);
            servers.remove(&key);
        }
        true
    }

    /// Next wakeup time for the post-turn idle-exit timer.
    ///
    /// Wakes immediately on `policy_rx.changed()`, and caps idle sleeps at 30s
    /// when no env override is active so cross-process `config.db` edits take
    /// effect within ~30–60s without per-session SQLite polling (N5 + R3-E).
    fn next_idle_deadline(&self, idle_since: Instant) -> Option<tokio::time::Instant> {
        if !self.idle() || self.state.preparing || self.wants_turbo() != self.state.turbo {
            return None;
        }
        if let Some(backoff) = self.idle_retire_backoff {
            return Some(backoff);
        }
        match self.runs.effective_idle_grace(&self.id) {
            Some(after) => {
                let target = tokio::time::Instant::from_std(idle_since + after);
                let capped = if !self.runs.has_idle_env_override() {
                    target.min(tokio::time::Instant::now() + droppen_provider::idle_exit::CROSS_PROCESS_CACHE_TTL)
                } else {
                    target
                };
                Some(capped)
            }
            None if !self.runs.is_idle_disabled_by_env() => {
                Some(tokio::time::Instant::now() + droppen_provider::idle_exit::CROSS_PROCESS_CACHE_TTL)
            }
            None => None,
        }
    }

    /// Check whether this idle ACP agent may retire now; if so, remove its
    /// handle atomically, notify status tracking (`Alerts::retired`), shut
    /// down gracefully without clearing Turbo, and return `true`.
    async fn try_idle_exit(&mut self, idle_since: &mut Instant) -> bool {
        self.idle_retire_backoff = None;
        if !self.idle() || self.state.preparing || self.wants_turbo() != self.state.turbo {
            self.child_block_since = None;
            return false;
        }
        let Some(after) = self.runs.effective_idle_grace(&self.id) else {
            return false;
        };
        if idle_since.elapsed() < after {
            return false;
        }
        if self.client.has_running_terminals() {
            self.child_block_since = None;
            self.was_blocked_by_async_guard = true;
            *idle_since = Instant::now();
            return false;
        }
        // L12 + R3-D: acquire the shared idle-retirement permit BEFORE running
        // async MCP/TOML/ps probes so a large batch of idle sessions staggers
        // cleanly without a probe storm; dropped immediately if a guard blocks.
        let _retire_permit = match self.runs.host.retire_semaphore().clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                self.idle_retire_backoff =
                    Some(tokio::time::Instant::now() + droppen_provider::idle_exit::retire_backoff(&self.id));
                return false;
            }
        };
        let pid = self.process.pid().unwrap_or(0);
        // M3 + L11: include workspace `.mcp.json`, known user-level MCP configs
        // for preset agents (Gemini, Antigravity, Claude, Codex), and
        // host-injected MCP servers (`McpSpec::from_stdio_server`).
        let home = &self.runs.host.paths.home;
        let json_files = vec![
            self.workdir.join(".mcp.json"),
            home.join(".gemini").join("settings.json"),
            home.join(".gemini").join("antigravity").join("mcp_config.json"),
            home.join(".claude.json"),
            home.join(".config").join("claude").join("mcp.json"),
        ];
        let mut extra_specs: Vec<droppen_provider::children::McpSpec> = self
            .runs
            .decoration
            .mcp_servers(Source::Acp, &self.id)
            .await
            .iter()
            .chain(&self.runs.decoration.extra_mcp_specs(&self.agent.id).await)
            .map(droppen_provider::children::McpSpec::from_stdio_server)
            .collect();
        let codex_toml = home.join(".codex").join("config.toml");
        if codex_toml.is_file() {
            let codex_specs = tokio::task::spawn_blocking(move || {
                droppen_provider::children::collect_mcp_specs_from_codex_toml(&codex_toml)
            })
            .await
            .unwrap_or_default();
            extra_specs.extend(codex_specs);
        }
        match droppen_provider::children::list_non_mcp_descendants_since(
            &self.runs.process_cache,
            pid,
            json_files,
            &extra_specs,
            *idle_since,
        )
        .await
        {
            Ok(list) if list.is_empty() => {
                self.last_child_block_pids = None;
                self.child_block_since = None;
            }
            Ok(list) => {
                // N3: only pre-first-turn startup children are eligible for the
                // fallback ceiling; turn-spawned background commands are never
                // terminated by idle exit.
                let all_startup = self
                    .startup_children
                    .as_ref()
                    .is_some_and(|startup| startup.all_are_startup(&list));
                let ceiling_reached = if all_startup {
                    let blocked_since = *self.child_block_since.get_or_insert_with(Instant::now);
                    self.runs
                        .child_block_max_hold()
                        .and_then(|cap| (blocked_since.elapsed() >= cap).then_some((cap, blocked_since.elapsed())))
                } else {
                    self.child_block_since = None;
                    None
                };
                let summary = list
                    .iter()
                    .map(|c| c.safe_label())
                    .collect::<Vec<_>>()
                    .join("; ");
                if let Some((cap, blocked_for)) = ceiling_reached {
                    tracing::warn!(
                        session = %self.id,
                        agent = %self.agent.id,
                        ?blocked_for,
                        children = %summary,
                        "idle startup child-block ceiling reached; retiring idle ACP agent"
                    );
                    let notice = droppen_provider::children::format_child_ceiling_notice(cap, &summary);
                    self.transcript.append(&[Record::Notice { message: &notice }.stamped()]).await;
                    self.runs.host.record_notice(Source::Acp, &self.id, notice);
                    self.was_blocked_by_async_guard = false;
                    self.last_child_block_pids = None;
                    self.child_block_since = None;
                } else {
                    let pids: Vec<u32> = list.iter().map(|c| c.pid).collect();
                    if self.last_child_block_pids.as_deref() != Some(pids.as_slice()) {
                        self.last_child_block_pids = Some(pids);
                        tracing::info!(
                            session = %self.id,
                            agent = %self.agent.id,
                            children = %summary,
                            "keeping idle ACP agent alive because non-MCP child processes are running"
                        );
                    }
                    self.was_blocked_by_async_guard = true;
                    *idle_since = Instant::now();
                    return false;
                }
            }
            Err(()) => {
                // Fail closed when the process table cannot be read (never overridden by ceiling).
                self.child_block_since = None;
                self.was_blocked_by_async_guard = true;
                *idle_since = Instant::now();
                return false;
            }
        }
        if self.was_blocked_by_async_guard {
            self.was_blocked_by_async_guard = false;
            *idle_since = Instant::now();
            return false;
        }
        if !self.leave_if_idle() {
            return false;
        }
        tracing::info!(
            session = %self.id,
            agent = %self.agent.id,
            idle_for = ?idle_since.elapsed(),
            "retiring an idle ACP agent"
        );
        self.exit_idle().await;
        self.runs.host.announce(Source::Acp, &self.id);
        true
    }

    pub(super) async fn run(mut self) {
        let mut idle_since = Instant::now();
        let mut policy_rx = droppen_provider::idle_exit::subscribe();
        loop {
            if self.idle() && self.retire.load(Ordering::Acquire) {
                // The handle stays, closed, so the session row still says how
                // the last turn ended; the next message starts a new process.
                self.exit().await;
                return;
            }
            // Its extra MCP servers are to be given anew and it has nothing to
            // do: it ends as an idle process does, its Turbo kept for the next
            // message, which starts one with them; a message that comes as it
            // goes is taken by the next process, or keeps this one
            // ([`Driver::leave_if_idle`]). Not while a terminal it started runs
            // (a dev server, a watcher): then the next turn starts it anew
            // first ([`Driver::respawn`]).
            if self.idle() && self.mcp_due() && !self.client.has_running_terminals() && self.leave_if_idle() {
                self.exit_idle().await;
                self.runs.host.announce(Source::Acp, &self.id);
                return;
            }
            // Between turns, before the next one: a Turbo switch the latest
            // word asks for, picks that came during a start or a restart
            // included, or new tokens for the extra MCP servers (their set
            // changed, or the bridges' tokens expired). Never a turn cut
            // short for it. A process that is retiring goes into Turbo only
            // by its replacement; but it never keeps the flag for a queued
            // turn once Turbo is left ([`Driver::respawn`] restarts it as
            // configured now).
            while !self.state.active && (self.wants_turbo() != self.state.turbo || (self.mcp_due() && !self.state.queue.is_empty())) {
                let leaving = self.state.turbo && !self.wants_turbo();
                if !leaving && self.retire.load(Ordering::Acquire) {
                    break;
                }
                if let Err(error) = self.respawn().await {
                    self.died(&error.to_string()).await;
                    return;
                }
                idle_since = Instant::now();
                if self.retire.load(Ordering::Acquire) && !leaving {
                    break;
                }
            }
            if !self.state.active {
                if let Some(message) = self.state.queue.pop_front() {
                    // Off the queue and not yet a turn: published as starting,
                    // so the session is not idle while the message's model or
                    // effort is set, and a Stop is for the turn it starts.
                    self.state.preparing = true;
                    self.child_block_since = None;
                    self.idle_retire_backoff = None;
                    self.publish();
                    if let Err(error) = self.submit(message).await {
                        self.died(&error.to_string()).await;
                        return;
                    }
                    idle_since = Instant::now();
                }
            }
            let idle_deadline = self.next_idle_deadline(idle_since);
            let interrupt_deadline = self.interrupt_since.map(|at| at + self.runs.host.interrupt_step);
            let mut reset_idle = true;
            tokio::select! {
                event = self.conn.events.recv() => match event {
                    Some(Event::Update(notification)) => {
                        if notification.session_id == self.agent_session {
                            match &notification.update {
                                SessionUpdate::ConfigOptionUpdate(update) => {
                                    self.options_changed(update.options());
                                    self.publish();
                                }
                                SessionUpdate::CurrentModeUpdate(update) => {
                                    self.state.current_mode_changed(&update.current_mode_id);
                                    self.publish();
                                }
                                _ => {}
                            }
                            let records = self.translator.update(&notification.update);
                            if !records.is_empty() {
                                self.transcript.append(&records).await;
                                self.runs.host.poke_feed(Source::Acp, &self.id);
                            }
                        }
                    }
                    Some(Event::Prompted(result)) => self.prompted(result).await,
                    Some(Event::Closed) | None => {
                        self.died(&format!("{} exited", self.agent.name)).await;
                        return;
                    }
                },
                Some(incoming) = self.perm_rx.recv() => {
                    self.open_permission(incoming);
                }
                cmd = self.rx.recv() => match cmd {
                    Some(Cmd::Stop(reply)) => {
                        let idle = self.idle();
                        if idle {
                            self.exit().await;
                        }
                        let _ = reply.send(idle);
                        if idle {
                            return;
                        }
                    }
                    Some(cmd) => {
                        if let Err(error) = self.command(cmd).await {
                            self.died(&error.to_string()).await;
                            return;
                        }
                    }
                    None => {
                        self.exit().await;
                        return;
                    }
                },
                Ok(()) = policy_rx.changed() => {
                    // Settings or pin state changed; recompute deadline on next
                    // iteration without resetting `idle_since`.
                    reset_idle = false;
                }
                _ = async {
                    if let Some(deadline) = idle_deadline {
                        tokio::time::sleep_until(deadline).await;
                    }
                }, if idle_deadline.is_some() => {
                    if self.try_idle_exit(&mut idle_since).await {
                        return;
                    }
                    reset_idle = false;
                }
                _ = async {
                    if let Some(deadline) = interrupt_deadline {
                        tokio::time::sleep_until(deadline.into()).await;
                    }
                }, if self.state.active && interrupt_deadline.is_some() => {
                    self.died(&format!("{} did not stop after cancel; terminated", self.agent.name)).await;
                    return;
                }
            }
            if reset_idle {
                idle_since = Instant::now();
            }
        }
    }

    async fn command(&mut self, cmd: Cmd) -> Result<(), InjectError> {
        match cmd {
            Cmd::Deliver(message, placement, reply, counted) => {
                let queued = self.state.active || !self.state.queue.is_empty();
                // The queue holds only what waits: the message a turn runs is
                // off it, so its head is the next message taken.
                let at = placement.index(0, self.state.queue.len());
                self.state.queue.insert(at, message);
                // The turn it lands behind, and in this same step, so that a
                // turn ending meanwhile cannot hand the stop to this message's
                // own. One already being cancelled is left to that cancel.
                let interrupted = placement.interrupt && self.state.active;
                self.publish();
                // In the queue now, where the session's row and its busyness see it.
                drop(counted);
                let _ = reply.send(Sent {
                    queued,
                    position: queued.then_some(at + 1),
                    interrupted,
                });
                if interrupted && !self.interrupted {
                    self.cancel_turn().await?;
                }
            }
            Cmd::Interrupt(turn) => {
                if self.state.active && self.state.turns == turn {
                    if !self.interrupted {
                        self.cancel_turn().await?;
                    } else {
                        // A second Stop while already cancelling escalates immediately
                        // to process termination via `died()`.
                        return Err(InjectError::message(format!("{} stopped by force", self.agent.name)));
                    }
                }
            }
            Cmd::RespondPermission {
                request_id,
                reply,
                by,
                respond,
            } => {
                let outcome = self.respond_permission(&request_id, reply, by);
                let _ = respond.send(outcome);
            }
            Cmd::Queue { id, steer, reply } => {
                let Some(index) = self.state.queue.iter().position(|message| message.id == id) else {
                    let _ = reply.send(QueueOutcome::Unknown);
                    return Ok(());
                };
                if steer {
                    let _ = reply.send(QueueOutcome::Refused {
                        reason: format!("{} takes the next message when the turn in flight ends", self.agent.name),
                    });
                    return Ok(());
                }
                let dropped = self.state.queue.remove(index).expect("an index the queue just gave");
                self.publish();
                self.runs
                    .host.note_receipt(Source::Acp, &self.id, &dropped.id, droppen_sessions::delivery::ReceiptStatus::Failed);
                let _ = reply.send(QueueOutcome::Done);
            }
            // Acted on at the top of the loop.
            Cmd::Woken => {}
            Cmd::Stop(_) => unreachable!("handled by the loop"),
        }
        Ok(())
    }

    /// Ask the agent to end the turn in flight, and start the clock on it.
    async fn cancel_turn(&mut self) -> Result<(), InjectError> {
        self.interrupted = true;
        self.interrupt_since = Some(Instant::now());
        // ACP requires cancelling all pending permission requests when
        // sending session/cancel so the agent unblocks promptly.
        self.cancel_permissions();
        self.conn.cancel(&self.agent_session).await
    }

    async fn submit(&mut self, message: Message) -> Result<(), InjectError> {
        if !self.startup_children_captured {
            self.startup_children_captured = true;
            if let Some(pid) = self.process.pid() {
                self.startup_children = droppen_provider::children::capture_startup_children(
                    &self.runs.process_cache,
                    pid,
                )
                .await;
            }
        }
        self.transcript
            .append(&[Record::User {
                text: &message.text,
                images: &message.images,
                files: &message.files,
            }
            .stamped()])
            .await;
        if let Err(unset) = self.configure(&message).await {
            // The turn never starts: the session would have run on a model or
            // at an effort nobody asked for.
            self.runs
                .host.note_receipt(Source::Acp, &self.id, &message.id, droppen_sessions::delivery::ReceiptStatus::Failed);
            return match unset {
                Unset::Refused(reason) => {
                    let said = self.redact(&reason);
                    self.transcript.append(&[Record::Error { message: &said }.stamped()]).await;
                    self.start_turn();
                    self.end_turn(Some(said), false);
                    Ok(())
                }
                // Said once, by `died`, which this ends in: the turn it ends
                // with the end of the agent's stderr, and the queue behind it.
                Unset::Silent(reason) => {
                    self.start_turn();
                    Err(InjectError::message(reason))
                }
            };
        }
        self.record_choice().await;
        let caps = self.conn.prompt_capabilities();
        let content = match build_prompt_blocks(&self.runs.host.paths, &message, &caps).await {
            Ok(content) => content,
            Err(reason) => {
                self.runs
                    .host
                    .note_receipt(Source::Acp, &self.id, &message.id, droppen_sessions::delivery::ReceiptStatus::Failed);
                let said = self.redact(&reason);
                self.transcript.append(&[Record::Error { message: &said }.stamped()]).await;
                self.start_turn();
                self.end_turn(Some(said), false);
                return Ok(());
            }
        };
        if let Err(error) = self.conn.prompt(&self.agent_session, content).await {
            // The prompt did not reach the agent, so the turn never started:
            // the message failed, and `died`, which this ends in, says so
            // once, as for a switch it never answered.
            self.runs
                .host
                .note_receipt(Source::Acp, &self.id, &message.id, droppen_sessions::delivery::ReceiptStatus::Failed);
            self.start_turn();
            return Err(error);
        }
        self.runs
            .host.note_receipt(Source::Acp, &self.id, &message.id, droppen_sessions::delivery::ReceiptStatus::Sent);
        self.start_turn();
        Ok(())
    }

    /// Mark a turn as started, on the row and in the mirror.
    fn start_turn(&mut self) {
        let now = iso8601(SystemTime::now());
        self.interrupted = false;
        self.state.active = true;
        self.state.preparing = false;
        self.state.turns += 1;
        self.state.turn_started_at = Some(now.clone());
        self.state.injection = Some(Injection {
            state: InjectionRunState::Running,
            error: droppen_http::openapi_ext::Nullable(None),
            interrupted: false,
            started_at: now,
            finished_at: droppen_http::openapi_ext::Nullable(None),
        });
        self.publish();
    }

    /// Set the session's model, effort and permission mode to what the message
    /// picked, where they differ: `session/set_config_option` (or legacy
    /// `session/set_mode`), answered within [`CONFIG_TIMEOUT`].
    async fn configure(&mut self, message: &Message) -> Result<(), Unset> {
        let name = self.agent.name.clone();
        let mut model_switched = false;
        if let Some(wanted) = message.model.as_deref() {
            let Some(option) = option_for(&self.state.options, category::MODEL).cloned() else {
                return Err(Unset::Refused(format!("{name} offers no model to choose")));
            };
            if option.current_value.as_deref() != Some(wanted) {
                if !option.accepts(wanted) {
                    return Err(Unset::Refused(format!(
                        "{name} has no model \"{wanted}\"; it offers {}",
                        crate::offered_values(&option)
                    )));
                }
                self.set_option(&name, "model", &option.id, wanted).await?;
                model_switched = true;
            }
        }
        if let Some(wanted) = message.effort.as_deref() {
            if let Err(unset) = self.set_effort(&name, wanted, model_switched).await {
                if model_switched {
                    // The switch it did make is what the session runs on now.
                    self.record_choice().await;
                }
                return Err(unset);
            }
        }
        if let Some(picked) = message.permission.as_deref() {
            if crate::turbo::is(picked) {
                // The process already runs with the flag, or without it after
                // a failed try ([`Driver::respawn`]); with it, the agent's own
                // mode is Turbo's — which a mode that will not set leaves the
                // session in Turbo for: the flag is what Turbo is.
                if let Some(skip) = self.skip().filter(|_| self.state.turbo) {
                    match self.set_permission_mode(&name, skip.mode).await {
                        Ok(()) => {}
                        Err(Unset::Refused(reason)) => self.turbo_mode_failed(&reason).await,
                        // An agent that does not answer is taken for dead, as
                        // on every other switch.
                        Err(silent @ Unset::Silent(_)) => return Err(silent),
                    }
                }
            } else {
                self.set_permission_mode(&name, picked).await?;
            }
        }
        // Published with the turn's start or its failure, not here: the session
        // reads as starting in between ([`State::preparing`]).
        Ok(())
    }

    /// Set the session's effort to `wanted`, where it differs, on the ladder of
    /// the model it now runs: a model switch (`model_switched`) may have
    /// narrowed that ladder, or taken it away. Never another rung than the one
    /// asked for: the turn would run at an effort nobody picked.
    async fn set_effort(&mut self, name: &str, wanted: &str, model_switched: bool) -> Result<(), Unset> {
        let model = option_for(&self.state.options, category::MODEL).and_then(|option| option.current_value.clone());
        match option_for(&self.state.options, category::THOUGHT_LEVEL).cloned() {
            Some(option) if !option.accepts(wanted) => {
                let efforts: Vec<String> = option.values().iter().map(|value| value.value.clone()).collect();
                Err(Unset::Refused(match model.as_deref() {
                    Some(model) => crate::no_effort(name, wanted, model, &efforts),
                    None => format!("{name} has no effort \"{wanted}\"; it offers {}", crate::offered_values(&option)),
                }))
            }
            Some(option) => {
                if option.current_value.as_deref() != Some(wanted) {
                    self.set_option(name, "effort", &option.id, wanted).await?;
                }
                Ok(())
            }
            None => Err(Unset::Refused(match model.as_deref().filter(|_| model_switched) {
                Some(model) => crate::no_effort(name, wanted, model, &[]),
                None => format!("{name} offers no effort to choose"),
            })),
        }
    }

    /// Set the session's permission mode to `wanted`, where it differs:
    /// `session/set_config_option` on its `mode` option, or legacy
    /// `session/set_mode`.
    async fn set_permission_mode(&mut self, name: &str, wanted: &str) -> Result<(), Unset> {
        if let Some(option) = option_for(&self.state.options, category::MODE).cloned() {
            if option.current_value.as_deref() != Some(wanted) {
                if !option.accepts(wanted) {
                    return Err(Unset::Refused(format!("{name} has no permission mode \"{wanted}\"")));
                }
                self.set_option(name, "permission mode", &option.id, wanted).await?;
            }
        } else if let Some(modes) = self.state.modes.clone() {
            if modes.current_mode_id != wanted {
                if !modes.accepts(wanted) {
                    return Err(Unset::Refused(format!("{name} has no permission mode \"{wanted}\"")));
                }
                self.set_mode(name, wanted).await?;
            }
        } else {
            return Err(Unset::Refused(format!("{name} offers no permission mode to choose")));
        }
        Ok(())
    }

    async fn set_option(&mut self, name: &str, what: &str, option_id: &str, wanted: &str) -> Result<(), Unset> {
        let switched = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_config_option(&self.agent_session, option_id, wanted)).await;
        let options = match switched {
            Ok(Ok(options)) => options,
            Ok(Err(error)) => return Err(Unset::Refused(format!("{name} did not switch its {what} to {wanted}: {error}"))),
            Err(_) => {
                return Err(Unset::Silent(format!(
                    "{name} did not answer a switch of its {what} to {wanted} within {}s; it was stopped",
                    CONFIG_TIMEOUT.as_secs()
                )))
            }
        };
        if options.is_empty() {
            // An agent that answers without the list: the value it took.
            if let Some(changed) = self.state.options.iter_mut().find(|candidate| candidate.id == option_id) {
                changed.current_value = Some(wanted.to_string());
            }
            self.state.sync_modes_from_options();
        } else {
            self.options_changed(options);
        }
        Ok(())
    }

    async fn set_mode(&mut self, name: &str, wanted: &str) -> Result<(), Unset> {
        let switched = tokio::time::timeout(CONFIG_TIMEOUT, self.conn.set_mode(&self.agent_session, wanted)).await;
        match switched {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                return Err(Unset::Refused(format!(
                    "{name} did not switch its permission mode to {wanted}: {error}"
                )))
            }
            Err(_) => {
                return Err(Unset::Silent(format!(
                    "{name} did not answer a switch of its permission mode to {wanted} within {}s; it was stopped",
                    CONFIG_TIMEOUT.as_secs()
                )))
            }
        }
        self.state.current_mode_changed(wanted);
        Ok(())
    }

    /// The session's options as the agent now reports them.
    fn options_changed(&mut self, options: Vec<ConfigOption>) {
        self.state.options = options;
        self.state.sync_modes_from_options();
    }

    /// Write down which model, effort and permission mode the session runs on,
    /// when that is news: what the composer shows for a session it reopens. A
    /// value the model list would leave out ([`super::AcpRuns::acp_id_shown`])
    /// is left out here too.
    async fn record_choice(&mut self) {
        let current = |category: &str| {
            option_for(&self.state.options, category)
                .and_then(|option| option.current_value.clone())
                .filter(|value| self.runs.acp_id_shown(value))
        };
        // A process with the skip-all flag runs in Turbo, whatever its mode.
        let permission = if self.state.turbo {
            Some(crate::turbo::ID.to_string())
        } else {
            current_mode(&self.state.options, self.state.modes.as_ref())
                .filter(|value| droppen_provider::models::valid_permission(value) && self.runs.acp_id_shown(value))
        };
        let choice = (current(category::MODEL), current(category::THOUGHT_LEVEL), permission);
        if choice == (None, None, None) || self.recorded_choice.as_ref() == Some(&choice) {
            return;
        }
        self.transcript
            .append(&[Record::Config {
                model: choice.0.as_deref(),
                effort: choice.1.as_deref(),
                permission: choice.2.as_deref(),
            }
            .stamped()])
            .await;
        self.recorded_choice = Some(choice);
    }

    /// The turn in flight ended: say how, in the transcript and on the row.
    async fn prompted(&mut self, result: Result<crate::protocol::PromptResponse, String>) {
        if !self.state.active {
            return;
        }
        let mut records = self.translator.flush();
        let (error, cancelled) = match result {
            Ok(response) => {
                let stop = response.stop_reason.as_str();
                records.push(Record::TurnEnd { stop_reason: stop }.stamped());
                (None, stop == "cancelled")
            }
            Err(error) => {
                let message = self.redact(&error);
                records.push(Record::Error { message: &message }.stamped());
                (Some(message), false)
            }
        };
        self.transcript.append(&records).await;
        let interrupted = cancelled || (self.interrupted && error.is_some());
        self.end_turn(error, interrupted);
    }

    fn end_turn(&mut self, error: Option<String>, interrupted: bool) {
        self.cancel_permissions();
        self.interrupted = false;
        self.interrupt_since = None;
        self.state.active = false;
        self.state.turn_started_at = None;
        let started_at = self
            .state
            .injection
            .as_ref()
            .map(|injection| injection.started_at.clone())
            .unwrap_or_else(|| iso8601(SystemTime::now()));
        let outcome = if error.is_some() || interrupted {
            InjectionRunState::Failed
        } else {
            InjectionRunState::Ok
        };
        self.state.injection = Some(Injection {
            state: outcome,
            error: droppen_http::openapi_ext::Nullable(error.clone()),
            interrupted,
            started_at,
            finished_at: droppen_http::openapi_ext::Nullable(Some(iso8601(SystemTime::now()))),
        });
        self.publish();
        if let Some(alerts) = self.runs.host.alerts.get() {
            alerts.turn(
                self.runs.host.paths.clone(),
                Source::Acp,
                self.id.clone(),
                outcome,
                error,
                interrupted,
                self.runs.host.driver_states_of(&*self.runs),
            );
        }
    }

    /// What the agent said, fit to be stored and shown.
    fn redact(&self, text: &str) -> String {
        self.runs.redact_acp(&self.agent, text)
    }

    /// The process went away, or stopped answering: say so, and fail what
    /// was waiting for it.
    async fn died(&mut self, reason: &str) {
        self.cancel_permissions();
        self.turbo_gone().await;
        self.client.kill_all();
        self.process.kill().await;
        let tail = self.stderr.settled().await;
        let message = self.redact(&if tail.is_empty() {
            reason.to_string()
        } else {
            format!("{reason}\n{tail}")
        });
        tracing::warn!(session = %self.id, agent = %self.agent.id, error = %message, "the agent process for this session is gone");
        let mut records = self.translator.flush();
        if self.state.active || !self.state.queue.is_empty() {
            records.push(Record::Error { message: &message }.stamped());
        }
        self.transcript.append(&records).await;
        for dropped in std::mem::take(&mut self.state.queue) {
            self.runs
                .host.note_receipt(Source::Acp, &self.id, &dropped.id, droppen_sessions::delivery::ReceiptStatus::Failed);
        }
        if self.state.active {
            let interrupted = self.interrupted;
            self.end_turn(Some(message), interrupted);
        } else {
            self.publish();
        }
        // The handle stays in the map with its sender closed, so the session
        // row still says how the last turn ended; the next message replaces it.
        self.rx.close();
    }

    /// End the process politely: an ACP agent over stdio exits when its input
    /// closes. Used for explicit stops (archive / agent reconfiguration), where
    /// Turbo is recorded as turned off.
    async fn exit(&mut self) {
        self.cancel_permissions();
        self.turbo_gone().await;
        self.rx.close();
        self.client.kill_all();
        self.conn.close().await;
        self.process.end(Duration::from_secs(10)).await;
    }

    /// End the process politely on idle exit: preserves Turbo in the transcript
    /// (`config.permission = "turbo"`) so the UI remains consistent while
    /// offline and the next message seamlessly cold-resumes in Turbo.
    async fn exit_idle(&mut self) {
        self.cancel_permissions();
        self.rx.close();
        self.client.kill_all();
        self.conn.close().await;
        self.process.end(Duration::from_secs(10)).await;
    }

    /// What Turbo is for this session's agent, when it offers it.
    fn skip(&self) -> Option<&'static crate::turbo::Skip> {
        crate::turbo::skip(&self.agent)
    }

    /// Whether the session's latest word wants Turbo, where it is offered.
    fn wants_turbo(&self) -> bool {
        self.word.lock().unwrap().wanted && self.skip().is_some()
    }

    /// The process is going: with it goes its flag, so the transcript, which
    /// the composer reads when no process runs, says the session is out of Turbo.
    async fn turbo_gone(&mut self) {
        if std::mem::take(&mut self.state.turbo) {
            self.record_choice().await;
            self.runs.host.poke_feed(Source::Acp, &self.id);
        }
    }

    /// Turbo's mode would not set: the flag stays on — that is what Turbo is —
    /// and the session is told.
    async fn turbo_mode_failed(&mut self, reason: &str) {
        let mode = self.skip().map_or("", |skip| skip.mode);
        let said = self.redact(&format!("Turbo is on, but the agent's mode could not be set to {mode}: {reason}"));
        self.transcript.append(&[Record::Error { message: &said }.stamped()]).await;
        self.runs.host.poke_feed(Source::Acp, &self.id);
    }

    /// Restart the session's process with or without the agent's skip-all
    /// flag, as the session's latest word says, reopen the session in it
    /// (`session/load`), and set the agent's mode to Turbo's or back to the
    /// mode the session picked. Only between turns; a restart stops whatever
    /// the agent ran in the background, and closes its open prompts.
    ///
    /// Under the spawn gate, against the agent as configured now: one that
    /// changed meanwhile retires this process instead, and the next message
    /// starts a new one as configured. A process that will not start with the
    /// flag is started without it: the session is told, its stored pick is put
    /// back to the mode it runs in, and the flag is not tried again until
    /// Turbo is picked again. One that will not start at all is the `Err`, and
    /// the session's process is gone.
    async fn respawn(&mut self) -> Result<(), InjectError> {
        // Taken now: a change that comes while this runs asks for another.
        self.mcp_refresh.store(false, Ordering::Release);
        let switching = self.wants_turbo() != self.state.turbo;
        let gate = self.runs.host.spawn_gate();
        let mut permit = match &gate {
            Some(gate) => Some(gate.permit().await),
            None => None,
        };
        let leaving = self.state.turbo && !self.wants_turbo();
        let current = super::AcpAgentRegistry::of(&self.runs.host.paths).get(&self.agent.id);
        match current {
            // As configured: the process is restarted as it runs.
            Some(current) if current.launches_like(&self.agent) && !self.retire.load(Ordering::Acquire) => {}
            // Configured anew: leaving Turbo cannot wait for the replacement,
            // as the turns queued meanwhile would run with the flag. The
            // process is restarted as configured now, and is no longer one
            // on its way out. Going in waits for the replacement.
            Some(current) if leaving => {
                self.agent = current;
                self.retire.store(false, Ordering::Release);
            }
            Some(_) => {
                self.retire.store(true, Ordering::Release);
                return Ok(());
            }
            // Removed: nothing to restart; the process with the flag ends
            // rather than run what is queued.
            None if leaving => {
                return Err(InjectError::message(format!(
                    "{} left Turbo, and the agent is no longer configured to start without its flag",
                    self.agent.name
                )));
            }
            None => {
                self.retire.store(true, Ordering::Release);
                return Ok(());
            }
        }
        let want = self.wants_turbo();
        // Said before the gate is let go: a removal or a reconfiguration that
        // looks now sees the session busy, not idle.
        self.state.preparing = true;
        self.publish();
        // Nothing else may start this session's process meanwhile: its
        // handle is alive, so a send queues here; the gate is for removals.
        if let Some(permit) = permit.as_mut() {
            permit.ungate();
        }
        self.cancel_permissions();
        self.client.kill_all();
        self.conn.close().await;
        self.process.end(Duration::from_secs(10)).await;
        // Its bridges are gone with it, and so are their tokens.
        self.mcp_lease = None;
        let skip = self.skip().filter(|_| want);
        let reopened = match skip {
            Some(skip) => match self.reopen(permit.as_ref(), skip.args).await {
                Ok(reopened) => Ok((reopened, None)),
                Err(error) => self.reopen(permit.as_ref(), &[]).await.map(|reopened| (reopened, Some(error.to_string()))),
            },
            None => self.reopen(permit.as_ref(), &[]).await.map(|reopened| (reopened, None)),
        };
        drop(permit);
        let ((started, opened), failed) = match reopened {
            Ok(reopened) => reopened,
            Err(error) => {
                self.state.preparing = false;
                return Err(error);
            }
        };
        let super::Started { process, stderr, client, conn } = started;
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        client.attach_permissions(perm_tx);
        self.process = process;
        self.startup_children = None;
        self.startup_children_captured = false;
        self.stderr = stderr;
        self.client = client;
        self.conn = conn;
        self.perm_rx = perm_rx;
        self.state.options = opened.options;
        self.state.modes = opened.modes;
        self.state.available_models = opened.available_models;
        self.mcp_lease = opened.lease;
        self.state.turbo = skip.is_some() && failed.is_none();
        let shown = self.skip().map(|skip| skip.args.join(" ")).unwrap_or_default();
        let mut records = self.translator.flush();
        for notice in self.runs.mcp_notices(&self.id, &opened.dropped, &opened.unsupported) {
            records.push(Record::McpNotice { reason: notice.reason, servers: &notice.servers }.stamped());
        }
        if let Some(error) = &failed {
            records.push(Record::Error { message: &turbo_failed(&self.redact(error), &shown) }.stamped());
        }
        // A restart for the extra MCP servers alone says nothing of Turbo.
        if switching || failed.is_some() {
            records.push(
                Record::Turbo {
                    on: self.state.turbo,
                    flag: &shown,
                    mode: skip.filter(|_| self.state.turbo).map(|skip| skip.mode),
                }
                .stamped(),
            );
        }
        self.transcript.append(&records).await;
        if failed.is_some() {
            self.turbo_unavailable();
        }
        // The agent's own mode, which a reloaded session may have lost: Turbo's,
        // or the one the session picked, else the agent's default.
        let name = self.agent.name.clone();
        let mode = match skip.filter(|_| self.state.turbo) {
            Some(skip) => Some(skip.mode.to_string()),
            None => self.picked_or_default_mode(),
        };
        if let Some(mode) = mode {
            match self.set_permission_mode(&name, &mode).await {
                Ok(()) => {}
                Err(Unset::Refused(reason)) if self.state.turbo => self.turbo_mode_failed(&reason).await,
                Err(Unset::Refused(reason)) => {
                    let said = self.redact(&reason);
                    self.transcript.append(&[Record::Error { message: &said }.stamped()]).await;
                }
                Err(Unset::Silent(reason)) => {
                    self.state.preparing = false;
                    return Err(InjectError::message(reason));
                }
            }
        }
        self.record_choice().await;
        self.state.preparing = false;
        self.publish();
        self.runs.host.announce(Source::Acp, &self.id);
        Ok(())
    }

    /// Whether the process is to be started anew for its extra MCP servers
    /// before the next turn: their set changed ([`Handle::refresh_mcp`]), or
    /// the tokens its bridges hold expired (a sleep past their renewal).
    fn mcp_due(&self) -> bool {
        self.mcp_refresh.load(Ordering::Acquire) || self.mcp_lease.as_ref().is_some_and(|lease| lease.expired())
    }

    /// The flag would not run: back to the safe side until Turbo is picked
    /// again, and the session's stored pick put back to the mode it runs in.
    pub(super) fn turbo_unavailable(&mut self) {
        {
            let mut word = self.word.lock().unwrap();
            word.wanted = false;
            word.unavailable = true;
        }
        if let (Some(picks), Some(mode)) = (self.runs.host.picks.get(), current_mode(&self.state.options, self.state.modes.as_ref())) {
            picks.fell_back(Source::Acp, &self.id, &mode);
        }
    }

    /// The mode leaving Turbo sets back: the session's latest pick that was
    /// not Turbo, else the mode a fresh session of the agent starts in.
    fn picked_or_default_mode(&self) -> Option<String> {
        let accepts = |mode: &str| {
            option_for(&self.state.options, category::MODE).map_or_else(|| self.state.modes.as_ref().is_some_and(|modes| modes.accepts(mode)), |option| option.accepts(mode))
        };
        let picked = self.word.lock().unwrap().picked.clone().filter(|mode| accepts(mode));
        picked.or_else(|| {
            let fresh = self.runs.acp_options.lock().unwrap().get(&self.agent.id).and_then(|fresh| current_mode(&fresh.options, fresh.modes.as_ref()));
            fresh.filter(|mode| accepts(mode))
        })
    }

    /// The session's agent, started anew with `extra` arguments, and the
    /// session reopened in it.
    async fn reopen(&self, permit: Option<&droppen_provider::SpawnPermit<'_>>, extra: &[&str]) -> Result<(super::Started, super::conn::Opened), InjectError> {
        let paths = &self.runs.host.paths;
        let launch = || async move {
            match permit {
                Some(permit) => super::start(&self.agent, &self.workdir, paths, permit, extra).await,
                None => super::launch(&self.agent, &self.workdir, paths, extra).await,
            }
        };
        let started = launch().await?;
        let mcp_servers = self.runs.decoration.mcp_servers(Source::Acp, &self.id).await;
        let extra_mcp = self.runs.extra_mcp_servers(&self.id, &self.agent).await;
        self.runs
            .open_in(started, &self.agent, &self.workdir, Some(&self.agent_session), mcp_servers, extra_mcp, launch)
            .await
    }

    fn open_permission(&mut self, incoming: IncomingPermission) {
        let request_id = droppen_provider::common::new_uuid();
        let tool = incoming.params.tool_call.as_ref();
        let tool_call_id = tool.map(|t| t.tool_call_id.clone()).filter(|id| !id.is_empty());
        let tool_name = tool.and_then(|t| t.kind).map(|kind| match kind {
            ToolKind::Execute => "shell",
            ToolKind::Read => "read",
            ToolKind::Edit => "edit",
            ToolKind::Delete => "delete",
            ToolKind::Move => "move",
            ToolKind::Search => "search",
            ToolKind::Fetch => "fetch",
            ToolKind::Think => "think",
            ToolKind::Other => "tool",
        });
        let raw_title = tool
            .and_then(|t| t.title.as_deref())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or(tool_name.unwrap_or("Tool permission"));
        let title = permissions::clip_label(raw_title, |s| self.redact(s));
        let input = tool
            .and_then(|t| t.raw_input.as_ref())
            .and_then(|v| permissions::format_input_preview(v, |s| self.redact(s)));
        let options: Vec<PermissionOption> = incoming
            .params
            .options
            .into_iter()
            .filter(|opt| !opt.option_id.trim().is_empty())
            .map(|opt| {
                let kind = match opt.kind {
                    PermissionOptionKindWire::AllowOnce => PermissionOptionKind::AllowOnce,
                    PermissionOptionKindWire::AllowAlways => PermissionOptionKind::AllowAlways,
                    PermissionOptionKindWire::RejectOnce => PermissionOptionKind::RejectOnce,
                    PermissionOptionKindWire::RejectAlways => PermissionOptionKind::RejectAlways,
                    PermissionOptionKindWire::Other => PermissionOptionKind::Other,
                };
                let label = if opt.name.trim().is_empty() {
                    opt.option_id.clone()
                } else {
                    permissions::clip_label(&opt.name, |s| self.redact(s))
                };
                PermissionOption {
                    id: opt.option_id,
                    name: label,
                    kind,
                }
            })
            .collect();
        if options.is_empty() {
            let _ = incoming.reply.send(RequestPermissionOutcome::Cancelled);
            return;
        }
        let spec = PermissionSpec {
            request_id: request_id.clone(),
            session_id: self.id.clone(),
            tool_call_id,
            title: title.clone(),
            tool_name: tool_name.map(str::to_owned),
            reason: None,
            input,
            options: options.clone(),
        };
        let fresh = self.runs.host.permissions().open(&spec, permissions::now_ms());
        if fresh {
            if let Some(alerts) = self.runs.host.alerts.get() {
                alerts.question(
                    self.runs.host.paths.clone(),
                    Source::Acp,
                    self.id.clone(),
                    permissions::headline(&title),
                );
            }
        }
        self.pending_permissions.push(OpenPermission {
            request_id,
            options,
            reply: incoming.reply,
        });
        self.sync_permission_state();
        self.publish();
        self.runs.host.announce(Source::Acp, &self.id);
    }

    fn respond_permission(&mut self, request_id: &str, reply: PermissionReply, by: Option<String>) -> PermissionOutcome {
        let Some(at) = self.pending_permissions.iter().position(|p| p.request_id == request_id) else {
            return PermissionOutcome::Unknown;
        };
        let (to, selected, wire_outcome) = match reply {
            PermissionReply::Select(option_id) => {
                if !self.pending_permissions[at].options.iter().any(|opt| opt.id == option_id) {
                    return PermissionOutcome::Invalid(format!("unknown permission option: {option_id}"));
                }
                (
                    PermissionState::Resolved,
                    Some(option_id.clone()),
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
                )
            }
            PermissionReply::DenyWithReason { option_id: Some(option_id), .. } => {
                let Some(option) = self.pending_permissions[at].options.iter().find(|opt| opt.id == option_id) else {
                    return PermissionOutcome::Invalid(format!("unknown permission option: {option_id}"));
                };
                if matches!(option.kind, PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways) {
                    return PermissionOutcome::Invalid(format!("cannot deny with allow option: {option_id}"));
                }
                (
                    PermissionState::Resolved,
                    Some(option_id.clone()),
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
                )
            }
            PermissionReply::DenyWithReason { option_id: None, .. } | PermissionReply::Cancel => {
                (PermissionState::Cancelled, None, RequestPermissionOutcome::Cancelled)
            }
        };
        let store = self.runs.host.permissions();
        let now = permissions::now_ms();
        let stored = match store.resolve(request_id, to, selected.as_deref(), None, by.as_deref(), now) {
            Ok(stored) => stored,
            Err(Some(current)) => {
                let open = self.pending_permissions.remove(at);
                let _ = open.reply.send(RequestPermissionOutcome::Cancelled);
                self.sync_permission_state();
                self.publish();
                self.runs.host.announce(Source::Acp, &self.id);
                return PermissionOutcome::Resolved(current.wire());
            }
            Err(None) => return PermissionOutcome::Unknown,
        };
        let open = self.pending_permissions.remove(at);
        let _ = open.reply.send(wire_outcome);
        self.sync_permission_state();
        self.publish();
        self.runs.host.announce(Source::Acp, &self.id);
        PermissionOutcome::Delivered(stored.wire())
    }

    fn cancel_permissions(&mut self) {
        if self.pending_permissions.is_empty() {
            return;
        }
        let store = self.runs.host.permissions();
        let now = permissions::now_ms();
        for open in self.pending_permissions.drain(..) {
            store.close(&open.request_id, PermissionState::Cancelled, now);
            let _ = open.reply.send(RequestPermissionOutcome::Cancelled);
        }
        self.sync_permission_state();
        self.publish();
        self.runs.host.announce(Source::Acp, &self.id);
    }

    fn sync_permission_state(&mut self) {
        self.state.permission = self.pending_permissions.first().map(|p| p.request_id.clone());
    }
}

/// The agent's own permission mode as `options` and `modes` say it now.
pub(super) fn current_mode(options: &[ConfigOption], modes: Option<&SessionModes>) -> Option<String> {
    option_for(options, category::MODE)
        .and_then(|option| option.current_value.clone())
        .or_else(|| modes.map(|modes| modes.current_mode_id.clone()))
        .filter(|mode| !mode.is_empty())
}

/// What the session is told when its process would not start with Turbo's
/// flag, and runs without it.
pub(super) fn turbo_failed(error: &str, flag: &str) -> String {
    format!("Turbo could not start: the agent would not run with {flag}, so it runs without it. {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_the_stderr_ring_cut_is_left_out() {
        let mut ring = Ring::default();
        ring.push(b"first\n\nsecond\n");
        assert_eq!(ring.text(), "first\nsecond", "nothing cut: every line");

        // 28 bytes, then enough to push all but the last 10 of them out.
        let mut ring = Ring::default();
        ring.push(b"token tok-very-secret-value\n");
        let mut rest = vec![b'x'; STDERR_TAIL - 21];
        rest.extend_from_slice(b"\nlast line\n");
        ring.push(&rest);
        let text = ring.text();
        assert!(!text.contains("value"), "the cut line's end is not shown: {text}");
        assert!(text.ends_with("xx\nlast line"), "{text}");
    }

    #[test]
    fn file_uri_encodes_spaces_and_unicode() {
        assert_eq!(file_uri("/tmp/a b/图片.png"), "file:///tmp/a%20b/%E5%9B%BE%E7%89%87.png");
    }

    #[tokio::test]
    async fn build_prompt_blocks_uses_native_blocks_when_supported_and_falls_back_cleanly() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = droppen_instance::paths::Paths::new(home.path().to_path_buf());
        let dir = paths.uploads_dir().join("u1");
        std::fs::create_dir_all(&dir).expect("uploads dir");
        let png_path = dir.join("shot.png");
        let txt_path = dir.join("notes.txt");
        let bin_path = dir.join("blob.bin");
        std::fs::write(&png_path, &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2]).expect("png");
        std::fs::write(&txt_path, b"hello world").expect("txt");
        std::fs::write(&bin_path, &[0xff, 0xfe, 0x00]).expect("bin");

        let msg = Message {
            id: "m-1".into(),
            text: "inspect".into(),
            images: vec![png_path.to_string_lossy().into_owned()],
            files: vec![
                txt_path.to_string_lossy().into_owned(),
                bin_path.to_string_lossy().into_owned(),
            ],
            model: None,
            effort: None,
            permission: None,
        };

        // Agent with both image and embedded_context capabilities:
        // PNG -> ImageContent, UTF-8 txt -> EmbeddedResource, binary -> ResourceLink + fallback path.
        let capable = PromptCapabilities {
            image: true,
            audio: false,
            embedded_context: true,
        };
        let blocks = build_prompt_blocks(&paths, &msg, &capable).await.expect("capable blocks");
        let encoded: Vec<Value> = blocks.iter().map(|b| serde_json::to_value(b).unwrap()).collect();
        assert_eq!(encoded.len(), 4);
        assert_eq!(encoded[0]["type"], "text");
        assert!(encoded[0]["text"].as_str().unwrap().contains("blob.bin"));
        assert!(!encoded[0]["text"].as_str().unwrap().contains("shot.png"));
        assert!(!encoded[0]["text"].as_str().unwrap().contains("notes.txt"));
        assert_eq!(encoded[1]["type"], "image");
        assert_eq!(encoded[1]["mimeType"], "image/png");
        assert!(encoded[1]["uri"].as_str().unwrap().starts_with("file://"));
        assert_eq!(encoded[2]["type"], "resource");
        assert_eq!(encoded[2]["resource"]["text"], "hello world");
        assert_eq!(encoded[3]["type"], "resource_link");

        // Agent with no multimodal capabilities: everything becomes ResourceLink + fallback suffix.
        let basic = PromptCapabilities::default();
        let blocks = build_prompt_blocks(&paths, &msg, &basic).await.expect("basic blocks");
        let encoded: Vec<Value> = blocks.iter().map(|b| serde_json::to_value(b).unwrap()).collect();
        assert_eq!(encoded.len(), 4);
        assert_eq!(encoded[0]["type"], "text");
        assert!(encoded[0]["text"].as_str().unwrap().contains("shot.png"));
        assert!(encoded[0]["text"].as_str().unwrap().contains("notes.txt"));
        assert_eq!(encoded[1]["type"], "resource_link");
        assert_eq!(encoded[2]["type"], "resource_link");
        assert_eq!(encoded[3]["type"], "resource_link");
    }

    #[test]
    fn current_mode_updates_and_config_options_stay_in_sync() {
        let answer = serde_json::json!({
            "configOptions": [
                {"id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "plan",
                 "options": [{"value": "default", "name": "Default"}, {"value": "plan", "name": "Plan"}]}
            ],
            "modes": {
                "currentModeId": "plan",
                "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}]
            }
        });
        let mut state = State::opened(
            crate::protocol::config_options(&answer),
            crate::protocol::session_modes(&answer),
            None,
        );
        state.current_mode_changed("default");
        assert_eq!(state.modes.as_ref().map(|m| m.current_mode_id.as_str()), Some("default"));
        assert_eq!(
            option_for(&state.options, category::MODE).and_then(|o| o.current_value.as_deref()),
            Some("default")
        );

        state.options = crate::protocol::config_options(&serde_json::json!({
            "configOptions": [
                {"id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "plan",
                 "options": [{"value": "default", "name": "Default"}, {"value": "plan", "name": "Plan"}]}
            ]
        }));
        state.sync_modes_from_options();
        assert_eq!(state.modes.as_ref().map(|m| m.current_mode_id.as_str()), Some("plan"));
    }
}
