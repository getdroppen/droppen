//! One resident `claude` per session, fed message after message over stdin.
//!
//! The model this replaces spawned `claude --resume <id> --print -- <prompt>`
//! once per message and read the turn's end off the child's exit. That is a
//! clean thing to implement and a wrong thing to run: the CLI treats the end of
//! a `--print` turn as the end of its life, and gives whatever the turn left
//! running in the background a fixed grace period before collecting it. A user
//! whose agent dispatches long background work therefore had it cut off every
//! ten minutes, and nothing in remote-hand could see why.
//!
//! So a session is now a *process*:
//!
//! ```text
//! claude -p --input-format stream-json --output-format stream-json --verbose
//! ```
//!
//! …started once, held open by [`droppen_provider::shim`], and handed one line of JSON per
//! message. The two events the old model conflated are now separate, and the
//! whole of this file is the consequence:
//!
//! * **a turn ends** when a `{"type":"result"}` line arrives. The composer
//!   unblocks, the phone is notified, the next queued message goes in.
//! * **the session dies** when the process exits. That is a failure only if a
//!   turn was in flight; an idle resident that went away is just an entry to
//!   clean up, and the next message starts a new one.
//!
//! # Who decides what
//!
//! Every mutation of a session's state happens in its driver task, and nowhere
//! else. The send path builds a [`Recipe`] — argv, environment, fingerprint,
//! all the things that need the account store and the uploads directory — and
//! posts it; the driver decides whether that message goes to stdin now, waits
//! in the queue, or needs a differently-configured process first. Putting the
//! decision anywhere else would mean reading a state the driver is free to
//! change in the same breath, and losing that race means two messages in one
//! turn, or a message written to a process that is on its way out.
//!
//! The one exception is the *first* spawn, which the send path does itself so
//! that a `claude` which cannot be launched at all is a refusal of the request
//! that tried, rather than a failure discovered later by somebody watching a
//! session. Respawns belong to the driver, because by then there is a turn to
//! report them against.
//!
//! # Surviving things
//!
//! Three of them, and they are the reason a resident is worth its complexity.
//!
//! * **A server restart.** The process is behind [`droppen_provider::shim`], so killing
//!   this server does not touch it. The next boot re-attaches through the shim
//!   socket named in the journal, replays claude's whole stdout to work out
//!   where the session got to, and carries on — see [`ClaudeCodeRuns::attached`] and
//!   [`Driver::replay`].
//! * **claude falling over mid-turn.** A resume → fork ladder brings the
//!   conversation back and the queue is re-delivered into it, with a crash-loop
//!   breaker so a claude that cannot start at all is not restarted for ever.
//!   See [`Driver::recover`].
//! * **Background work.** A turn can end while claude is still minding tasks it
//!   started — the whole reason `--print` was wrong. Ending the process then
//!   would kill them, so the two things that would (a settings respawn and the
//!   optional idle shutdown) wait for the tasks to finish. See
//!   [`Driver::minding_background`].

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::login::ClaudeCodeLogin;
use crate::quota::RateLimitWindows;
use droppen_accounts::limits::{self, Verdict};
use droppen_accounts::login::Login;
use droppen_accounts::rest::{self, Observation};
use droppen_accounts::rotation::{self, Wait};
use droppen_accounts::store::AccountProvider;
use droppen_base::procs;
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Optional;
use droppen_sessions::account::{AccountRef, LimitClass, RotationOutcome, RotationTrigger};
use droppen_sessions::delivery::{PermissionOption, PermissionState, QuestionState, ReceiptStatus};
use droppen_sessions::{Injection, InjectionRunState, SessionStatus, Source};

