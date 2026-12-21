//! Shared driver state snapshot, external handle, delivery ticket, and commands.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::{mpsc, oneshot};

use crate::protocol::{ConfigOption, SessionModes};
use droppen_acp::waiting::OpenCommands;
use droppen_provider::{InjectError, PermissionOutcome, PermissionReply, Phase, Placement, QueueOutcome, ResidentState, Sent};
use droppen_sessions::Injection;

/// The driver's state, readable without awaiting it.
#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    /// A `session/prompt` is in flight.
    pub(super) active: bool,
    /// The driver has taken a message off the queue and is preparing its
    /// turn: setting the model and effort it asks for, which can take as long
    /// as `CONFIG_TIMEOUT`. The session reads as starting meanwhile.
    pub(super) preparing: bool,
    /// How many turns this driver has started: the one in flight, when
    /// `active`, is the last of them. What a Stop names ([`Cmd::Interrupt`]).
    pub(super) turns: u64,
    /// When it was sent.
    pub(super) turn_started_at: Option<String>,
    /// Messages waiting for the turn in flight to end, in order.
    pub(super) queue: VecDeque<Message>,
    /// The last turn this driver ran, as the session row reports it.
    pub(super) injection: Option<Injection>,
    /// The session's configuration options as they stand: what its model,
    /// effort and mode are, and may be set to.
    pub(super) options: Vec<ConfigOption>,
    /// Legacy top-level `modes` block, when the agent reported one.
    pub(super) modes: Option<SessionModes>,
    /// The `models.availableModels` the agent opened the session with: each
    /// model's own effort ladder, where it lists them so.
    pub(super) available_models: Vec<String>,
    /// Oldest pending permission prompt's request id, if any.
    pub(super) permission: Option<String>,
    /// The commands the turn in flight waits on, reported as its background
    /// tasks once their wait runs out.
    pub(super) commands: OpenCommands,
}

impl State {
    /// A driver's state as its session opens: the options and legacy modes the
    /// agent reports, and the last turn as its handle kept it on view ([`Handle::new`]).
    pub(crate) fn opened(options: Vec<ConfigOption>, modes: Option<SessionModes>, injection: Option<Injection>) -> Self {
        Self {
            options,
            modes,
            injection,
            ..Self::default()
        }
    }

    /// This state with the `models.availableModels` the agent opened the
    /// session with.
    pub(crate) fn with_models(mut self, available_models: Vec<String>) -> Self {
        self.available_models = available_models;
        self
    }

    pub(super) fn current_mode_changed(&mut self, mode_id: &str) {
        droppen_acp::options::apply_current_mode_change(&mut self.options, &mut self.modes, mode_id);
    }

    pub(super) fn sync_modes_from_options(&mut self) {
        droppen_acp::options::sync_modes_from_options(&self.options, &mut self.modes);
    }
}

/// One message on its way to the agent.
#[derive(Clone, Debug)]
pub(crate) struct Message {
    pub(crate) id: String,
    /// What the user typed, as the transcript shows it.
    pub(crate) text: String,
    pub(crate) images: Vec<String>,
    pub(crate) files: Vec<String>,
    /// The model the turn is to run on, when the user picked one.
    pub(crate) model: Option<String>,
    /// The effort it is to run at, when the user picked one.
    pub(crate) effort: Option<String>,
    /// The permission/session mode it is to run in, when the user picked one.
    pub(crate) permission: Option<String>,
}

/// What the send path and the routes hold on to.
#[derive(Clone)]
pub(crate) struct Handle {
    pub(super) tx: mpsc::UnboundedSender<Cmd>,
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
    pub(super) leaving: Arc<AtomicBool>,
    /// The extra MCP servers its process was given changed: it is started
    /// anew, its session reloaded, before the next turn ([`Handle::refresh_mcp`]).
    pub(super) mcp_refresh: Arc<AtomicBool>,
    /// Why its process could not be started, once that is known
    /// ([`Handle::fail`]).
    failed: Arc<OnceLock<InjectError>>,
}

/// A message on its way to the driver: what its sender waits on.
pub(crate) struct Delivery {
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
    pub(crate) async fn taken(self, name: &str) -> Result<Sent, InjectError> {
        self.reply
            .await
            .map_err(|_| InjectError::message(format!("{name} exited before it took the message")))
    }

    /// Raw receiver await so [`crate::AcpRuns::acp_send`] can retry transparently
    /// if a warm driver retired cleanly on idle before receiving this message.
    pub(crate) async fn taken_raw(self) -> Result<Sent, oneshot::error::RecvError> {
        self.reply.await
    }
}

