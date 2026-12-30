//! Constants, the driver's mirror and commands, and the message types the send path and the driver share.

use super::*;

/// The mode flags every resident is started with.
///
/// `--verbose` is not decoration. claude 2.1.231 refuses `--output-format
/// stream-json` without it and exits before printing a line, so dropping it
/// turns every session into a launch failure.
pub(super) const STREAM_FLAGS: [&str; 6] = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"];

/// How long a polite shutdown is given before escalating from stdin EOF to
/// `SIGTERM` (on graceful retire) or `SIGKILL` (on settings respawn).
pub(super) const CLOSE_GRACE: Duration = Duration::from_secs(15);

/// Default idle grace period before a Claude resident retires after a turn
/// finishes with no active background, scheduled, or descendant work.
///
/// Overridable via `DROPPEN_RESIDENT_IDLE_MS` (`0` disables idle exit).
#[cfg(test)]
pub(super) const DEFAULT_RESIDENT_IDLE: Duration = Duration::from_secs(60);

/// How long graceful retirement waits after sending `SIGTERM` before timing
/// out, releasing the boot semaphore, and failing parked sends (never `SIGKILL`).
///
/// Overridable via `DROPPEN_RETIRE_TERM_GRACE_MS` for tests.
pub(super) const RETIRE_TERM_GRACE: Duration = Duration::from_secs(5);

/// Short budget [`ClaudeCode::archive`] waits for a live driver to acknowledge
/// or refuse `Cmd::Retire` before treating an unresponsive driver (for example
/// one sleeping in crash-recovery backoff or awaiting a settings respawn) as
/// busy and returning [`ARCHIVE_BUSY_ERR`].
pub(super) const ARCHIVE_ACK_TIMEOUT: Duration = Duration::from_millis(1500);

/// Busy refusal text returned when archiving a Claude session that still has an
/// active turn, queued messages, pending prompts, background tasks, or a driver
/// busy inside a blocking recovery/respawn step.
pub(in super::super) const ARCHIVE_BUSY_ERR: &str =
    "Claude session is running or has queued messages, pending prompts, or background tasks; stop it and clear the queue before archiving";

/// Why an archive is refused while the session's process is being retired to
/// apply new settings ([`RetireReason::ApplySettings`]).
pub(in super::super) const ARCHIVE_WHILE_APPLYING_ERR: &str =
    "Claude session is stopping its process to apply new settings; archive it once that is done";

/// How long an archived session's transcript must remain quiet before a stuck
/// turn or pending prompt is treated as stale and retired gracefully.
///
/// Overridable via `DROPPEN_STALE_ARCHIVED_MS` for tests.
pub(super) const DEFAULT_STALE_ARCHIVED: Duration = Duration::from_secs(10 * 60);

/// Maximum number of archived residents retired concurrently during startup
/// adoption so a large backlog of archived processes does not storm the host.
///
/// Overridable via `DROPPEN_BOOT_RETIRE_CONCURRENCY` (clamped `>= 1`).
pub(super) const BOOT_RETIRE_CONCURRENCY: usize = 8;

/// Optional environment override (`DROPPEN_RESIDENT_IDLE_MS`) for the
/// post-turn idle grace period (`None` defers to live `scope::PREFS`,
/// `Some(None)` disables, `Some(Some(d))` overrides with `d`).
#[cfg(test)]
pub(crate) fn parse_resident_idle(raw: Option<&str>) -> Option<Duration> {
    match droppen_provider::idle_exit::parse_env_idle_ms(raw) {
        Some(explicit) => explicit,
        None => Some(DEFAULT_RESIDENT_IDLE),
    }
}

/// How much of claude's last words a failed turn carries.
pub(super) const STDERR_TAIL_LINES: usize = 6;

/// How much of an unparseable line is worth logging.
pub(super) const LOG_LINE_CAP: usize = 400;

/// How much of a queued message the row carries.
///
/// A preview, not the prompt: this rides on every list row and every feed
/// frame, and a queue of hundred-thousand-character messages would be sent to a
/// phone once a second. The whole text is in the journal and, a turn later, in
/// the transcript.
pub(super) const QUEUE_PREVIEW_CAP: usize = 200;

/// How long each rung of the crash-recovery ladder waits before trying again.
///
/// The whole of it runs before the breaker below gives up, which is the reason
/// the breaker counts to four and not three: with three strikes the thirty-second
/// rung is unreachable, and a claude that is briefly unspawnable — the seconds an
/// upgrade takes to swap the binary is the everyday case — would take the session
/// with it.
pub(crate) const RECOVERY_BACKOFF: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(5), Duration::from_secs(30)];