use droppen_provider::common::{
    busy_message, new_uuid, AnswerOutcome, PermissionOutcome, PermissionReply, Phase, QueueOutcome, Reply, ResidentState, StopTaskOutcome,
};
use droppen_provider::drafts::Draft;
use droppen_provider::gate::{ClaimError, SessionLease, SpawnGate};
use droppen_provider::permissions::{self, PermissionSpec, Stored as StoredPermission};
use droppen_provider::questions::{self, PermissionRequest, Stored};
use droppen_provider::shim::{self, Link, Output, Sidecars, Spawn};
use droppen_provider::{
    runs, Capabilities, DriverStatesBuilder, InjectError, InjectionRegistry, Placement, Provider, ProviderRuns, Run, RunEntry, RunHost, SendTo, Sent,
    SpawnPermit, StartAt, WrittenAt,
};
mod account_rotation;
mod apply;
mod archive;
mod attach;
mod auto_mode;
mod background;
use droppen_provider::children;
mod driver;
mod driver_state;
mod fingerprint;
mod interactive;
mod journal;
#[cfg(test)]
mod journal_tests;
mod lifecycle;
mod limit_tracking;
mod local_login;
mod mcp;
mod permission_switch;
mod queue;
mod replay;
mod scheduled;
mod spawn;
#[cfg(any(test, feature = "test-support"))]
pub mod test_harness;
#[cfg(test)]
mod tests;
mod types;
mod wire;

#[cfg(any(test, doc, feature = "test-support"))]
use attach::inherited_queue;
#[cfg(any(test, feature = "test-support"))]
use attach::Inherited;
pub use background::TASKS_ON_THE_WIRE;
use background::{BackgroundTasks, TaskProgress, TaskSeen};
use driver_state::{Driver, Turn};
pub(crate) use droppen_provider::rotation::Hold;
pub(crate) use fingerprint::{Fingerprint, Recipe};
use interactive::{OpenPermission, OpenQuestion};
#[cfg(any(test, feature = "test-support"))]
pub use journal::ClaudeRowsExt;
pub(crate) use journal::{ClaudeJournal, ClaudeRun, Queued};
use lifecycle::{Outbound, Selector};
use permission_switch::PermissionSwitch;
use queue::AbsorbWatch;
use scheduled::ScheduledTasks;
#[cfg(test)]
pub(crate) use types::parse_resident_idle;
use types::{
    wait_recorded, Cmd, DeliveryRecord, Pending, ARCHIVE_ACK_TIMEOUT, BOOT_RETIRE_CONCURRENCY, CLOSE_GRACE, DEFAULT_STALE_ARCHIVED, LOG_LINE_CAP,
    READING_RECHECK_EVERY, RECOVERY_STRIKES, RECOVERY_WINDOW, RETIRE_TERM_GRACE, SETTLE_RECHECK, STDERR_TAIL_LINES, STREAM_FLAGS, SUBAGENT_QUIET,
    TRANSCRIPT_SETTLES_AFTER,
};
pub(crate) use types::{Continuation, Delivery, Handle, LandOutcome, Landed, ABSORB_POLL, RECOVERY_BACKOFF, STEER_SETTLE};
pub(super) use types::{PendingSlashModel, RetireReason, RetireStage, ARCHIVE_BUSY_ERR, ARCHIVE_WHILE_APPLYING_ERR};
#[cfg(test)]
use types::{DEFAULT_RESIDENT_IDLE, QUEUE_PREVIEW_CAP};
#[cfg(test)]
use wire::classify;
use wire::{
    answered_in, classify_value, clip, clip_to, init_version, last_lines, recipe_root, running_turn, user_line, user_line_with_blocks, ControlAnswer,
    ControlOutcome, ControlRequest, DeadlineKind, Event, ResultEvent, StdinLine, Wake,
};

/// Claude Code, as the provider registry knows it.
pub struct ClaudeCode {
    /// Its sessions' residents.
    runs: Arc<ClaudeCodeRuns>,
    /// Its CLI's models, per login.
    models: crate::models::ClaudeModels,
}

impl ClaudeCode {
    /// Claude Code, its runs on `registry`'s host.
    pub fn new(registry: Arc<InjectionRegistry>) -> Self {
        let models = crate::models::ClaudeModels::new(registry.host.paths.clone(), registry.host.accounts.clone()).with_runs(registry.host.clone());
        Self {
            runs: ClaudeCodeRuns::new(registry.host.clone(), &registry.instance, registry.decoration.clone()),
            models,
        }
    }

    /// Whether this server holds a resident for session `id`.
    fn holds(&self, id: &str) -> bool {
        self.runs.residents.lock().expect("residents poisoned").contains_key(id)
    }

    /// Its runs, for a test that stands in for a driver or checks whose they
    /// are.
    #[cfg(any(test, feature = "test-support"))]
    pub fn runs(&self) -> &Arc<ClaudeCodeRuns> {
        &self.runs
    }

