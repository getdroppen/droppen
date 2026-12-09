//! One ACP session's driver: its queue, its turns, its transcript, and the
//! agent process behind them.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::{mpsc, oneshot};

use droppen_acp::client::{Client, IncomingPermission};
use droppen_acp::conn::{Conn, Event};
use droppen_acp::launch::StartedAcp;
use droppen_acp::permissions::PermissionQueue;
use droppen_acp::runtime::{build_prompt_blocks, Process, StderrTail, Transcript};
use crate::protocol::{category, option_for, ConfigOption, SessionModes};
use crate::agents::AcpAgent;
use droppen_provider::{InjectError, PermissionOutcome, PermissionReply, Phase, Placement, QueueOutcome, ResidentState, Sent};
use crate::sessions::{Record, Translator};
use droppen_sessions::{Injection, InjectionRunState, Source};
use droppen_base::time::iso8601;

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

    fn current_mode_changed(&mut self, mode_id: &str) {
        droppen_acp::options::apply_current_mode_change(&mut self.options, &mut self.modes, mode_id);
    }

    fn sync_modes_from_options(&mut self) {
        droppen_acp::options::sync_modes_from_options(&self.options, &mut self.modes);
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
        }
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
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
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
    /// before its next turn, its session reloaded (`session/load`). The turn
    /// running and the messages queued go on, and new ones are taken
    /// meanwhile. It needs the agent to reload a session: one that cannot, or
    /// fails to, ends the process with an error, as a changed agent does.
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
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).options.clone()
    }

    /// The session's legacy `modes` block as it stands, if any.
    pub(super) fn modes(&self) -> Option<SessionModes> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).modes.clone()
    }

    /// The `models.availableModels` the agent opened the session with.
    pub(super) fn available_models(&self) -> Vec<String> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).available_models.clone()
    }

    /// How many turns this handle's process has started, a message refused
    /// before its turn included: its own, never the last process's
    /// ([`Handle::new`] keeps only how that one's last turn ended).
    pub(super) fn turns(&self) -> u64 {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).turns
    }

    /// Whether the agent said what the session offers: a process still
    /// starting has said nothing yet.
    pub(super) fn knows_options(&self) -> bool {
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
            turbo: None,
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
    /// The session's extra MCP servers changed ([`Handle::refresh_mcp`]):
    /// look at them.
    Woken,
}

/// One `session/request_permission` currently awaiting the user's choice.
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
    pub(super) pending_permissions: PermissionQueue,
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
    /// Where the session runs: checked for workspace `.mcp.json` on idle exit.
    pub(super) workdir: PathBuf,
    /// Shared idle-retirement child-guard state (async guard re-arm, startup
    /// children, ceiling timer, and semaphore retry backoff).
    pub(super) idle_guard: droppen_provider::idle_exit::IdleChildGuard,
    /// What keeps the tokens this process's extra MCP servers were given
    /// good; dropped with the process, which ends them.
    pub(super) mcp_lease: Option<Arc<dyn droppen_provider::McpLease>>,
    /// Its handle's [`Handle::refresh_mcp`].
    pub(super) mcp_refresh: Arc<AtomicBool>,
}

impl Driver {
    fn publish(&mut self) {
        *self.shared.lock().unwrap_or_else(|e| e.into_inner()) = self.state.clone();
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
            let servers = self.runs.acp_servers.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut servers = self.runs.acp_servers.lock().unwrap_or_else(|e| e.into_inner());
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
        if !self.idle() || self.state.preparing {
            return None;
        }
        self.idle_guard.next_deadline(
            idle_since,
            self.runs.effective_idle_grace(&self.id),
            self.runs.idle_env_override(),
        )
    }