/// How long a steered message's turn waits for claude to prove it is running.
///
/// The one number the merged/deferred ambiguity is decided by, and the reason
/// it can be this short: a message claude buffered is answered with a
/// `system:init` of its own *immediately* — the CLI reads the next line of
/// stdin the instant the previous turn's `result` goes out, and the init is the
/// first thing it writes. Two seconds is three orders of magnitude past that
/// and still fast enough that a queue behind an absorbed message does not look
/// stuck. See [`Driver::settle_delivered`].
pub(crate) const STEER_SETTLE: Duration = Duration::from_secs(2);

/// How often a resident holding steered messages reads its transcript for them.
///
/// Only while one is outstanding, and only the bytes written since the last
/// look. A watched session hears sooner — its feed says when the file grows —
/// so this is the pace of the session list for a session nobody has open. See
/// [`Driver::absorb`].
pub(crate) const ABSORB_POLL: Duration = Duration::from_secs(1);

/// The shortest a settle will ever wait before asking again.
///
/// Only reached by a CLI that is talking right at the edge of the window: the
/// re-arm is otherwise "however long is left of the silence", and that figure
/// goes to zero as the last line approaches the deadline. A floor rather than a
/// special case, because the thing being prevented is a spin and not a wrong
/// answer.
pub(super) const SETTLE_RECHECK: Duration = Duration::from_millis(25);

/// How often a quota reading with headroom may wake the residents holding
/// their queues after a limit; see [`ClaudeCodeRuns::recheck_holds`].
pub(super) const READING_RECHECK_EVERY: Duration = Duration::from_secs(5);

/// How many deaths inside [`RECOVERY_WINDOW`] mean the session is not coming back.
pub(super) const RECOVERY_STRIKES: usize = 4;

/// The window the breaker counts deaths in.
pub(super) const RECOVERY_WINDOW: Duration = Duration::from_secs(300);

/// How recently a subagent transcript must have been written for claude to be
/// assumed still busy with background work.
///
/// The second signal, and only a corroborating one: the event stream is the
/// real answer — see [`Driver::background`] — and this exists for the case the
/// events cannot cover, which is a `task_started` that fell into a shim replay
/// gap. Kept short deliberately, because it is also paid by the ordinary case:
/// a turn that ran a *foreground* subagent leaves a fresh directory too, and
/// every second of this window is a second a settings change waits for nothing.
pub(super) const SUBAGENT_QUIET: Duration = Duration::from_secs(30);

/// How long a transcript must have been untouched before it may be read as
/// evidence that no turn is in flight.
///
/// A prompt written into claude's stdin reaches the transcript a fraction of a
/// second later — measured at ~250 ms on 2.1.231 — so a file written moments ago
/// may simply not have caught up with the turn being asked about. Inside this
/// window [`Driver::transcript_is_between_turns`] declines to answer, and the
/// pessimistic reading of the stream stands.
pub(super) const TRANSCRIPT_SETTLES_AFTER: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------- the mirror

/// What the send path and the routes hold on to.
pub(crate) struct Handle {
    pub(super) tx: mpsc::UnboundedSender<Cmd>,
    pub(super) shared: Arc<Mutex<ResidentState>>,
}

impl Handle {
    pub(super) fn state(&self) -> ResidentState {
        self.shared.lock().expect("resident mirror poisoned").clone()
    }

    /// The mirror in the shape the API speaks in.
    pub(crate) fn info(&self) -> droppen_sessions::ResidentInfo {
        self.state().into()
    }
}