    /// Claude Code on runs a test made, timed as it needs.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn on(runs: Arc<ClaudeCodeRuns>, registry: &InjectionRegistry) -> Self {
        let models = crate::models::ClaudeModels::new(registry.host.paths.clone(), registry.host.accounts.clone()).with_runs(registry.host.clone());
        Self { runs, models }
    }
}

/// Claude Code's runs: the resident behind each session, and how their
/// drivers are timed, recorded and started. Kept here rather than on the
/// host they run on, whose shared parts — the paths, the runs journal, the
/// feeds — they reach through it.
pub struct ClaudeCodeRuns {
    /// What they run on.
    host: Arc<RunHost>,
    /// The resident claude behind each session, keyed by session id alone —
    /// there is no codex resident, so the source is not part of the key.
    pub(crate) residents: Mutex<std::collections::HashMap<String, Handle>>,
    /// How long a claude turn may make no progress before it is *marked*
    /// stalled. Nothing is ever killed for it; see [`self`].
    stall_after: Duration,
    /// How long a settings change may be parked behind claude's background work
    /// before the process is restarted anyway; `None` to wait for ever.
    ///
    /// A ceiling rather than a policy: parking is right, and the tasks a
    /// resident exists to protect can legitimately run for an hour. What this
    /// stops is the *unbounded* case — a background set that is wrong about
    /// work which is not there, holding a message nobody can stop or take back.
    /// See [`Driver::waited_long_enough`].
    await_background: Option<Duration>,
    /// `DROPPEN_ROTATE_AHEAD_PERCENT`: the used percent of a window at which a
    /// session is moved off its account at the next quiet point, before the
    /// limit refuses a turn; `None` when that is switched off. See
    /// [`Driver::rotate_ahead`].
    rotate_ahead: Option<f64>,
    /// Where claude drops a background task's output file.
    ///
    /// The CLI writes one `<task-id>.output` per background task under
    /// `<root>/<cwd-slug>/<session-id>/tasks/`, and streams into it while the
    /// task runs — so for a `local_bash` task, which has no subagent transcript
    /// anywhere, this is the *only* place on disk that says it is still alive.
    /// [`Driver::subagents_recently_active`] reads it for exactly that
    /// reason.
    ///
    /// A root rather than the directory itself because the slug in the middle is
    /// the working directory with its separators and its non-ASCII mangled, and
    /// reproducing that encoding is a guess; looking for the session id one level
    /// down is not. Overridable so a test can point it at a directory it owns.
    task_root: PathBuf,
    /// Explicit override for the post-turn idle grace period (`None` reads live
    /// `scope::PREFS` including `idleExitSeconds` and `keepPinnedAlive`;
    /// `Some(None)` disables automatic idle exit; `Some(Some(d))` overrides the
    /// grace duration while still respecting `keepPinnedAlive`).
    resident_idle_override: Option<Option<Duration>>,
    /// How long graceful retirement waits after closing stdin before sending
    /// `SIGTERM`. Defaults to [`CLOSE_GRACE`] (`DROPPEN_CLOSE_GRACE_MS`).
    close_grace: Duration,
    /// How long graceful retirement waits after sending `SIGTERM` before timing
    /// out, releasing the boot permit, and rejecting parked sends. Defaults to
    /// [`RETIRE_TERM_GRACE`] (`DROPPEN_RETIRE_TERM_GRACE_MS`).
    retire_term_grace: Duration,
    /// How long an archived session's transcript must stay quiet before a
    /// stuck turn or pending prompt is treated as stale and retired gracefully.
    /// Defaults to [`DEFAULT_STALE_ARCHIVED`] (`DROPPEN_STALE_ARCHIVED_MS`).
    stale_archived_after: Duration,
    /// Bounds concurrent boot-time retirements of already-archived residents.
    retire_semaphore: Arc<tokio::sync::Semaphore>,
    /// Shared process snapshot + MCP config cache (serializes `/bin/ps` across
    /// concurrent drivers and caches `.claude.json` parses off the async runtime).
    process_cache: children::ProcessTableCache,
    /// How long the recovery ladder waits before each restart of a resident
    /// that died unexpectedly: one entry per death inside the breaker's window,
    /// the last reused past the end.
    ///
    /// A field rather than the constant it defaults to so a test can walk the
    /// whole ladder — resume, fork, breaker — without sitting out real
    /// backoffs; production always runs [`RECOVERY_BACKOFF`].
    recovery_backoff: [Duration; 3],
    /// How long a turn opened for a *steered* message is given to prove it
    /// exists before the driver concludes claude answered the message inside
    /// the turn it was handed to.
    ///
    /// The whole of the merged/deferred ambiguity is timed by this, so it is a
    /// field for the same reason [`Self::recovery_backoff`] is: a test has to
    /// be able to watch both outcomes without sitting out the real one.
    /// Production runs [`STEER_SETTLE`], or `DROPPEN_STEER_SETTLE_MS`.
    steer_settle: Duration,
    /// How often a resident holding steered messages looks in the transcript
    /// for claude having taken them into the turn in flight.
    ///
    /// The backstop for a session nobody is watching: a watched one is told the
    /// moment its transcript grows — see [`droppen_provider::ProviderRegistry::transcript_grew`].
    /// Production runs [`ABSORB_POLL`], or `DROPPEN_ABSORB_POLL_MS`.
    absorb_poll: Duration,
    /// What a claude spawn's environment gains before it starts: on the send
    /// path, and for the process an automatic rotation moves a session to,
    /// which a driver builds by itself.
    decoration: Arc<dyn droppen_provider::SpawnDecoration>,
    /// Instance-private directory holding `0600` per-session `--mcp-config`
    /// files for non-chat Claude sessions (`droppen-agents`).
    mcp_configs_dir: PathBuf,
    /// When a quota reading last woke the residents holding a queue; see
    /// [`ClaudeCodeRuns::recheck_holds`].
    reading_recheck: Mutex<Option<Instant>>,
    /// Test-only pause hooks for deterministic concurrency tests.
    #[cfg(any(test, feature = "test-support"))]
    test_pauses: TestPauses,
}