impl Handle {
    /// The handle of a process about to start, in place of `before`: how the
    /// last turn ended stays on view until this process runs the next one, as
    /// it was while no process ran.
    pub(crate) fn new(tx: mpsc::UnboundedSender<Cmd>, agent: &str, before: Option<&Handle>) -> Self {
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
            failed: Arc::default(),
        }
    }

    /// Its process could not be started, for `error`: said before the
    /// messages on their way to it are dropped, so that each of their senders
    /// is told why ([`Handle::failure`]) rather than retrying a start that
    /// ended that way.
    pub(crate) fn fail(&self, error: InjectError) {
        let _ = self.failed.set(error);
    }

    /// Why its process could not be started, if it could not.
    pub(crate) fn failure(&self) -> Option<InjectError> {
        self.failed.get().cloned()
    }

    /// Whether this is a session of the agent `agent`.
    pub(crate) fn runs_on(&self, agent: &str) -> bool {
        &*self.agent == agent
    }

    /// A turn is running, or a message is waiting for one — in the driver's
    /// queue, on its way there, or being prepared.
    ///
    /// A permission prompt held open counts: the agent is mid-work, between
    /// turns too (a background task asking), and a restart or a removal would
    /// cut that work off.
    pub(crate) fn busy(&self) -> bool {
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        self.alive()
            && (self.in_flight.load(Ordering::Acquire) > 0
                || state.active
                || state.preparing
                || !state.queue.is_empty()
                || state.permission.is_some())
    }

    pub(crate) fn shared(&self) -> Arc<Mutex<State>> {
        self.shared.clone()
    }

    /// Whether this handle is the one whose state is `shared`.
    pub(crate) fn shares(&self, shared: &Arc<Mutex<State>>) -> bool {
        Arc::ptr_eq(&self.shared, shared)
    }

    /// Send the driver its next message, to go in its queue as `placement`
    /// says, counted as in flight until the driver has it there. A driver
    /// that is gone drops it, which [`Delivery::taken`] says.
    pub(crate) fn deliver(&self, message: Message, placement: Placement) -> Delivery {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        let counted = InFlight(self.in_flight.clone());
        let (reply, taken) = oneshot::channel();
        let _ = self.tx.send(Cmd::Deliver(message, placement, reply, counted));
        Delivery { reply: taken }
    }

    /// Whether a message for this session goes to this process: it is alive
    /// and not on its way out. One retiring for a changed configuration runs
    /// only what it had when the configuration changed.
    pub(crate) fn takes_messages(&self) -> bool {
        self.alive() && !self.retiring()
    }

    /// Ask the driver to end its process if it has nothing to do; the answer
    /// says whether it did. `None` when it is gone already.
    pub(crate) fn request_stop(&self) -> Option<oneshot::Receiver<bool>> {
        let (reply, answer) = oneshot::channel();
        self.tx.send(Cmd::Stop(reply)).ok()?;
        Some(answer)
    }

    /// End the process once it has nothing to do ([`Handle::retire`]).
    pub(crate) fn retire(&self) {
        self.retire.store(true, Ordering::Release);
    }

    pub(crate) fn retiring(&self) -> bool {
        self.retire.load(Ordering::Acquire)
    }

    /// Whether this handle is currently inside `leave_if_idle`'s brief lock-free
    /// `Alerts::retired` window (rx closed, awaiting removal from `acp_servers`, R3-B).
    pub(crate) fn leaving(&self) -> bool {
        self.leaving.load(Ordering::Acquire)
    }

    /// What the driver reads of its handle.
    pub(crate) fn counters(&self) -> (Arc<AtomicUsize>, Arc<AtomicBool>) {
        (self.in_flight.clone(), self.retire.clone())
    }

    /// The session's configuration options as they stand.
    pub(crate) fn options(&self) -> Vec<ConfigOption> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).options.clone()
    }

    /// The session's legacy `modes` block as it stands, if any.
    pub(crate) fn modes(&self) -> Option<SessionModes> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).modes.clone()
    }

    /// The `models.availableModels` the agent opened the session with.
    pub(crate) fn available_models(&self) -> Vec<String> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).available_models.clone()
    }

    /// How many turns this handle's process has started, a message refused
    /// before its turn included: its own, never the last process's
    /// ([`Handle::new`] keeps only how that one's last turn ended).
    pub(crate) fn turns(&self) -> u64 {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).turns
    }

    /// Whether the agent said what the session offers: a process still
    /// starting has said nothing yet.
    pub(crate) fn knows_options(&self) -> bool {
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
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
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).injection.clone()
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
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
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
            background: state.commands.count(),
            tasks: state.commands.tasks(),
            awaiting_background: false,
            turn_started_at: state.turn_started_at.clone(),
            // ACP sessions have no AskUserQuestion; interactive tool approvals
            // travel in `permission`.
            question: None,
            permission: state.permission.clone(),
            // The agent states each reading's window itself.
            model: None,
            turbo: None,
            // The agent's own mode now, whose ids are the ones it published
            // for the picker; it takes a new one before the next turn.
            permission_mode: droppen_acp::options::current_mode(&state.options, state.modes.as_ref()),
            requested_permission_mode: None,
            scheduled: None,
        }
    }

    pub(crate) fn info(&self) -> droppen_sessions::ResidentInfo {
        self.state().into()
    }

    /// Stop the turn running, or the one a starting agent is about to run:
    /// sent while the message is on its way, the interrupt waits behind it in
    /// the channel, and the driver cancels the turn as soon as it starts it.
    /// Either way it names that turn, so it stops no other: not the next one,
    /// if the turn it meant ends before the driver reads it.
    pub(crate) fn interrupt(&self) -> bool {
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let turn = if state.active {
            state.turns
        } else if self.starting(&state) {
            state.turns + 1
        } else {
            return false;
        };
        self.tx.send(Cmd::Interrupt(turn)).is_ok()
    }

    pub(crate) async fn queue_action(&self, id: &str, steer: bool) -> QueueOutcome {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::Queue { id: id.into(), steer, reply }).is_err() {
            return QueueOutcome::Unreachable;
        }
        rx.await.unwrap_or(QueueOutcome::Unreachable)
    }

    pub(crate) async fn respond_permission(&self, request_id: &str, reply: PermissionReply, by: Option<String>) -> PermissionOutcome {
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
    /// The session's extra MCP servers changed ([`Handle::refresh_mcp`]):
    /// look at them.
    Woken,
}
