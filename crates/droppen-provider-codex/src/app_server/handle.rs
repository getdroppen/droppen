//! The handle to a session's app server, the state it checkpoints, and its journal row.

#[cfg(doc)]
use super::lifecycle::Starting;
use super::*;

/// One codex account, resolved and ready to be spawned under.
#[derive(Debug, Clone)]
pub(crate) struct CodexAccount {
    /// Which account it is, so a live process can be compared against it.
    pub(super) id: String,
    /// What it contributes to the spawn.
    pub(super) launch: droppen_accounts::store::AccountLaunch,
}

pub(super) const RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a retiring app-server is given to actually exit.
///
/// Generous, because the only alternative to waiting is refusing the send: a
/// replacement started beside a process that still holds the thread's writer
/// lock is two CLIs on one transcript, billed to two different accounts.
pub(super) const RETIRE_EXIT_WAIT: Duration = Duration::from_secs(30);
/// How long idle retirement waits after closing stdin before escalating to `SIGTERM`.
pub(super) const IDLE_CLOSE_GRACE: Duration = Duration::from_secs(2);
/// How long idle retirement waits after `SIGTERM` before giving up (never `SIGKILL`).
pub(super) const IDLE_TERM_GRACE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct State {
    pub(super) cursor: u64,
    pub(super) active: Option<String>,
    pub(super) completed_turn: Option<String>,
    /// The message whose `turn/start` started the turn running, when this
    /// driver sent it: what a Stop that names that message stops. Kept out of
    /// the journal: a Stop dies with the process it was sent to, so a process
    /// after a restart never has one to match.
    #[serde(skip)]
    pub(super) active_message: Option<String>,
    pub(super) queue: Vec<Message>,
    pub(super) settings: Value,
    /// The permission id the session last asked for: by the last message to
    /// start a turn that named one, or by a pick that runs the same policy as
    /// the running turn ([`Cmd::PermissionPicked`]). Read only to name the
    /// policy in `settings` ([`super::protocol::permission_mode`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) permission: Option<String>,
    /// Settings captured before an MCP respawn or crash-recovery restart so the
    /// next `turn/start` backfills omitted fields instead of reverting to CLI defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) preserved_settings: Option<driver_io::PreservedSettings>,
    pub(super) paused: bool,
    pub(super) injection: Option<Injection>,
    pub(super) interrupt_requested: bool,
    // Persist before writing, so restart replay can reconcile a late archive
    // acknowledgement without resending it or starting another turn.
    pub(super) archive_request: Option<String>,
    pub(super) archived: bool,
    /// Whether this Codex App Server accepted `experimentalApi` and granular
    /// MCP approval policy. Defaults to `false` so pre-upgrade journal rows
    /// keep sending `approvalPolicy: "never"`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) granular_supported: bool,
    /// Open MCP tool-call approvals (`mcpServer/elicitation/request`) persisted
    /// so a server restart that adopts this app-server can re-surface or finish
    /// delivering them without losing or hanging the request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) pending_permissions: Vec<approval::PendingApproval>,
    /// In-flight `mcpToolCall` items observed via `item/started`, used to match
    /// and source trusted server/tool/argument metadata for approval cards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) active_mcp_calls: Vec<approval::ActiveMcpToolCall>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct DeliveryRecord {
    pub(super) text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) images: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) files: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Message {
    pub(super) id: String,
    /// The permission id this message asked for, when it named one: what
    /// its `sandboxPolicy` was built from, kept because two ids build the
    /// same policy ([`super::protocol::permission_mode`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) permission: Option<String>,
    pub(super) text: String,
    pub(super) params: Value,
    // Persisted BEFORE writing. An unanswered request is never blindly retried.
    pub(super) request: Option<String>,
    /// The old process died without acknowledging this request. Only an
    /// explicit withdrawal is safe; automatically replaying may duplicate work.
    #[serde(default)]
    pub(super) uncertain: bool,
    /// Attachment metadata recorded into `chat_deliveries` once the message is
    /// written to the app-server (used for Codex chats with inlined files and
    /// as a fallback thumbnail record for native `localImage` turns).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) delivery: Option<DeliveryRecord>,
}