/// One-shot synchronization pause slot used by deterministic concurrency tests.
#[cfg(any(test, feature = "test-support"))]
type PauseSlot = Mutex<Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>>;

/// Test-only pause hooks and deterministic test counters inside [`Driver`] /
/// [`ClaudeCode`] so concurrency tests can synchronize without wall-clock sleeps.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
struct TestPauses {
    /// Pause in [`Driver::on_result`] right before `close_turn`, while the
    /// published mirror still reports `Phase::Working`.
    turn_end: PauseSlot,
    /// Pause at the start of [`Driver::finish`] before `close_turn`, after the
    /// process has exited without recovery and while the mirror may still
    /// report busy state.
    finish_entry: PauseSlot,
    /// Pause in [`Driver::finish`] right after releasing `lease` and before
    /// removing `residents` / closing `rx`.
    finish: PauseSlot,
    /// Pause inside [`ClaudeCode::archive`]'s detached task after the ack
    /// timeout / caller-disconnect branch is selected and right BEFORE
    /// `ack_rx.close()`, so a test can deterministically land a concurrent
    /// driver acceptance right before `close()` + `try_recv()` linearizes.
    archive_before_ack_close: PauseSlot,
    /// Incremented whenever [`ClaudeCode::archive`] enqueues `Cmd::Retire`
    /// into a live resident's `rx`.
    archive_retire_sent: std::sync::atomic::AtomicUsize,
    /// Incremented whenever [`ClaudeCode::archive`] closes `ack_rx` without
    /// driver acceptance (timeout or caller disconnect before ack).
    archive_ack_closed: std::sync::atomic::AtomicUsize,
    /// Incremented whenever [`Driver`] drops an abandoned `Cmd::Retire` whose
    /// `ack` receiver was already closed.
    retire_dropped_closed: std::sync::atomic::AtomicUsize,
    /// Incremented right before [`Driver::recover`] enters its backoff sleep.
    recover_entered: std::sync::atomic::AtomicUsize,
    /// Incremented whenever [`ClaudeCodeRuns::post_to_existing`] enqueues
    /// `Cmd::Deliver` into a live resident's `rx`.
    deliver_enqueued: std::sync::atomic::AtomicUsize,
}