/// What the driver task accepts.
pub(super) enum Cmd {
    /// A message for this session, with the process it wants.
    Deliver {
        pending: Box<Pending>,
        /// Where it goes in the queue, and whether it stops the turn in flight.
        placement: Placement,
        /// Answered once the message is in the journal (or rejected during
        /// archive / stuck shutdown), which is what the send route waits for
        /// before it says `200`; see [`ClaudeCodeRuns::deliver`].
        recorded: tokio::sync::oneshot::Sender<LandOutcome>,
    },
    /// Take a message back out of the queue before it goes in.
    Drop {
        /// Which one, by [`Pending::id`].
        qid: String,
        /// Where the answer goes, because the caller is an HTTP handler.
        reply: tokio::sync::oneshot::Sender<QueueOutcome>,
    },
    /// Hand a queued message to claude now, ahead of the turn in flight.
    Steer {
        /// Which one, by [`Pending::id`].
        qid: String,
        reply: tokio::sync::oneshot::Sender<QueueOutcome>,
    },
    /// Stop the turn in flight, politely first.
    Interrupt,
    /// Stop one background task, by the CLI's own `task_id`.
    StopTask {
        /// [`droppen_sessions::BackgroundTask::id`], which is claude's id for it.
        task_id: String,
    },
    /// A rung of the interrupt ladder came due.
    Escalate { turn: u64, rung: u8 },
    /// Ask a held queue's question again, because something changed that
    /// could change the answer. See [`Driver::recheck_hold`].
    Recheck,
    /// A steered message's turn has waited long enough to be judged.
    Settle {
        /// Which turn, by [`Turn::seq`]: a settle that comes due after its turn
        /// ended must not touch the turn that replaced it.
        turn: u64,
    },
    /// Look in the transcript for steered messages claude has already taken
    /// into the turn in flight. See [`Driver::absorb`].
    Absorb {
        /// True when the session's feed sent it, having just put the grown
        /// transcript on screen; false for the driver's own poll.
        nudged: bool,
    },
    /// The user's answer to a question claude is blocked on, or their refusal
    /// to give one.
    Answer {
        /// Which question, by the CLI's request id.
        request_id: String,
        reply: Reply,
        /// Who is answering, when the server knows.
        by: Option<String>,
        respond: tokio::sync::oneshot::Sender<AnswerOutcome>,
    },
    /// The user's decision on a tool permission prompt claude is blocked on.
    RespondPermission {
        request_id: String,
        reply: PermissionReply,
        by: Option<String>,
        respond: tokio::sync::oneshot::Sender<PermissionOutcome>,
    },
    /// Gracefully retire this resident process (closing stdin first, then
    /// `SIGTERM` after [`ClaudeCodeRuns::close_grace`]; never `SIGKILL`).
    Retire {
        reason: RetireReason,
        /// Answered as soon as the driver inspects the command: `Ok(())` once
        /// retirement is accepted (or attached to an in-progress retirement),
        /// or `Err(ArchiveRefusal)` when busy or `TimedOut`. If the receiver is
        /// already closed (caller timed out or disconnected before driver
        /// acceptance), the driver drops this command without starting
        /// retirement.
        ack: Option<tokio::sync::oneshot::Sender<Result<(), droppen_provider::ArchiveRefusal>>>,
        /// Answered once the driver has removed itself from `residents`,
        /// cleared its journal record, and released its session lease (or with
        /// `Err` if `Archive` was refused when no `ack` channel was supplied).
        done: Option<tokio::sync::oneshot::Sender<Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal>>>,
    },
    /// A boot-time retirement semaphore slot became available for an already
    /// archived resident that previously deferred when all slots were busy.
    BootRetirePermit(tokio::sync::OwnedSemaphorePermit),
    /// The instance's extra MCP servers changed: retire now if idle, else
    /// respawn between turns.
    RefreshMcp,
    /// Have the process take the session's settings now rather than with the
    /// next message: restart for a message parked waiting for them, or retire
    /// an idle process. See [`Driver::apply_settings`].
    ApplySettings {
        /// Answered once the replacement has the parked message, or once the
        /// retired process has exited.
        reply: tokio::sync::oneshot::Sender<droppen_provider::ApplyOutcome>,
    },
    /// The session's permission mode was picked: switch the process to it in
    /// place, when that is allowed. See [`Driver::on_permission_picked`].
    PermissionPicked {
        permission: String,
        /// The model and effort picked beside it.
        beside: super::permission_switch::PickedBeside,
    },
    /// An in-place permission switch has waited its whole
    /// [`super::permission_switch::SWITCH_TIMEOUT`].
    SwitchTimedOut {
        /// Which switch, by the `request_id` it went out under: a timer that
        /// comes due after its switch was settled or superseded does nothing.
        request_id: String,
    },
}

/// Why a Claude resident is being retired gracefully.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum RetireReason {
    /// Post-turn idle grace period elapsed with no blocking work.
    Idle,
    /// The session is being archived right now.
    Archive,
    /// Boot-time adoption discovered the session is already archived.
    AdoptedArchived,
    /// Somebody asked for the session's settings to apply now, and nothing was
    /// waiting for them: the next message starts a process under them. Ends
    /// with `SIGKILL` where the others time out, because a settings change
    /// asked for in so many words must not wait on a process that will not go.
    ApplySettings,
}