/// Lifecycle phase of a Codex app-server handle during idle retirement so
/// concurrent sends/archives never route into a closing channel or race on the
/// session claim lease (M1 + L10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetirePhase {
    Active,
    Retiring,
    Retired,
    TimedOut,
}

pub(crate) type ForceKillReply = oneshot::Sender<Result<droppen_provider::ArchiveCleanup, String>>;

#[derive(Debug)]
pub(crate) struct RetireSignal {
    tx: tokio::sync::watch::Sender<RetirePhase>,
    force_kill_tx: mpsc::UnboundedSender<ForceKillReply>,
    force_kill_rx: Mutex<Option<mpsc::UnboundedReceiver<ForceKillReply>>>,
}

impl Default for RetireSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl RetireSignal {
    pub(crate) fn new() -> Self {
        let (force_kill_tx, force_kill_rx) = mpsc::unbounded_channel();
        Self {
            tx: tokio::sync::watch::channel(RetirePhase::Active).0,
            force_kill_tx,
            force_kill_rx: Mutex::new(Some(force_kill_rx)),
        }
    }

    pub(crate) fn phase(&self) -> RetirePhase {
        *self.tx.borrow()
    }

    pub(crate) fn set(&self, phase: RetirePhase) {
        self.tx.send_replace(phase);
    }

    /// Take the receiver for explicit-archive force-kill requests (called once
    /// by the driver when entering its `TimedOut` watch loop).
    pub(crate) fn take_force_kill_rx(&self) -> Option<mpsc::UnboundedReceiver<ForceKillReply>> {
        self.force_kill_rx.lock().expect("force_kill_rx poisoned").take()
    }