#[cfg(any(test, feature = "test-support"))]
impl TestPauses {
    #[cfg(test)]
    fn install(slot: &PauseSlot) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *slot.lock().expect("test pause poisoned") = Some((entered_tx, release_rx));
        (entered_rx, release_tx)
    }

    fn take(slot: &PauseSlot) -> Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)> {
        slot.lock().expect("test pause poisoned").take()
    }
}

impl ClaudeCodeRuns {
    /// None yet, on `host`, timed as the environment asks. `instance` provides
    /// per-session MCP config storage; `decoration` is what a claude spawn's
    /// environment gains before it starts.
    pub(crate) fn new(
        host: Arc<RunHost>,
        instance: &droppen_instance::instance::InstanceDirs,
        decoration: Arc<dyn droppen_provider::SpawnDecoration>,
    ) -> Arc<Self> {
        let mcp_configs_dir = instance.mcp_configs();
        Arc::new(Self {
            host,
            residents: Mutex::new(std::collections::HashMap::new()),
            // Ten minutes of silence is a *report*, not a sentence: the only
            // thing that happens at this threshold is that the turn is marked.
            stall_after: droppen_provider::env_ms("DROPPEN_STALL_MS", Duration::from_secs(10 * 60)),
            // Half an hour: past every background job short enough that waiting
            // is the obvious answer, and well short of a session that is stuck.
            // Zero means "wait for ever", which is why this does not go through
            // `env_ms` either.
            await_background: match droppen_base::env::var("DROPPEN_AWAIT_BACKGROUND_MS").and_then(|raw| raw.trim().parse::<u64>().ok()) {
                Some(0) => None,
                Some(ms) => Some(Duration::from_millis(ms)),
                None => Some(Duration::from_secs(30 * 60)),
            },
            rotate_ahead: droppen_accounts::rotation::ahead_threshold_from_env(),
            // `/tmp`, not `TMPDIR`: claude writes here, and on macOS `TMPDIR` is
            // a per-process directory under `/var/folders` that it never uses.
            task_root: droppen_base::env::var("DROPPEN_TASK_ROOT").map(PathBuf::from).unwrap_or_else(|| {
                // SAFETY: `getuid` reads the calling process' own uid and cannot fail.
                PathBuf::from(format!("/tmp/claude-{}", unsafe { libc::getuid() }))
            }),
            resident_idle_override: droppen_provider::idle_exit::parse_env_idle_ms(
                droppen_base::env::var(droppen_provider::idle_exit::ENV_VAR).as_deref(),
            ),
            close_grace: droppen_provider::env_ms("DROPPEN_CLOSE_GRACE_MS", CLOSE_GRACE),
            retire_term_grace: droppen_provider::env_ms("DROPPEN_RETIRE_TERM_GRACE_MS", RETIRE_TERM_GRACE),
            stale_archived_after: droppen_provider::env_ms("DROPPEN_STALE_ARCHIVED_MS", DEFAULT_STALE_ARCHIVED),
            retire_semaphore: Arc::new(tokio::sync::Semaphore::new(
                droppen_base::env::var("DROPPEN_BOOT_RETIRE_CONCURRENCY")
                    .and_then(|raw| raw.trim().parse::<usize>().ok())
                    .filter(|&n| n >= 1)
                    .unwrap_or(BOOT_RETIRE_CONCURRENCY),
            )),
            process_cache: children::ProcessTableCache::default(),
            recovery_backoff: RECOVERY_BACKOFF,
            steer_settle: droppen_provider::env_ms("DROPPEN_STEER_SETTLE_MS", STEER_SETTLE),
            absorb_poll: droppen_provider::env_ms("DROPPEN_ABSORB_POLL_MS", ABSORB_POLL),
            decoration,
            mcp_configs_dir,
            reading_recheck: Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            test_pauses: TestPauses::default(),
        })
    }

