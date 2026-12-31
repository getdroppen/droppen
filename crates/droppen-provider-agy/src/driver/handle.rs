//! Queued messages, shared state snapshot, driver commands, and [`Handle`] for
//! Antigravity (`agy`) sessions.

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use droppen_acp::protocol::{category, option_for, ConfigOption, SessionModes};
use droppen_acp::waiting::OpenCommands;
use droppen_http::openapi_ext::Nullable;
use droppen_provider::models::TURBO_PERMISSION;
use droppen_provider::{InjectError, PermissionOutcome, PermissionReply, Phase, Placement, QueueOutcome, ResidentState, Sent};
use droppen_sessions::{Injection, TurboLive};
use tokio::sync::{mpsc, oneshot};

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
    /// Whether `permission` was explicitly specified by the sender rather than
    /// filled from the session's stored picks.
    pub(crate) explicit_permission: bool,
    pub(crate) account: Option<String>,
    /// The message runs on `account` even when that is `None`, the machine's
    /// own login, rather than on whatever the session is bound to by the
    /// time its turn comes: the message a session is reopened for runs where
    /// the session was reopened, in the native session reloaded.
    pub(crate) pinned_account: bool,
    pub(crate) switches: u8,
    pub(crate) is_continuation: bool,
}

/// Snapshot of driver state readable without awaiting the driver task.
#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    pub(crate) active: bool,
    pub(crate) preparing: bool,
    pub(crate) turns: u64,
    pub(crate) turn_started_at: Option<String>,
    pub(crate) queue: VecDeque<Message>,
    /// The message taken off the queue and sent into the turn in flight that
    /// the agent has given no sign of yet.
    pub(crate) steering: Option<Message>,
    pub(crate) injection: Option<Injection>,
    pub(crate) options: Vec<ConfigOption>,
    pub(crate) modes: Option<SessionModes>,
    pub(crate) available_models: Vec<String>,
    pub(crate) permission: Option<String>,
    pub(crate) turbo: bool,
    pub(crate) account_id: Option<String>,
    pub(crate) holding: bool,
    /// The commands the turn in flight waits on, reported as its background
    /// tasks once their wait runs out.
    pub(crate) commands: OpenCommands,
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

    /// Whether the session's option of category `cat` stands at `wanted`, as
    /// one nobody asked for, or that the agent does not have, does.
    pub(crate) fn runs_on(&self, cat: &str, wanted: Option<&str>) -> bool {
        wanted.is_none_or(|wanted| option_for(&self.options, cat).is_none_or(|option| option.current_value.as_deref() == Some(wanted)))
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
        droppen_acp::options::current_mode(&self.options, self.modes.as_ref())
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
    /// Stop the turn identified by [`State::turns`]; stale interrupts targeting
    /// an earlier turn are ignored so they never cancel or kill a later turn.
    Interrupt(u64),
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
    Woken,
    Shutdown {
        only_if_idle: bool,
        reply: oneshot::Sender<bool>,
    },
}

/// Returned by [`Handle::hand_over`] when the driver exited before taking the
/// message (for instance after retiring cleanly on idle or MCP refresh).
pub(crate) struct SendStopped;

/// Handle held by [`crate::AgyRuns`] to talk to a live session driver.
#[derive(Clone)]
pub(crate) struct Handle {
    pub(super) tx: mpsc::UnboundedSender<Cmd>,
    state: Arc<Mutex<State>>,
    pub(super) mcp_refresh: Arc<AtomicBool>,
}

impl Handle {
    pub(crate) fn new(tx: mpsc::UnboundedSender<Cmd>, state: Arc<Mutex<State>>) -> Self {
        Self {
            tx,
            state,
            mcp_refresh: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn is_alive(&self) -> bool {
        !self.tx.is_closed()
    }

    pub(crate) fn shares(&self, state: &Arc<Mutex<State>>) -> bool {
        Arc::ptr_eq(&self.state, state)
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
        let waiting = guard.queue.iter().filter(|m| !m.is_continuation).map(|m| (m, false));
        let queued_messages: Vec<droppen_sessions::QueuedMessage> = guard
            .steering
            .iter()
            .map(|m| (m, true))
            .chain(waiting)
            .map(|(m, steered)| droppen_sessions::QueuedMessage {
                id: m.id.clone(),
                text: m.text.chars().take(200).collect(),
                steered,
            })
            .collect();
        ResidentState {
            phase,
            stalled: false,
            queued: queued_messages.len(),
            queued_messages,
            background: guard.commands.count(),
            tasks: guard.commands.tasks(),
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
            // `turbo` while the agent runs with its skip-all flag, which is
            // the picker's id for it, else the agent's own mode.
            permission_mode: guard.current_permission(),
            requested_permission_mode: None,
            scheduled: None,
        }
    }

    pub(crate) fn injection(&self) -> Option<Injection> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).injection.clone()
    }

    pub(crate) fn model_and_effort(&self) -> (Option<String>, Option<String>) {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (guard.current_model(), guard.current_effort())
    }

    /// Put `message` in line for the driver, behind every command sent
    /// before it, and return where the driver's answer to it comes, without
    /// waiting for that answer.
    pub(crate) fn hand_over(&self, message: Message, placement: Placement) -> Result<oneshot::Receiver<Result<Sent, InjectError>>, SendStopped> {
        let (reply, answer) = oneshot::channel();
        self.tx.send(Cmd::Send { message, placement, reply }).map_err(|_| SendStopped)?;
        Ok(answer)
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
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.active && !state.preparing {
            return false;
        }
        // A session still reopening has run no turn here yet: the message
        // that reopens it runs as the first, which this stops once it starts.
        // Every other turn is counted as soon as it is prepared.
        self.tx.send(Cmd::Interrupt(state.turns.max(1))).is_ok()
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

    /// Request the driver to shut down ONLY if currently idle. Returns `None`
    /// if the driver has already exited.
    pub(crate) fn request_idle_shutdown(&self) -> Option<oneshot::Receiver<bool>> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(Cmd::Shutdown { only_if_idle: true, reply }).ok()?;
        Some(rx)
    }

    #[cfg(test)]
    pub(crate) fn state_weak(&self) -> std::sync::Weak<Mutex<State>> {
        Arc::downgrade(&self.state)
    }

    #[cfg(test)]
    pub(crate) async fn shutdown(&self) {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::Shutdown { only_if_idle: false, reply }).is_ok() {
            let _ = rx.await;
        }
    }
}