    /// Ask a wedged (`TimedOut`) driver watch loop to strictly verify process
    /// identity and force-kill ONLY the main Codex PID (never its process
    /// group), then clean up children with triple-verified `SIGTERM` and report
    /// the resulting [`droppen_provider::ArchiveCleanup`] (N2 + R3-A).
    pub(crate) async fn force_kill_timed_out(&self) -> Result<droppen_provider::ArchiveCleanup, String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.force_kill_tx.send(reply_tx).is_err() {
            // Driver already finished teardown and exited on its own.
            self.wait_fully_retired().await;
            return Ok(droppen_provider::ArchiveCleanup::default());
        }
        match tokio::time::timeout(Duration::from_secs(15), reply_rx).await {
            Ok(Ok(Ok(cleanup))) => {
                self.wait_fully_retired().await;
                Ok(cleanup)
            }
            Ok(Ok(Err(reason))) => Err(reason),
            Ok(Err(_)) => {
                // Driver exited without sending a force-kill result (e.g., process exited externally).
                self.wait_fully_retired().await;
                Ok(droppen_provider::ArchiveCleanup::default())
            }
            Err(_) => Err("Codex force-archive cleanup is still in progress; retry archiving shortly".into()),
        }
    }

    pub(crate) async fn wait_settled(&self) -> RetirePhase {
        let mut rx = self.tx.subscribe();
        loop {
            let phase = *rx.borrow_and_update();
            if matches!(phase, RetirePhase::Retired | RetirePhase::TimedOut) {
                return phase;
            }
            if rx.changed().await.is_err() {
                return RetirePhase::Retired;
            }
        }
    }

    /// Wait specifically until `RetirePhase::Retired` (even if currently `TimedOut`).
    pub(crate) async fn wait_fully_retired(&self) {
        let mut rx = self.tx.subscribe();
        loop {
            if *rx.borrow_and_update() == RetirePhase::Retired {
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Handle {
    pub(super) tx: mpsc::UnboundedSender<Cmd>,
    pub(super) shared: Arc<Mutex<State>>,
    /// The account this process was started under, or `None` for the machine's
    /// own codex login.
    ///
    /// The codex answer to the claude resident's fingerprint: a live app-server
    /// authenticates as whoever it was spawned as, and there is no way to hand
    /// it another key over the socket. So the account is *part of the process*,
    /// and a message for a different one cannot be delivered into it — see
    /// [`CodexRuns::codex_deliver`].
    pub(super) account: Option<String>,
    /// Set while the app server is still starting, to the message it is
    /// starting for: the session is reserved and messages queue in the
    /// channel for the driver to take, but nothing has been asked of codex
    /// yet ([`Starting`]). Cleared by the driver once it has that message in
    /// its queue, where a Stop finds it from then on.
    pub(super) starting: Arc<Mutex<Option<String>>>,
    /// Shared retirement phase signal so callers racing with idle shutdown wait
    /// cleanly for lease release instead of dropping or failing commands.
    pub(super) retire_signal: Arc<RetireSignal>,
}

impl Handle {
    pub(crate) fn alive(&self) -> bool {
        !self.tx.is_closed() && self.retire_signal.phase() == RetirePhase::Active
    }

    pub(crate) fn is_retiring(&self) -> bool {
        matches!(self.retire_signal.phase(), RetirePhase::Retiring | RetirePhase::TimedOut)
    }

    pub(crate) fn same_as(&self, other: &Handle) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    pub(crate) async fn wait_retired(&self) -> RetirePhase {
        self.retire_signal.wait_settled().await
    }

    pub(crate) async fn force_kill_timed_out(&self) -> Result<droppen_provider::ArchiveCleanup, String> {
        self.retire_signal.force_kill_timed_out().await
    }

    /// The handle of an app server about to start under `account` for
    /// `message`, with `state` on view meanwhile, and the receiver its driver
    /// takes: marked starting for the message, which is in the channel before
    /// anybody can hold the handle, so a Stop sent through it always finds the
    /// message ahead of it.
    pub(super) fn starting_for(
        state: State,
        account: Option<String>,
        message: Message,
    ) -> Result<(Handle, mpsc::UnboundedReceiver<Cmd>, Delivery), InjectError> {
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Handle {
            tx,
            shared: Arc::new(Mutex::new(state)),
            account,
            starting: Arc::new(Mutex::new(Some(message.id.clone()))),
            retire_signal: Arc::new(RetireSignal::new()),
        };
        // The message the process starts for: behind whatever the session left
        // queued, and stopping nothing, since the process it could stop is gone.
        let delivery = handle.deliver(message, Placement::default())?;
        Ok((handle, rx, delivery))
    }

    /// Whether this session's app server is still starting.
    pub(super) fn starting(&self) -> bool {
        self.starting.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Hand `message` to the driver, to go in its queue as `placement` says:
    /// what it will answer is the [`Delivery`].
    pub(super) fn deliver(&self, message: Message, placement: Placement) -> Result<Delivery, InjectError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Deliver(message, placement, reply))
            .map_err(|_| InjectError::message("Codex App Server disconnected"))?;
        Ok(Delivery(rx))
    }

    /// Whether this process is already running under the account a send wants.
    pub(super) fn runs_as(&self, account: Option<&str>) -> bool {
        self.account.as_deref() == account
    }

    /// Whether anything is in flight that a shutdown would cut short; a start
    /// still under way is.
    pub(super) fn busy(&self) -> bool {
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        self.starting()
            || state.active.is_some()
            || !state.queue.is_empty()
            || !state.pending_permissions.is_empty()
            || state.archive_request.is_some()
    }
    pub(crate) fn visible(&self) -> bool {
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        !state.archived && (self.alive() || self.retire_signal.phase() == RetirePhase::Retiring || !state.queue.is_empty())
    }
    pub(crate) fn injection(&self) -> Option<Injection> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).injection.clone()
    }
    pub(crate) fn state(&self) -> ResidentState {
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        ResidentState {
            phase: if self.starting() {
                Phase::Starting
            } else if state.active.is_some() || !state.pending_permissions.is_empty() || state.queue.iter().any(|q| q.request.is_some()) {
                Phase::Working
            } else {
                Phase::Idle
            },
            stalled: state.paused,
            queued: state.queue.len(),
            queued_messages: state
                .queue
                .iter()
                .map(|q| droppen_sessions::QueuedMessage {
                    id: q.id.clone(),
                    text: q.text.chars().take(200).collect(),
                    steered: q.request.is_some(),
                })
                .collect(),
            background: 0,
            tasks: vec![],
            awaiting_background: false,
            // Codex's app-server driver keeps no turn clock of its own.
            turn_started_at: None,
            question: None,
            permission: state.pending_permissions.first().map(|p| p.request_id.clone()),
            // Codex states each turn's window itself.
            model: None,
            turbo: None,
            permission_mode: super::protocol::permission_mode(&state.settings["sandboxPolicy"], state.permission.as_deref()),
            requested_permission_mode: None,
            // Codex schedules nothing this server can see.
            scheduled: None,
        }
    }
    pub(crate) fn info(&self) -> droppen_sessions::ResidentInfo {
        self.state().into()
    }
    /// Stop a turn by name ([`Stop`]): while the app server starts, the turn
    /// of the message it starts for; otherwise the turn running, the one a
    /// request in flight is starting, or the one the head of a queue that is
    /// not paused starts. The driver stops that turn and no other, so a Stop
    /// it reads after that turn is over stops nothing. Sent while the message is on its way, the Stop
    /// waits behind it in the channel, and the driver interrupts the turn once
    /// codex says it started (`interrupt_requested`).
    pub(crate) fn interrupt(&self) -> bool {
        let starting_for = self.starting.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        // The start's message first: until the driver has taken it, what the
        // attach copied in (a turn the resume reports in progress, messages
        // left queued) is not what the start is for.
        let stop = if let Some(message) = starting_for {
            Stop::Message(message)
        } else if let Some(turn) = &state.active {
            Stop::Turn(turn.clone())
        } else if let Some(message) = state.queue.iter().find(|q| q.request.is_some()) {
            Stop::Message(message.id.clone())
        } else if let Some(message) = state.queue.first().filter(|_| !state.paused) {
            Stop::Message(message.id.clone())
        } else {
            return false;
        };
        self.tx.send(Cmd::Interrupt(stop)).is_ok()
    }
    /// The session's permission was picked as `permission`; see
    /// [`Cmd::PermissionPicked`].
    pub(crate) fn permission_picked(&self, permission: &str) {
        let _ = self.tx.send(Cmd::PermissionPicked(permission.to_owned()));
    }
    pub(crate) async fn queue_action(&self, id: &str, steer: bool) -> QueueOutcome {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::Queue { id: id.into(), steer, reply }).is_err() {
            return QueueOutcome::Unreachable;
        }
        rx.await.unwrap_or(QueueOutcome::Unreachable)
    }
}

