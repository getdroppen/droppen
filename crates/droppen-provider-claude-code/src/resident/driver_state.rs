//! The state a resident's driver task owns: the [`Driver`] struct and the [`Turn`] in flight. Their methods are in
//! `driver`, `queue` and the other `resident` submodules.

use super::*;

// ------------------------------------------------------------------ the turn

/// The turn in flight: one message, and everything it produces.
pub(super) struct Turn {
    /// What the API reports as this session's injection.
    pub(super) run: Arc<RunEntry>,
    /// How far through claude's stdout this turn's prompt was written.
    ///
    /// The offset the journal records, kept here so that every rewrite of the
    /// record can restate it rather than having to remember whether it already
    /// had. See [`ClaudeRun::turn_at`].
    pub(super) at: u64,
    /// Distinguishes this turn from the next, so a ladder rung that comes due
    /// after it ended cannot signal the turn that replaced it.
    pub(super) seq: u64,
    /// The rung the interrupt ladder is on; `None` until Stop is pressed.
    pub(super) ladder: Option<u8>,
    /// Set for a turn opened for a message claude was handed early, until
    /// claude proves it opened a turn of its own for it.
    ///
    /// A turn this driver *wrote* is real by construction: the prompt went into
    /// stdin, so an answer is coming. A steered message is not — see
    /// [`Driver::settle_delivered`] — because the CLI may have folded it into
    /// the turn that was already running, in which case its `result` has
    /// already gone out and nothing else ever will. Cleared by the turn's own
    /// `system:init`; if that never comes, the settle closes the turn instead
    /// of leaving the session working on nothing for ever.
    pub(super) provisional: bool,
    /// The [`Pending::rotation_attempt`] of the message this turn answers; `0`
    /// for a turn claude opened by itself.
    pub(super) rotation_attempt: u8,
    /// When this driver wrote the turn's prompt, epoch milliseconds: nothing the
    /// turn asked of the API is older. `None` for a turn it did not write, whose
    /// beginning it only knows roughly: a steered message, a turn claude opened
    /// by itself, one found running after a restart.
    pub(super) asked_at_ms: Option<i64>,
}

// ---------------------------------------------------------------- the driver