/// Stage of an in-progress graceful retirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum RetireStage {
    /// Not retiring.
    None,
    /// Stdin has been closed; waiting up to `close_grace` before `SIGTERM`.
    StdinClosed,
    /// `SIGTERM` has been sent; waiting up to `retire_term_grace` for exit.
    SigtermSent,
    /// `SIGKILL` has been sent ([`RetireReason::ApplySettings`] only); waiting
    /// up to `retire_term_grace` for the exit to be seen.
    Killed,
    /// The last signal's grace elapsed without process exit — `SIGTERM`'s,
    /// or `SIGKILL`'s for [`RetireReason::ApplySettings`]; semaphore released
    /// and deliveries rejected with a bounded error.
    TimedOut,
}

/// What one chat delivery should record once its line has reached the CLI.
///
/// The queue id is the row's identity, so a retry overwrites rather than adds;
/// `text` is the exact text block written, which the transcript parser hashes.
pub(super) struct DeliveryRecord {
    pub(super) id: String,
    pub(super) text: String,
    pub(super) images: Vec<String>,
    pub(super) files: Vec<String>,
}

/// One message waiting for its turn.
pub(super) struct Pending {
    /// What the queue routes name this message by.
    ///
    /// Minted on the way in and carried to the journal, so an id a client read
    /// off a row still names the same message after a server restart. Never
    /// reused: the id of a message that has started is simply not found, which
    /// is what makes "delete the thing I just sent" fail safely rather than
    /// deleting whatever took its place.
    pub(super) id: String,
    /// The prompt as claude will see it, attachment suffix included.
    pub(super) text: String,
    /// Upload paths whose bytes become base64 image blocks in the stream-json
    /// user line. A tool-less chat's only image delivery; empty for a session,
    /// whose images are paths in [`Pending::text`] for Read.
    pub(super) images: Vec<String>,
    /// Upload paths whose UTF-8 contents are inlined into the prompt at
    /// delivery, each under [`droppen_sessions::util::chat_file_block`]. Empty
    /// for a session, whose files are paths in [`Pending::text`] for Read.
    ///
    /// Paths rather than bytes: the journal holds these (a restart must deliver
    /// the same message), and a message's images can be megabytes each. They
    /// are re-fenced and re-read at delivery, so a swept upload fails the turn
    /// instead of sending an empty block.
    pub(super) files: Vec<String>,
    /// The process this message needs, which may not be the one that is running.
    pub(super) fingerprint: Fingerprint,
    /// How to start that process, for a message this server was handed.
    ///
    /// `None` for a message read back out of the journal after a restart. The
    /// record keeps what a message *wanted* but not the environment it would
    /// need — that carries the account's token — so such a message can only be
    /// given to the process that is already running, which is exactly what
    /// adoption checks before it keeps one.
    pub(super) recipe: Option<Recipe>,
    /// How many automatic account switches the chain this message belongs to
    /// has had: `0` for anything a person sent, `n` for the continuation the
    /// `n`th switch queued. The turn it opens carries it, so a limit on that
    /// turn knows how close the chain is to [`rotation::ROTATION_CAP`].
    pub(super) rotation_attempt: u8,
    /// Set on the continuation a rotation queued: what is needed to say which
    /// background tasks its respawn cut short, if it had to wait for them and
    /// they did not all finish. Journalled with the message. See
    /// [`Continuation`].
    pub(super) continuation: Option<Continuation>,
    /// True for Droppen-authored continuations whose `fingerprint.permission`
    /// and `recipe` inherit the previous process's mode rather than carrying an
    /// explicit sender permission, so stored-pick tightening evaluates them as
    /// permission-less while `KeepLive` preserves the inherited mode.
    pub(super) inherited_permission: bool,
}

/// What a continuation remembers about the switch that queued it.
///
/// A switch that waits for background work does not know when it is queued
/// what the respawn will interrupt; the respawn does. So the text is kept in
/// its parts and rewritten then, and the log entry corrected to match. Kept in
/// the journal beside the message, so a restart in the middle of the wait
/// loses neither.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Continuation {
    /// The rotation log entry, when one was written.
    pub(super) record: Option<i64>,
    /// The account moved off and the one moved to, as the text names them.
    pub(super) from: String,
    pub(super) to: String,
    /// [`rotation::reason`] and [`rotation::until_text`], already worded.
    pub(super) reason: String,
    pub(super) until: Option<String>,
}