pub(super) enum Cmd {
    /// A message, where it goes in the queue, and where the answer goes.
    Deliver(Message, Placement, oneshot::Sender<Result<Sent, InjectError>>),
    /// End this process cleanly so a replacement can run under another account.
    Retire(oneshot::Sender<Result<(), InjectError>>),
    Queue {
        id: String,
        steer: bool,
        reply: oneshot::Sender<QueueOutcome>,
    },
    Interrupt(Stop),
    Archive(oneshot::Sender<Result<(), InjectError>>),
    /// The instance's extra MCP servers changed: retire now if idle, else
    /// respawn between turns.
    RefreshMcp,
    /// The session's permission was picked as this id: recorded as the name
    /// of the running policy when it maps to the same one, as `full-access`
    /// and `bypass-all` both do. See [`State::permission`].
    PermissionPicked(String),
    /// Answer a pending MCP tool-call approval prompt.
    RespondPermission {
        request_id: String,
        reply: PermissionReply,
        by: Option<String>,
        respond: oneshot::Sender<PermissionOutcome>,
    },
}

/// What a Stop names ([`Handle::interrupt`]): the turn it is for, so that
/// one read after that turn is over stops no other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// The codex turn by this id, running when the Stop was sent.
    Turn(String),
    /// The turn this message starts: its `turn/start` was in flight when the
    /// Stop was sent, the app server was starting for it, or it was next to
    /// start.
    Message(String),
}