    #[cfg(test)]
    pub(super) fn install_turn_end_pause(&self) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        TestPauses::install(&self.test_pauses.turn_end)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn take_turn_end_pause(&self) -> Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)> {
        TestPauses::take(&self.test_pauses.turn_end)
    }

    #[cfg(test)]
    pub(super) fn install_finish_entry_pause(&self) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        TestPauses::install(&self.test_pauses.finish_entry)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn take_finish_entry_pause(&self) -> Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)> {
        TestPauses::take(&self.test_pauses.finish_entry)
    }

    #[cfg(test)]
    pub(super) fn install_finish_pause(&self) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        TestPauses::install(&self.test_pauses.finish)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn take_finish_pause(&self) -> Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)> {
        TestPauses::take(&self.test_pauses.finish)
    }

    #[cfg(test)]
    pub(super) fn install_archive_before_ack_close_pause(&self) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        TestPauses::install(&self.test_pauses.archive_before_ack_close)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn take_archive_before_ack_close_pause(&self) -> Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)> {
        TestPauses::take(&self.test_pauses.archive_before_ack_close)
    }

    #[cfg(test)]
    pub(super) fn deliver_enqueued(&self) -> usize {
        self.test_pauses.deliver_enqueued.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn note_deliver_enqueued(&self) {
        self.test_pauses.deliver_enqueued.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(super) fn archive_retire_sent(&self) -> usize {
        self.test_pauses.archive_retire_sent.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn note_archive_retire_sent(&self) {
        self.test_pauses.archive_retire_sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(super) fn archive_ack_closed(&self) -> usize {
        self.test_pauses.archive_ack_closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn note_archive_ack_closed(&self) {
        self.test_pauses.archive_ack_closed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(super) fn retire_dropped_closed(&self) -> usize {
        self.test_pauses.retire_dropped_closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn note_retire_dropped_closed(&self) {
        self.test_pauses.retire_dropped_closed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(super) fn recover_entered(&self) -> usize {
        self.test_pauses.recover_entered.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn note_recover_entered(&self) {
        self.test_pauses.recover_entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl ProviderRuns for ClaudeCodeRuns {
    fn source(&self) -> Source {
        Source::Claude
    }

    fn host(&self) -> &Arc<RunHost> {
        &self.host
    }

    fn add_to(&self, states: &mut DriverStatesBuilder) {
        self.claude_driver_states(states);
    }

    fn cli_name(&self) -> &'static str {
        "claude"
    }

    fn readable(&self, record: &runs::RunRecord) -> bool {
        record.clone().decode::<ClaudeRun>().is_ok()
    }

    fn attach(self: Arc<Self>, record: runs::RunRecord, sidecars: Sidecars, link: Link, lease: SessionLease) {
        match record.decode::<ClaudeRun>() {
            Ok(record) => self.attached(&record, sidecars, link, lease),
            // Only a record it could read is handed over (`readable`).
            Err(error) => tracing::warn!(%error, "a run record cannot be read; that run will not be adopted"),
        }
    }

    fn was_cut_short<'a>(&'a self, record: &'a runs::RunRecord) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            match crate::sessions::claude::find_claude_session_file(&self.host.paths, &record.session_id).await {
                // No transcript at all: the CLI died before writing a line of
                // the turn it was given.
                None => true,
                Some(path) => crate::sessions::claude::claude_activity_status(&path).await == SessionStatus::Running,
            }
        })
    }

    fn last_write<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Option<Instant>> {
        Box::pin(async move {
            crate::sessions::claude::find_claude_session_file(&self.host.paths, id)
                .await?
                .written_at()
                .await
        })
    }

    fn question_holders(&self) -> Vec<String> {
        self.residents.lock().expect("residents poisoned").keys().cloned().collect()
    }

    fn mcp_config_names(&self, record: &runs::RunRecord) -> Vec<String> {
        let mut names = Vec::new();
        if let Some(shim) = record.shim.as_deref() {
            names.push(format!("claude-{shim}.json"));
        }
        // Backward compatibility for residents started by an older build that
        // keyed Claude MCP config files by session id.
        names.push(format!("claude-{}.json", record.session_id));
        names
    }
}

impl Provider for ClaudeCode {
    fn source(&self) -> Source {
        Source::Claude
    }

    /// claude stops to ask (`AskUserQuestion`), and the turn waits for the
    /// answer. An instant chat still runs with every tool disabled: its images
    /// arrive as base64 content blocks in the stream-json user line and its
    /// text files are inlined into the prompt, so nothing is read from disk by
    /// the model.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            questions: true,
            permissions: true,
            chats: true,
            chat_attachments: true,
            chat_inline_attachments: true,
            schedules: true,
            rotations: true,
            transcript_permission_backfill: true,
        }
    }

    fn run(&self) -> &dyn Run {
        self
    }

    fn runs(&self) -> Arc<dyn ProviderRuns> {
        self.runs.clone()
    }

    fn models(&self) -> &dyn droppen_provider::models::Models {
        &self.models
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    /// A session on the local login lives in the user's own root, and an
    /// account spawn runs in this instance's: it is carried over as a copy
    /// ([`crate::sessions::claude::continuation`]).
    fn continue_on_account<'a>(&'a self, id: &'a str, new_id: &'a str) -> BoxFuture<'a, Result<std::path::PathBuf, droppen_provider::ContinueError>> {
        Box::pin(crate::sessions::claude::continuation::copy_local_session(
            &self.runs.host.paths,
            id,
            new_id,
        ))
    }

    fn purge_archived<'a>(
        &'a self,
        _gate: &'a SpawnGate,
        paths: &'a droppen_instance::paths::Paths,
        cutoff_ms: i64,
    ) -> BoxFuture<'a, droppen_sessions::Purged> {
        Box::pin(async move {
            let live = crate::sessions::claude::live_claude_sessions(paths).await;
            let skip = |id: &str| {
                let state = self.resident(id);
                droppen_provider::has_work_in_flight(state.as_ref()) || (live.contains_key(id) && state.is_none())
            };
            crate::sessions::claude::archive::purge_archived(paths, cutoff_ms, &skip).await
        })
    }
}