/// The one task that owns a resident: its link, its queue and its state.
pub(super) struct Driver {
    pub(super) runs: Arc<ClaudeCodeRuns>,
    /// The session id the transcript is under, which `system:init` may correct.
    pub(super) id: String,
    /// Working directory the resident runs in, used to read `<cwd>/.mcp.json`
    /// when distinguishing MCP children from non-MCP background processes.
    pub(super) cwd: Option<PathBuf>,
    /// Wall-clock time when this process was launched, used as a fallback
    /// stale-age reference for archived sessions that never produced a transcript.
    pub(super) started_at_wall: Option<SystemTime>,
    pub(super) sidecars: Sidecars,
    pub(super) link: Link,
    /// This process' `runs.json` entry.
    pub(super) record: String,
    /// The settings the live process was started with, and what every message
    /// is compared against.
    ///
    /// `None` is "nobody wrote them down": a record from before the journal
    /// carried a fingerprint, adopted by a server new enough to look for one.
    /// Never a guess — see [`Fingerprint::accepted_by`] — and never for long:
    /// [`Driver::take_settings`] fills it in from the first message that brings
    /// a recipe and heals the record on disk at the same time, so an unknown
    /// survives at most one message rather than every restart from here on.
    pub(super) live: Option<Fingerprint>,
    /// The permission mode the live process last reported in a `system:init`
    /// or `system:status`, which is the CLI's own word and so outranks
    /// `live.permission`: the CLI may downgrade an unsupported mode right
    /// after launch (such as `auto` falling back to `default`), or move modes
    /// inside a process. `None` until the process' first report, and again
    /// from every replacement until its own. Always the latest word, even
    /// while the mirror shows another — see [`Driver::shown_permission`].
    pub(super) cli_permission: Option<String>,
    /// Switching this process' permission mode in place: the CLI version
    /// that decides whether it may be, the switch outstanding, and the
    /// targets that failed. Reset with every replacement. See
    /// [`super::permission_switch`].
    pub(super) switch: PermissionSwitch,
    /// The whole recipe, for a process this server started.
    ///
    /// `None` after an attach. The journal records the settings but not the argv
    /// and emphatically not the environment — it holds an account's token — so a
    /// resident inherited from a previous server cannot be respawned from what is
    /// on disk. The first message to arrive fixes that: a message whose
    /// fingerprint fits the running process describes a process equivalent to it,
    /// which is precisely what a respawn needs. Until then the recovery ladder
    /// has nothing to spawn and says so.
    pub(super) recipe: Option<Recipe>,
    /// A clone of the driver's own inbox, for the ladder's timers.
    pub(super) tx: mpsc::UnboundedSender<Cmd>,
    pub(super) rx: mpsc::UnboundedReceiver<Cmd>,
    pub(super) shared: Arc<Mutex<ResidentState>>,
    /// The session's claim: released when the process is gone, and not before.
    pub(super) lease: SessionLease,
    pub(super) queue: VecDeque<Pending>,
    /// Messages already written to claude's stdin whose turn has not opened yet.
    ///
    /// The whole of steering, in one field. claude 2.1.231 under stream-json
    /// *buffers* a `user` line written during a turn and runs it the moment
    /// that turn's `result` goes out — verified against the real CLI, which
    /// answers each buffered message with its own `system:init` and its own
    /// `result` — so writing one early is a way to put it at the front of the
    /// queue without interrupting anything.
    ///
    /// What it costs is a second queue to account for, because between the
    /// write and the turn the message is in neither place the old code looked:
    /// out of [`Driver::queue`], not yet in [`Driver::turn`]. Everything about
    /// these entries follows from where they physically are:
    ///
    /// * they run **before** [`Driver::queue`], because they are already in the
    ///   pipe and the CLI reads it in order — see [`Driver::pump`];
    /// * their turn opens **without another write**, or the prompt would run
    ///   twice;
    /// * they cannot be deleted, and a Stop does not stop them: the CLI has
    ///   them and nothing in this server can reach into its stdin buffer;
    /// * a process that dies takes them nowhere — a closed pipe was never read
    ///   — so they go back to the head of the queue and are delivered to the
    ///   replacement. See [`Driver::requeue_delivered`].
    ///
    /// And they leave it **early** when claude folds one into the turn that is
    /// already running, which current CLIs do at the next tool boundary: the
    /// transcript then holds it, and nothing is left to wait for. See
    /// [`Driver::absorb`].
    pub(super) delivered_ahead: VecDeque<Pending>,
    /// Where the driver has read the transcript up to, looking for those folds.
    pub(super) absorb: AbsorbWatch,
    pub(super) turn: Option<Turn>,
    /// False until `system:init`. Nothing may be written before it.
    pub(super) ready: bool,
    /// When claude last said anything at all, for the stall watchdog.
    pub(super) heard: Instant,
    /// Whether what the link is handing out is still the session's history.
    ///
    /// True only for a driver built by [`ClaudeCodeRuns::attached`], and only
    /// until the replay reaches the offset the shim reported. Nothing may act
    /// while it holds — see [`Driver::replay`].
    pub(super) replaying: bool,
    /// Whether the history replayed so far ends in the middle of a turn.
    ///
    /// Only meaningful while `replaying` is; settled and cleared by
    /// [`Driver::settle_replay`].
    pub(super) replay_open: bool,
    /// Whether the replay has walked past the journal's turn mark without yet
    /// meeting that turn's `result` — the window in which an `init` is the
    /// turn's own first output rather than a fresh process' preamble ending.
    pub(super) replay_marked: bool,
    /// The stdout offset the journal says a turn was written in at.
    ///
    /// Only ever set by [`ClaudeCodeRuns::attached`], and only until the
    /// replay walks past it. It is the half of the session's state that claude's
    /// stdout cannot carry — see [`ClaudeRun::turn_at`] — and it is
    /// consumed exactly like a line of the replay, in its place in the stream,
    /// so that a `result` recorded after it still ends the turn it opened.
    pub(super) pending_turn: Option<u64>,
    /// When this resident last had nothing at all to do, for the idle shutdown.
    ///
    /// `None` whenever it does have something to do, so the clock starts from
    /// the moment the session went quiet rather than from the last tick.
    pub(super) idle_since: Option<Instant>,
    pub(super) seq: u64,
    /// Set when the driver is ending for a reason the tombstone cannot explain
    /// — a respawn whose replacement would not start, or a recovery ladder that
    /// ran out of rungs.
    pub(super) fatal: Option<String>,
    /// The background tasks claude has started and not yet reported finished.
    ///
    /// Keyed by id rather than counted, because the authoritative event —
    /// `system:background_tasks_changed` — carries the whole live list every
    /// time it changes, so the honest thing to do with it is to replace the map.
    /// That also makes the whole mechanism replay-safe for free: re-running the
    /// history converges on the last list claude published, however many
    /// `task_started` lines went past on the way.
    pub(super) background: BackgroundTasks,
    /// In-process session-only scheduled work (`CronCreate`, `/loop`,
    /// `ScheduleWakeup`) observed from the main thread's tool calls/results.
    pub(super) scheduled: ScheduledTasks,
    /// Set when the head of the queue is waiting for background work to finish
    /// before its settings change may restart the process.
    pub(super) awaiting_background: bool,
    /// When that wait began, for the ceiling on it.
    ///
    /// Separate from the flag because the flag is set and cleared on every pass
    /// through the pump — the watchdog re-pumps a parked driver once a minute —
    /// and a clock restarted by each of those would never run out.
    pub(super) awaiting_since: Option<Instant>,
    /// When this resident's process died, for the crash-loop breaker.
    pub(super) deaths: VecDeque<Instant>,
    /// Which rung of the recovery ladder the next respawn is on: 0 = resume,
    /// 1 = fork. Reset once a replacement gets as far as `system:init`.
    pub(super) rung: u8,
    /// True from a recovery respawn until its replacement says `init`: the
    /// window in which a death with no turn and no queue is still the
    /// ladder's business rather than an idle process ending.
    pub(super) recovering: bool,
    /// Set when this server is ending the process on purpose and an exit is
    /// therefore not a crash (idle grace retirement, archive, or boot cleanup).
    pub(super) retiring: bool,
    /// Why this resident is retiring, once `self.retiring` is set.
    pub(super) retire_reason: Option<RetireReason>,
    /// Current stage of graceful retirement (`StdinClosed` -> `SigtermSent` -> `TimedOut`).
    pub(super) retire_stage: RetireStage,
    /// Next escalation deadline for an active graceful retirement.
    pub(super) retire_deadline: Option<tokio::time::Instant>,
    /// Semaphore permit held while retiring an already-archived resident at boot.
    pub(super) retire_permit: Option<tokio::sync::OwnedSemaphorePermit>,
    /// Abort handle of the single background waiter task acquiring a boot
    /// retirement semaphore slot when all slots are busy (avoids 100 ms polling
    /// and repeated directory scans while keeping the driver loop responsive).
    pub(super) boot_retire_waiter: Option<tokio::task::AbortHandle>,
    /// Shared idle-retirement child-guard state (async guard re-arm, startup
    /// children, ceiling timer, and semaphore retry backoff).
    pub(super) idle_guard: droppen_provider::idle_exit::IdleChildGuard,
    /// Side effects (cancelled scheduled tasks, terminated/surviving non-MCP
    /// children) captured when archiving a live resident, returned to
    /// `retire_waiters`.
    pub(super) retire_cleanup: droppen_provider::ArchiveCleanup,
    /// Snapshot of non-MCP children captured at archive time; kept only in
    /// memory so `finish()` can verify `(pid, pgid, command)` before sending
    /// `SIGTERM` (N5) without ever logging or returning raw command lines (N4).
    pub(super) retire_child_targets: Vec<children::ChildProcess>,
    /// PID of the retiring Claude process recorded at archive time for pgid
    /// verification during post-exit child cleanup.
    pub(super) retire_claude_pid: u32,
    /// `Cmd::Deliver` `recorded` channels that arrived while `self.retiring`
    /// was already true. Held until `Driver::finish` releases `residents` and
    /// `lease` (or rejected on archive / SIGTERM timeout).
    pub(super) parked_deliveries: Vec<tokio::sync::oneshot::Sender<LandOutcome>>,
    /// Callers waiting on `Cmd::Retire` (such as `ClaudeCode::archive`) for
    /// this driver to finish releasing `residents`, `journal`, and `lease`.
    pub(super) retire_waiters: Vec<tokio::sync::oneshot::Sender<Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal>>>,
    /// True when `attached()` observed the session was already archived at boot.
    pub(super) archived_at_attach: bool,
    /// A refused weekly window of unknown scope, waiting a few seconds for the
    /// `result` that says whose it was. The limit log's, and nothing else's;
    /// see [`limits::WindowHint`].
    pub(super) limit_hint: limits::HintSlot,
    /// The near window a move ahead of a limit last found nowhere to go for,
    /// as `account window reset`: that outcome is logged once per window
    /// crossing rather than at every quiet point. See [`Driver::rotate_ahead`].
    pub(super) ahead_noted: Option<String>,
    /// Set when a limit ended this session's turn and no account could take
    /// the session over: nothing more goes to the exhausted account until the
    /// limit lifts or somebody acts. See [`Driver::rotate_after_limit`].
    pub(super) hold: Option<Hold>,
    /// The questions claude is blocked on, oldest first: in practice one, since
    /// the turn stops at the first. While any is here the session is waiting
    /// on the user and nothing may end the process or the turn from under it —
    /// see [`Driver::ask`].
    pub(super) asked: Vec<OpenQuestion>,
    /// The tool permission prompts claude is blocked on, oldest first.
    pub(super) pending_permissions: Vec<OpenPermission>,
    /// What the history replayed so far leaves open: questions and permission
    /// prompts nobody has settled yet. Only meaningful while `replaying` is;
    /// settled by [`Driver::settle_questions`].
    pub(super) replay_asked: Vec<OpenQuestion>,
    pub(super) replay_permissions: Vec<OpenPermission>,
    /// The other control requests the history leaves unanswered, by id: each
    /// is declined again when the replay ends, as a refusal is.
    pub(super) replay_declines: Vec<String>,
    /// Whether the history replayed so far lost bytes to the shim's ring. A
    /// question asked inside the lost stretch is invisible to the replay, and
    /// only the record still knows claude is waiting on it — see
    /// [`Driver::recall_questions_lost_in_a_gap`].
    pub(super) replay_gapped: bool,
    /// The count of the think claude is in the middle of, which the
    /// transcript cannot say, for the session feed's activity bar. See
    /// [`droppen_provider::drafts`].
    pub(super) draft: droppen_provider::drafts::DraftWriter,
    /// Set by [`Driver::set_phase`] when the phase moved, and taken by the
    /// next [`Driver::publish`], which pokes the feed again: see `set_phase`.
    /// Atomic only because the driver is shared by reference across awaits.
    pub(super) phase_moved: std::sync::atomic::AtomicBool,
    /// Pending in-session `/model <id>` command waiting for CLI confirmation
    /// (either via a `"Set model to …"` `result` on the same turn, or via a
    /// changed `system:init` model on the immediately following turn).
    pub(super) pending_slash_model: Option<PendingSlashModel>,
    /// Process-scoped lease keeping this resident's extra MCP `rhm1` tokens
    /// live for as long as the process runs.
    pub(super) mcp_lease: Option<Arc<dyn droppen_provider::McpLease>>,
    /// Set by [`Cmd::RefreshMcp`] when extra MCP servers change while this
    /// resident is busy; cleared once replaced.
    pub(super) mcp_refresh: bool,
}