impl Pending {
    /// A message this server has just been handed, under a fresh queue id.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn new(text: &str, recipe: Recipe) -> Pending {
        Pending::with_id(new_uuid(), text, Vec::new(), Vec::new(), recipe)
    }

    /// The same, under a queue id the send path already chose — the one a
    /// client's receipt follows; see [`droppen_provider::receipts`] — with the
    /// upload paths a chat delivers as blocks or inlines at turn time.
    pub(super) fn with_id(id: String, text: &str, images: Vec<String>, files: Vec<String>, recipe: Recipe) -> Pending {
        Pending {
            id,
            text: text.to_string(),
            images,
            files,
            fingerprint: recipe.fingerprint.clone(),
            recipe: Some(recipe),
            rotation_attempt: 0,
            continuation: None,
            inherited_permission: false,
        }
    }

    /// This message as the journal holds it.
    ///
    /// `steered` is the driver's, not the message's: it says which side of the
    /// stdin write this entry was on when the record was rewritten.
    pub(super) fn recorded(&self, steered: bool) -> Queued {
        Queued {
            id: self.id.clone(),
            text: self.text.clone(),
            images: self.images.clone(),
            files: self.files.clone(),
            fingerprint: self.fingerprint.clone(),
            steered,
            rotation_attempt: self.rotation_attempt,
            continuation: self.continuation.clone(),
            inherited_permission: self.inherited_permission,
        }
    }

    /// This message as a row shows it.
    pub(super) fn preview(&self, steered: bool) -> droppen_sessions::QueuedMessage {
        droppen_sessions::QueuedMessage {
            id: self.id.clone(),
            text: clip_to(&self.text, QUEUE_PREVIEW_CAP),
            steered,
        }
    }
}

// ------------------------------------------------------------- the send path

/// What a delivery did, for the caller to report.
#[derive(Debug)]
pub(crate) struct Delivery {
    /// True when the message went in behind a turn that is still running.
    pub queued: bool,
    /// Where it landed, as [`Landed::position`] says.
    pub position: Option<usize>,
    /// A turn in flight was stopped for it.
    pub interrupted: bool,
}

/// Where a driver put a message it was sent, answered once it is on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Landed {
    /// 1-based, in the order the row lists the backlog: what claude already
    /// has in its stdin first, then the queue.
    pub position: usize,
    /// The turn in flight was stopped for it.
    pub interrupted: bool,
}

/// Outcome sent back on a `Cmd::Deliver`'s `recorded` oneshot channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LandOutcome {
    /// The message was journaled on the live resident.
    Landed(Landed),
    /// The message must NOT fall through to cold resume (for example, the
    /// session is being archived or its previous process refused to exit after
    /// `SIGTERM`).
    Rejected(String),
}

/// How long a send may wait for its resident to journal the message before
/// the wait is logged. Normally it is milliseconds; the client calls a send
/// it heard nothing about for 30 s "unknown", so a slow journal is worth seeing.
const SLOW_JOURNAL: Duration = Duration::from_secs(2);

/// Wait for a resident's driver to say a message is on disk — exactly the
/// wait [`ClaudeCodeRuns::deliver`] has always made (it is what keeps an
/// accepted message from being lost to a kill) — logging it when it takes
/// longer than [`SLOW_JOURNAL`]: once when it passes that mark, so a wait
/// that never ends is seen too, and again with the total when it ends.
pub(super) async fn wait_recorded(
    session: &str,
    queued: bool,
    recorded: tokio::sync::oneshot::Receiver<LandOutcome>,
) -> Result<LandOutcome, tokio::sync::oneshot::error::RecvError> {
    let started = tokio::time::Instant::now();
    tokio::pin!(recorded);
    tokio::select! {
        result = &mut recorded => return result,
        () = tokio::time::sleep(SLOW_JOURNAL) => {}
    }
    tracing::warn!(
        session,
        queued,
        waited_ms = started.elapsed().as_millis() as u64,
        "a send is still waiting for its resident to journal the message"
    );
    let result = recorded.await;
    tracing::warn!(
        session,
        queued,
        waited_ms = started.elapsed().as_millis() as u64,
        recorded = result.is_ok(),
        "a send waited long for its resident to journal the message"
    );
    result
}

/// An in-session `/model <target>` request awaiting confirmation from Claude CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct PendingSlashModel {
    /// The model argument requested by `/model <target>`.
    pub(in super::super) target: String,
    /// `false` while the `/model` turn itself is still in flight; `true` after
    /// that turn finished without an explicit `"Set model to …"` confirmation,
    /// awaiting only the very next turn's `system:init` before expiring.
    pub(in super::super) awaiting_init: bool,
}