impl Run for ClaudeCode {
    fn send<'a>(&'a self, gate: &'a SpawnGate, to: SendTo<'a>) -> BoxFuture<'a, Result<Sent, InjectError>> {
        Box::pin(self.runs.claude_send(gate, to))
    }

    fn start<'a>(&'a self, gate: &'a SpawnGate, at: StartAt<'a>) -> BoxFuture<'a, Result<String, InjectError>> {
        Box::pin(self.runs.claude_start(gate, at))
    }

    /// A resident publishes each turn in the runs map, so that is where a
    /// claude session's run is.
    fn injection(&self, id: &str) -> Option<Injection> {
        self.runs.host.run_injection(Source::Claude, id)
    }

    fn resident(&self, id: &str) -> Option<ResidentState> {
        Some(self.runs.residents.lock().expect("residents poisoned").get(id)?.state())
    }

    /// claude keeps a resident between turns, so the honest reading is its
    /// phase *and* its queue. A phase that is not `idle` means a turn is in
    /// flight or the process is still coming up; a queue that is not empty
    /// means work is already waiting behind it, and adding to that is how a
    /// backlog starts — remote-hand's queue never refuses a message, it waits,
    /// so nothing else would ever apply the brake.
    fn schedule_busy(&self, id: &str) -> Option<&'static str> {
        let state = self.resident(id)?;
        if state.phase != Phase::Idle {
            return Some("a turn is still in flight");
        }
        (state.queued > 0).then_some("messages are still queued")
    }

    /// Answers whether or not a resident is running: a page may be open on a
    /// session long before anything is sent to it, and has to be holding the
    /// channel the driver will write into when something is.
    fn draft_watch(&self, id: &str) -> Option<tokio::sync::watch::Receiver<Draft>> {
        Some(self.runs.host.drafts.subscribe(&self.runs.host.key_of(Source::Claude, id)))
    }

    /// Its resident looks for steered messages claude folded into the turn in
    /// flight now rather than at its next poll — see `Driver::absorb` — so the
    /// message leaves the queue on screen in the same moment it appears in the
    /// transcript. Cheap for a resident with nothing steered: it returns at once.
    fn transcript_grew(&self, id: &str) {
        if let Some(handle) = self.runs.residents.lock().expect("residents poisoned").get(id) {
            let _ = handle.tx.send(Cmd::Absorb { nudged: true });
        }
    }

    fn recheck_holds(&self) {
        self.runs.recheck_holds();
    }

    fn drop_queued<'a>(&'a self, id: &'a str, qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        Box::pin(self.runs.drop_queued(id, qid))
    }

    fn steer_queued<'a>(&'a self, id: &'a str, qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        Box::pin(self.runs.steer_queued(id, qid))
    }

    /// The mode alone, with no opinion on the rest; see
    /// [`Run::choice_picked`].
    fn permission_picked(&self, id: &str, permission: &str) {
        self.choice_picked(
            id,
            droppen_provider::PickedChoice {
                permission,
                model: None,
                effort: None,
            },
        );
    }

    /// Switched in place when the process can take it and runs what the
    /// session picked beside it; see `Driver::on_permission_picked`.
    fn choice_picked(&self, id: &str, choice: droppen_provider::PickedChoice<'_>) {
        self.runs.permission_picked(id, choice);
    }

    /// The one CLI here that takes a setting by replacing its process; see
    /// `Driver::apply_settings`.
    fn apply_settings<'a>(&'a self, id: &'a str) -> BoxFuture<'a, droppen_provider::ApplyOutcome> {
        Box::pin(self.runs.apply_settings(id))
    }

    /// The resident, when this server holds one; otherwise a run adopted
    /// from the previous server.
    fn interrupt(&self, id: &str) -> bool {
        if self.holds(id) {
            return self.runs.interrupt_resident(id);
        }
        self.runs.host.interrupt_legacy(&*self.runs, id)
    }

    fn stop_background_task(&self, id: &str, task_id: &str) -> StopTaskOutcome {
        if !self.holds(id) {
            return StopTaskOutcome::NoResident;
        }
        self.runs.stop_resident_task(id, task_id)
    }

    fn open_question(&self, id: &str) -> Option<String> {
        self.runs.open_question(id)
    }

    fn answer_question<'a>(&'a self, id: &'a str, request_id: &'a str, reply: Reply, by: Option<String>) -> BoxFuture<'a, AnswerOutcome> {
        Box::pin(self.runs.answer_question(id, request_id, reply, by))
    }

    fn respond_permission<'a>(
        &'a self,
        id: &'a str,
        request_id: &'a str,
        reply: PermissionReply,
        by: Option<String>,
    ) -> BoxFuture<'a, PermissionOutcome> {
        Box::pin(self.runs.respond_permission(id, request_id, reply, by))
    }

    fn archive_checks_busy(&self) -> bool {
        true
    }

    // Onto this server's hidden list: claude keeps no archive of its own.
    // Mirrors Codex and ACP archive semantics: take the spawn gate, hand
    // `Cmd::Retire { reason: RetireReason::Archive }` to the live resident so
    // the driver serializes the busy check after any already-buffered `result`
    // or in-flight `finish()` teardown instead of rejecting on a stale mirror.
    // Wait up to `ARCHIVE_ACK_TIMEOUT` for driver acceptance/refusal so a
    // driver blocked in recovery backoff or settings respawn still returns 409
    // with `ARCHIVE_BUSY_ERR` promptly (and drops the abandoned command if the
    // caller leaves). Once accepted, waiting for exit, writing the archive
    // marker, and cleaning up run inside a detached task so a mid-retirement
    // client disconnect never leaves a retired session unarchived.
    fn archive<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<droppen_provider::ArchiveCleanup, String>> {
        Box::pin(async move { self.archive_inner(gate, id).await.map_err(droppen_provider::ArchiveRefusal::into_message) })
    }

    fn archive_checked<'a>(
        &'a self,
        gate: &'a SpawnGate,
        id: &'a str,
    ) -> Option<BoxFuture<'a, Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal>>> {
        Some(Box::pin(self.archive_inner(gate, id)))
    }

    fn unarchive<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let _permit = gate.permit().await;
            if !crate::sessions::claude::archive::is_claude_archived(&self.runs.host.paths, id) {
                return Err("Claude session is not archived".to_string());
            }
            if let Some(picks) = self.runs.host.picks.get() {
                picks.clear_permission(Source::Claude, id);
            }
            let restored = crate::sessions::claude::archive::unarchive_claude_session(&self.runs.host.paths, id)
                .await
                .map_err(|_| "unarchive failed".to_string())?;
            if !restored {
                return Err("Claude session is not archived".to_string());
            }
            Ok(())
        })
    }

    fn renew_extra_mcp<'a>(&'a self, gate: &'a SpawnGate, agents: &'a [String]) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if agents.is_empty() || agents.iter().any(|agent| agent == mcp::CLAUDE_AGENT_ID) {
                let _permit = gate.permit().await;
                self.runs.refresh_mcp();
            }
        })
    }
}