    /// Check whether this idle ACP agent may retire now; if so, remove its
    /// handle atomically, notify status tracking (`Alerts::retired`), shut
    /// down gracefully without clearing Turbo, and return `true`.
    async fn try_idle_exit(&mut self, idle_since: &mut Instant) -> bool {
        self.idle_guard.clear_backoff();
        if !self.idle() || self.state.preparing {
            self.idle_guard.clear_child_block();
            return false;
        }
        let Some(after) = self.runs.effective_idle_grace(&self.id) else {
            return false;
        };
        if idle_since.elapsed() < after {
            return false;
        }
        if self.client.has_running_terminals() {
            self.idle_guard.note_async_guard_blocked();
            *idle_since = Instant::now();
            return false;
        }
        // L12 + R3-D: acquire the shared idle-retirement permit BEFORE running
        // async MCP/TOML/ps probes so a large batch of idle sessions staggers
        // cleanly without a probe storm; dropped immediately if a guard blocks.
        let Some(_retire_permit) = self.idle_guard.try_acquire_retire_permit(&self.runs.host, &self.id) else {
            return false;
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
        extra_specs.extend(droppen_provider::children::collect_codex_toml_mcp_specs(codex_toml).await);
        let descendants = droppen_provider::children::list_non_mcp_descendants_since(
            &self.runs.process_cache,
            pid,
            json_files,
            &extra_specs,
            *idle_since,
        )
        .await;
        let mut ceiling_notice = None;
        if !self.idle_guard.check_children(
            descendants,
            self.runs.child_block_max_hold(),
            "ACP agent",
            &self.id,
            |notice| ceiling_notice = Some(notice),
        ) {
            *idle_since = Instant::now();
            return false;
        }
        if let Some(notice) = ceiling_notice {
            self.transcript.append(&[Record::Notice { message: &notice }.stamped()]).await;
            self.runs.host.record_notice(Source::Acp, &self.id, notice);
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
        self.exit().await;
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
            // do: it ends as an idle process does, and the next message starts
            // one with them; a message that comes as it goes is taken by the
            // next process, or keeps this one ([`Driver::leave_if_idle`]). Not
            // while a terminal it started runs (a dev server, a watcher): then
            // the next turn starts it anew first ([`Driver::respawn`]).
            if self.idle() && self.mcp_due() && !self.client.has_running_terminals() && self.leave_if_idle() {
                self.exit().await;
                self.runs.host.announce(Source::Acp, &self.id);
                return;
            }
            // Between turns, before the next one: new tokens for the extra
            // MCP servers (their set changed, or the bridges' tokens expired).
            // Never a turn cut short for it. A process that is retiring is not
            // restarted: its replacement is given them.
            while !self.state.active && self.mcp_due() && !self.state.queue.is_empty() {
                if self.retire.load(Ordering::Acquire) {
                    break;
                }
                if let Err(error) = self.respawn().await {
                    self.died(&error.to_string()).await;
                    return;
                }
                idle_since = Instant::now();
            }
            if !self.state.active {
                if let Some(message) = self.state.queue.pop_front() {
                    // Off the queue and not yet a turn: published as starting,
                    // so the session is not idle while the message's model or
                    // effort is set, and a Stop is for the turn it starts.
                    self.state.preparing = true;
                    self.idle_guard.on_busy();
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
                            let State { options, modes, .. } = &mut self.state;
                            if droppen_acp::options::apply_config_session_update(options, modes, &notification.update) {
                                self.publish();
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
        if self.idle_guard.needs_startup_capture() {
            let captured = match self.process.pid() {
                Some(pid) => droppen_provider::children::capture_startup_children(&self.runs.process_cache, pid).await,
                None => None,
            };
            self.idle_guard.record_startup_children(captured);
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
        let content = match build_prompt_blocks(
            &self.runs.host.paths,
            &message.text,
            &message.images,
            &message.files,
            &caps,
        )
        .await
        {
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
            self.set_permission_mode(&name, picked).await?;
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
        let permission = current_mode(&self.state.options, self.state.modes.as_ref())
            .filter(|value| droppen_provider::models::valid_permission(value) && self.runs.acp_id_shown(value));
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
    /// closes.
    async fn exit(&mut self) {
        self.cancel_permissions();
        self.rx.close();
        self.client.kill_all();
        self.conn.close().await;
        self.process.end(Duration::from_secs(10)).await;
    }

    /// Restart the session's process for its extra MCP servers, reopen the
    /// session in it (`session/load`), and set the agent's mode back to the
    /// one the session ran in. Only between turns; a restart stops whatever
    /// the agent ran in the background, and closes its open prompts.
    ///
    /// Under the spawn gate, against the agent as configured now: one that
    /// changed meanwhile retires this process instead, and the next message
    /// starts a new one as configured. One that will not start at all is the
    /// `Err`, and the session's process is gone.
    async fn respawn(&mut self) -> Result<(), InjectError> {
        // Taken now: a change that comes while this runs asks for another.
        self.mcp_refresh.store(false, Ordering::Release);
        let gate = self.runs.host.spawn_gate();
        let mut permit = match &gate {
            Some(gate) => Some(gate.permit().await),
            None => None,
        };
        let current = super::AcpAgentRegistry::of(&self.runs.host.paths).get(&self.agent.id);
        if self.retire.load(Ordering::Acquire) || !current.is_some_and(|current| current.launches_like(&self.agent)) {
            self.retire.store(true, Ordering::Release);
            return Ok(());
        }
        let mode = current_mode(&self.state.options, self.state.modes.as_ref());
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
        let reopened = self.reopen(permit.as_ref()).await;
        drop(permit);
        let (started, opened) = match reopened {
            Ok(reopened) => reopened,
            Err(error) => {
                self.state.preparing = false;
                return Err(error);
            }
        };
        let StartedAcp { process, stderr, client, conn } = started;
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        client.attach_permissions(perm_tx);
        self.process = process;
        self.idle_guard.reset_for_respawn();
        self.stderr = stderr;
        self.client = client;
        self.conn = conn;
        self.perm_rx = perm_rx;
        self.state.options = opened.options;
        self.state.modes = opened.modes;
        self.state.available_models = opened.available_models;
        self.mcp_lease = opened.lease;
        let mut records = self.translator.flush();
        for notice in self.runs.mcp_notices(&self.id, &opened.dropped, &opened.unsupported) {
            records.push(Record::McpNotice { reason: notice.reason, servers: &notice.servers }.stamped());
        }
        self.transcript.append(&records).await;
        // The agent's own mode, which a reloaded session may have lost.
        if let Some(mode) = mode {
            let name = self.agent.name.clone();
            match self.set_permission_mode(&name, &mode).await {
                Ok(()) => {}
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

    /// The session's agent, started anew, and the session reopened in it.
    async fn reopen(&self, permit: Option<&droppen_provider::SpawnPermit<'_>>) -> Result<(StartedAcp, droppen_acp::conn::Opened), InjectError> {
        let paths = &self.runs.host.paths;
        let launch = || async move {
            match permit {
                Some(permit) => super::start(&self.agent, &self.workdir, paths, permit).await,
                None => super::launch(&self.agent, &self.workdir, paths).await,
            }
        };
        let started = launch().await?;
        let mcp_servers = self.runs.decoration.mcp_servers(Source::Acp, &self.id).await;
        let extra = self.runs.extra_mcp_servers(&self.id, &self.agent).await;
        self.runs
            .open_in(started, &self.agent, &self.workdir, Some(&self.agent_session), mcp_servers, extra, launch)
            .await
    }

    fn open_permission(&mut self, incoming: IncomingPermission) {
        let env = self.agent.env.clone();
        let runs = self.runs.clone();
        let state = &mut self.state;
        let shared = &self.shared;
        self.pending_permissions.open_and_announce(
            &self.runs.host,
            Source::Acp,
            &self.id,
            incoming,
            move |s| {
                let redacted = runs.host.redact(s);
                droppen_base::process_env::redact_values(&redacted, env.iter().map(|v| v.value.as_str()))
            },
            |next| {
                state.permission = next;
                *shared.lock().unwrap_or_else(|e| e.into_inner()) = state.clone();
            },
        );
    }

    fn respond_permission(&mut self, request_id: &str, reply: PermissionReply, by: Option<String>) -> PermissionOutcome {
        let state = &mut self.state;
        let shared = &self.shared;
        self.pending_permissions.resolve_and_announce(
            &self.runs.host,
            Source::Acp,
            &self.id,
            request_id,
            reply,
            by,
            |next| {
                state.permission = next;
                *shared.lock().unwrap_or_else(|e| e.into_inner()) = state.clone();
            },
        )
    }

    fn cancel_permissions(&mut self) {
        let state = &mut self.state;
        let shared = &self.shared;
        self.pending_permissions.cancel_all_and_announce(
            &self.runs.host,
            Source::Acp,
            &self.id,
            |next| {
                state.permission = next;
                *shared.lock().unwrap_or_else(|e| e.into_inner()) = state.clone();
            },
        );
    }
}

pub(super) use droppen_acp::options::current_mode;

#[cfg(test)]
mod tests {
    use super::*;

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