/// What a Codex run keeps in its journal row, beside what every run says
/// ([`runs::RunRecord<CodexRun>`]): written after those fields, in this order.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct CodexRun {
    /// Three keys every row carries and only a Claude Code resident reads: a
    /// Codex run's are `null`, `null` and `[]`, kept as they were read so a
    /// Codex row is written back unchanged.
    #[serde(default)]
    pub(super) fingerprint: Option<Value>,
    #[serde(default)]
    pub(super) turn_at: Option<Value>,
    #[serde(default)]
    pub(super) queued: Vec<Value>,
    /// Codex App Server delivery state and replay checkpoint. Absent for a
    /// legacy exec run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) codex: Option<State>,
    /// The stored account a codex app-server was started under.
    ///
    /// The codex half of a Claude Code run's fingerprint, and a field of its own
    /// rather than a reuse of it because the two are read by different drivers
    /// and the claude one carries six settings this has no opinion about. An id
    /// and never a secret. `None` is the machine's own `~/.codex` login, which
    /// is what every record written before accounts had a second CLI means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) codex_account: Option<String>,
    /// Whether this Codex session is a tool-less instant chat (`Some(true)` =
    /// instant chat, `Some(false)` = normal session, `None` = pre-upgrade
    /// record whose chat status is unknown so automatic MCP refreshes are
    /// skipped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) chat: Option<bool>,
}

/// The app-server run of the session `id` that `journal` keeps.
pub(super) fn app_server_record(journal: &runs::RunsFile, id: &str) -> Option<runs::RunRecord<CodexRun>> {
    journal
        .read()
        .into_iter()
        .filter(|r| r.source == Source::Codex && r.session_id == id)
        .filter_map(|r| r.decode::<CodexRun>().ok())
        .find(|r| r.payload.codex.is_some())
}

/// The model and effort the thread of the session `id` was opened with, as
/// Codex answered `thread/start` or `thread/resume` ([`State::settings`]):
/// what a turn that names neither runs on. `None` until it answered.
pub(crate) fn thread_settings(journal: &runs::RunsFile, id: &str) -> Option<(Option<String>, Option<String>)> {
    let settings = app_server_record(journal, id)?.payload.codex?.settings;
    let named = |key: &str| settings.get(key).and_then(Value::as_str).map(str::to_owned);
    (!settings.is_null()).then(|| (named("model"), named("effort")))
}

/// A message handed to a driver ([`Handle::deliver`]), and the answer it will
/// give: awaited after the gate has gone, as the driver can be slow to give it.
#[must_use]
pub(super) struct Delivery(oneshot::Receiver<Result<Sent, InjectError>>);

impl Delivery {
    /// What the driver answers: the message taken, or why not.
    pub(super) async fn taken(self) -> Result<Sent, InjectError> {
        self.0.await.map_err(|_| InjectError::message("Codex App Server disconnected"))?
    }

    /// Raw receiver await so callers can distinguish a clean channel close
    /// (e.g. idle retirement) from an explicit refusal.
    pub(super) async fn taken_raw(self) -> Result<Result<Sent, InjectError>, oneshot::error::RecvError> {
        self.0.await
    }
}
