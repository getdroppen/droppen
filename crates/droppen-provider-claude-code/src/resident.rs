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

use droppen_accounts::limits::{self, Verdict};
use crate::login::ClaudeCodeLogin;
use droppen_accounts::login::Login;
use crate::quota::RateLimitWindows;
use droppen_accounts::rest::{self, Observation};
use droppen_accounts::rotation::{self, Wait};
use droppen_accounts::store::AccountProvider;
use droppen_http::openapi_ext::Optional;
use droppen_base::procs;
use droppen_sessions::account::{AccountRef, LimitClass, RotationOutcome, RotationTrigger};
use droppen_sessions::delivery::{PermissionOption, PermissionState, QuestionState, ReceiptStatus};
use droppen_sessions::{Injection, InjectionRunState, SessionStatus, Source};
use droppen_base::time::iso8601;

use droppen_provider::permissions::{self, PermissionSpec, Stored as StoredPermission};
use droppen_provider::questions::{self, PermissionRequest, Stored};
use droppen_provider::shim::{self, Link, Output, Sidecars, Spawn};
use droppen_provider::common::{busy_message, new_uuid, AnswerOutcome, PermissionOutcome, PermissionReply, Phase, QueueOutcome, Reply, ResidentState, StopTaskOutcome};
use droppen_provider::drafts::Draft;
use droppen_provider::gate::{ClaimError, SessionLease, SpawnGate};
use droppen_provider::{runs, Capabilities, DriverStatesBuilder, InjectError, InjectionRegistry, Placement, Provider, ProviderRuns, Run, RunEntry, RunHost, SendTo, Sent, SpawnPermit, StartAt, WrittenAt};
mod account_rotation;
mod background;
use droppen_provider::children;
mod driver;
mod fingerprint;
mod interactive;
mod journal;
mod lifecycle;
mod mcp;
mod queue;
mod replay;
mod scheduled;
mod spawn;
mod types;
mod wire;
#[cfg(any(test, feature = "test-support"))]
pub mod test_harness;
#[cfg(test)]
mod journal_tests;
#[cfg(test)]
mod tests;

pub(crate) use droppen_provider::rotation::Hold;
pub use background::TASKS_ON_THE_WIRE;
use background::{BackgroundTasks, TaskProgress, TaskSeen};
pub(crate) use fingerprint::{Fingerprint, Recipe};
use interactive::{OpenPermission, OpenQuestion};
pub(crate) use journal::{ClaudeJournal, ClaudeRun, Queued};
#[cfg(any(test, feature = "test-support"))]
pub use journal::ClaudeRowsExt;
use lifecycle::Selector;
use queue::AbsorbWatch;
use scheduled::ScheduledTasks;
#[cfg(test)]
pub(crate) use types::parse_resident_idle;
pub(super) use types::{PendingSlashModel, RetireReason, RetireStage, ARCHIVE_BUSY_ERR};
pub(crate) use types::{Continuation, Delivery, Handle, LandOutcome, Landed, ABSORB_POLL, RECOVERY_BACKOFF, STEER_SETTLE};
#[cfg(test)]
use types::{DEFAULT_RESIDENT_IDLE, QUEUE_PREVIEW_CAP};
use types::{
    wait_recorded, Cmd, DeliveryRecord, Pending, ARCHIVE_ACK_TIMEOUT, BOOT_RETIRE_CONCURRENCY, CLOSE_GRACE, DEFAULT_STALE_ARCHIVED, LOG_LINE_CAP,
    READING_RECHECK_EVERY, RECOVERY_STRIKES, RECOVERY_WINDOW, RETIRE_TERM_GRACE, SETTLE_RECHECK, STDERR_TAIL_LINES, STREAM_FLAGS, SUBAGENT_QUIET,
    TRANSCRIPT_SETTLES_AFTER,
};
#[cfg(test)]
use wire::classify;
use wire::{answered_in, classify_value, clip, clip_to, last_lines, recipe_root, running_turn, user_line, user_line_with_blocks, ControlRequest, DeadlineKind, Event, StdinLine, Wake};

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
    pub(crate) fn new(host: Arc<RunHost>, instance: &droppen_instance::instance::InstanceDirs, decoration: Arc<dyn droppen_provider::SpawnDecoration>) -> Arc<Self> {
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
            await_background: match droppen_base::env::var("DROPPEN_AWAIT_BACKGROUND_MS")
                .and_then(|raw| raw.trim().parse::<u64>().ok())
            {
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
    pub(super) fn install_turn_end_pause(
        &self,
    ) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        TestPauses::install(&self.test_pauses.turn_end)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn take_turn_end_pause(
        &self,
    ) -> Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)> {
        TestPauses::take(&self.test_pauses.turn_end)
    }

    #[cfg(test)]
    pub(super) fn install_finish_entry_pause(
        &self,
    ) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        TestPauses::install(&self.test_pauses.finish_entry)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn take_finish_entry_pause(
        &self,
    ) -> Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)> {
        TestPauses::take(&self.test_pauses.finish_entry)
    }

    #[cfg(test)]
    pub(super) fn install_finish_pause(
        &self,
    ) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        TestPauses::install(&self.test_pauses.finish)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn take_finish_pause(
        &self,
    ) -> Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)> {
        TestPauses::take(&self.test_pauses.finish)
    }

    #[cfg(test)]
    pub(super) fn install_archive_before_ack_close_pause(
        &self,
    ) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        TestPauses::install(&self.test_pauses.archive_before_ack_close)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn take_archive_before_ack_close_pause(
        &self,
    ) -> Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)> {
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
        Box::pin(async move { crate::sessions::claude::find_claude_session_file(&self.host.paths, id).await?.written_at().await })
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
        Box::pin(crate::sessions::claude::continuation::copy_local_session(&self.runs.host.paths, id, new_id))
    }

    fn purge_archived<'a>(&'a self, paths: &'a droppen_instance::paths::Paths, cutoff_ms: i64) -> BoxFuture<'a, droppen_sessions::Purged> {
        Box::pin(async move {
            let live = crate::sessions::claude::live_claude_sessions(paths).await;
            let skip = |id: &str| {
                let state = self.resident(id);
                droppen_provider::has_work_in_flight(state.as_ref())
                    || (live.contains_key(id) && state.is_none())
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

    fn respond_permission<'a>(&'a self, id: &'a str, request_id: &'a str, reply: PermissionReply, by: Option<String>) -> BoxFuture<'a, PermissionOutcome> {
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
        Box::pin(async move {
            self.archive_inner(gate, id)
                .await
                .map_err(droppen_provider::ArchiveRefusal::into_message)
        })
    }

    fn archive_checked<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> Option<BoxFuture<'a, Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal>>> {
        Some(Box::pin(self.archive_inner(gate, id)))
    }

    fn unarchive<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let _permit = gate.permit().await;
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

/// Wait for an accepted `Cmd::Retire { reason: Archive }` to finish tearing
/// down the resident, then write the archive marker and clean up session state.
async fn finish_retire_and_archive(
    runs: &ClaudeCodeRuns,
    gate: &SpawnGate,
    id: &str,
    done_rx: tokio::sync::oneshot::Receiver<Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal>>,
) -> Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal> {
    let wait = runs.close_grace + runs.retire_term_grace + Duration::from_secs(5);
    let cleanup = match tokio::time::timeout(wait, done_rx).await {
        Ok(Ok(Ok(report))) => report,
        Ok(Ok(Err(refusal))) => return Err(refusal),
        // Driver dropped before replying: process is already gone.
        Ok(Err(_)) => droppen_provider::ArchiveCleanup::default(),
        Err(_) => {
            return Err(droppen_provider::ArchiveRefusal::Other(
                "Claude session did not stop in time to archive".to_string(),
            ));
        }
    };
    finalize_claude_archive(runs, gate, id).await?;
    Ok(cleanup)
}

/// Acquire `gate`, verify no replacement resident started for `id`, write the
/// Claude archive marker, and clean up MCP configs, stored permission picks,
/// notices, and chat delivery rows.
async fn finalize_claude_archive(runs: &ClaudeCodeRuns, gate: &SpawnGate, id: &str) -> Result<(), droppen_provider::ArchiveRefusal> {
    let _permit = gate.permit().await;
    if runs.residents.lock().expect("residents poisoned").contains_key(id) {
        return Err(droppen_provider::ArchiveRefusal::Busy(ARCHIVE_BUSY_ERR.to_string()));
    }
    crate::sessions::claude::archive::archive_claude_session(&runs.host.paths, id)
        .await
        .map_err(|_| droppen_provider::ArchiveRefusal::Other("archive failed".to_string()))?;
    for record in runs
        .host
        .journal
        .read()
        .into_iter()
        .filter(|r| r.source == Source::Claude && r.session_id == id)
    {
        runs.remove_mcp_config(record.shim.as_deref());
    }
    // Legacy cleanup for residents started under an older build that
    // keyed Claude MCP configs by session id.
    let _ = std::fs::remove_file(runs.mcp_configs_dir.join(format!("claude-{id}.json")));
    // Also clear stored permission pick, notices, and chat delivery rows inside
    // the detached completion path so a mid-retirement caller disconnect never
    // leaves stale mode picks or delivery state behind (idempotent with callers).
    if let Some(picks) = runs.host.picks.get() {
        picks.clear_permission(Source::Claude, id);
    }
    runs.host.clear_notices(Source::Claude, id);
    droppen_sessions::chat_delivery::prune_session(&runs.host.paths, Source::Claude, id);
    runs.host.refresh_list();
    Ok(())
}

impl ClaudeCode {
    /// Whether this server holds a resident for session `id`.
    fn holds(&self, id: &str) -> bool {
        self.runs.residents.lock().expect("residents poisoned").contains_key(id)
    }

    /// Shared implementation backing both [`Run::archive`] and
    /// [`Run::archive_checked`].
    async fn archive_inner(
        &self,
        gate: &SpawnGate,
        id: &str,
    ) -> Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal> {
        let permit = gate.permit().await;
        let retiring = {
            let mut residents = self.runs.residents.lock().expect("residents poisoned");
            match residents.get(id) {
                Some(handle) => {
                    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
                    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
                    if handle
                        .tx
                        .send(Cmd::Retire {
                            reason: RetireReason::Archive,
                            ack: Some(ack_tx),
                            done: Some(done_tx),
                        })
                        .is_ok()
                    {
                        #[cfg(any(test, feature = "test-support"))]
                        self.runs.note_archive_retire_sent();
                        Some((ack_rx, done_rx))
                    } else {
                        // Driver receiver already closed/dropped; clear stale
                        // debris entry (mirrors `post_to_existing`).
                        residents.remove(id);
                        None
                    }
                }
                None => None,
            }
        };
        drop(permit);
        let Some((mut ack_rx, done_rx)) = retiring else {
            finalize_claude_archive(&self.runs, gate, id).await?;
            return Ok(droppen_provider::ArchiveCleanup::default());
        };
        if let Some(gate_arc) = self.runs.host.spawn_gate() {
            let runs = self.runs.clone();
            let id_owned = id.to_string();
            let (mut result_tx, result_rx) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let ack_outcome = tokio::select! {
                    biased;
                    res = &mut ack_rx => Some(res),
                    _ = tokio::time::sleep(ARCHIVE_ACK_TIMEOUT) => None,
                    _ = result_tx.closed() => None,
                };
                let accepted = match ack_outcome {
                    Some(Ok(Ok(()))) => true,
                    Some(Ok(Err(refusal))) => {
                        let _ = result_tx.send(Err(refusal));
                        return;
                    }
                    // Driver dropped before replying: process is already gone;
                    // proceed only if the caller is still waiting.
                    Some(Err(_)) => !result_tx.is_closed(),
                    None => {
                        #[cfg(any(test, feature = "test-support"))]
                        if let Some((entered, release)) = runs.take_archive_before_ack_close_pause() {
                            let _ = entered.send(());
                            let _ = release.await;
                        }
                        // Linearize with the driver's `ack_tx.send(Ok(()))`:
                        // either `close()` wins (driver sees closed ack and
                        // drops `Cmd::Retire` with zero side effects) or
                        // `send(Ok(()))` already won and `try_recv()` sees it,
                        // in which case we MUST finish archiving.
                        ack_rx.close();
                        match ack_rx.try_recv() {
                            Ok(Ok(())) => true,
                            Ok(Err(refusal)) => {
                                let _ = result_tx.send(Err(refusal));
                                return;
                            }
                            Err(_) => {
                                #[cfg(any(test, feature = "test-support"))]
                                runs.note_archive_ack_closed();
                                let _ = result_tx.send(Err(droppen_provider::ArchiveRefusal::Busy(
                                    ARCHIVE_BUSY_ERR.to_string(),
                                )));
                                return;
                            }
                        }
                    }
                };
                if !accepted {
                    return;
                }
                let outcome = finish_retire_and_archive(&runs, &gate_arc, &id_owned, done_rx).await;
                let _ = result_tx.send(outcome);
            });
            return result_rx
                .await
                .unwrap_or_else(|_| Err(droppen_provider::ArchiveRefusal::Other("archive task aborted".to_string())));
        }

        // Fallback when invoked without a `ProviderRegistry` holding the gate.
        match tokio::time::timeout(ARCHIVE_ACK_TIMEOUT, &mut ack_rx).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(refusal))) => return Err(refusal),
            Ok(Err(_)) => {}
            Err(_) => {
                ack_rx.close();
                match ack_rx.try_recv() {
                    Ok(Ok(())) => {}
                    Ok(Err(refusal)) => return Err(refusal),
                    Err(_) => {
                        #[cfg(any(test, feature = "test-support"))]
                        self.runs.note_archive_ack_closed();
                        return Err(droppen_provider::ArchiveRefusal::Busy(ARCHIVE_BUSY_ERR.to_string()));
                    }
                }
            }
        }
        finish_retire_and_archive(&self.runs, gate, id, done_rx).await
    }
}

impl ClaudeCodeRuns {
    /// Take over a resident this server did not start.
    ///
    /// The other half of [`ClaudeCodeRuns::start_resident`], for a boot that
    /// found a live `claude` in the journal. Everything the driver needs is
    /// rebuilt from what survived: the link from the shim socket, the settings
    /// from the record, the session's state from the replay the attach triggers.
    ///
    /// The claim is the caller's to have taken — adoption takes it before
    /// dialling, because a socket that does not answer still leaves a process
    /// running that nobody else may talk to.
    pub(crate) fn attached(self: &Arc<Self>, record: &runs::RunRecord<ClaudeRun>, sidecars: Sidecars, link: Link, lease: SessionLease) {
        // A record from before the fingerprint was written down says *unknown*,
        // and is carried through as unknown rather than as the default. The
        // default is "no flags at all", which is a real and very specific
        // description — one that nothing but a flagless message fits — so
        // reading it out of a record that says nothing is not caution, it is a
        // wrong answer that then throws the session's whole backlog away. See
        // [`Fingerprint::accepted_by`] for what unknown does instead, and
        // [`Driver::take_settings`] for how long it lasts.
        let live = record.payload.fingerprint.clone();
        let Inherited { delivered_ahead, queue } = inherited_queue(&record.session_id, &record.payload.queued, live.as_ref());
        let outstanding = delivered_ahead.len() + queue.len();
        // The ones that did not survive are the tail past the kept prefix: a
        // client that named one is told it failed rather than left waiting.
        for lost in record.payload.queued.iter().skip(outstanding) {
            self.host.note_receipt(Source::Claude, &record.session_id, &lost.id, ReceiptStatus::Failed);
        }
        let shared = Arc::new(Mutex::new(ResidentState {
            // Not `Working`, whatever the replay is about to say: nothing may be
            // written to the process until an `init` has gone past, and until
            // then this is a launch like any other.
            phase: Phase::Starting,
            stalled: false,
            queued: outstanding,
            queued_messages: delivered_ahead
                .iter()
                .map(|pending| pending.preview(true))
                .chain(queue.iter().map(|pending| pending.preview(false)))
                .collect(),
            background: 0,
            tasks: Vec::new(),
            awaiting_background: false,
            turn_started_at: Some(iso8601(SystemTime::now())),
            question: None,
            permission: None,
            model: live.as_ref().and_then(Fingerprint::running_name).map(str::to_owned),
            turbo: None,
        }));
        let (tx, rx) = mpsc::unbounded_channel();
        self.residents.lock().expect("residents poisoned").insert(
            record.session_id.clone(),
            Handle {
                tx: tx.clone(),
                shared: shared.clone(),
            },
        );
        // Published here rather than left to the driver, for the reason
        // [`InjectionRegistry::adopt_all`] runs before the listener at all: the
        // first request after a restart must not be told that a session with a
        // turn in flight has nothing running. What the replay says is a round
        // trip to a shim away, and the composer would be open for all of it. So
        // the pessimistic half goes in now and the driver corrects it — the same
        // bargain [`ClaudeCodeRuns::start_resident`] makes for a cold CLI.
        if record.payload.turn_at.is_some() || outstanding > 0 {
            self.host.publish_run(Source::Claude, &record.session_id, running_turn(&record.session_id));
        }
        // A shim that has written nothing has nothing to replay, which is the
        // everyday shape of a resident spawned and restarted-past before it said
        // a word. Such a driver starts live, exactly like a fresh spawn.
        let replaying = link.total() > 0;
        let archived_at_attach = crate::sessions::claude::archive::is_claude_archived(&self.host.paths, &record.session_id);
        let is_chat = live.as_ref().is_some_and(|fp| fp.chat);
        let (mcp_lease, mcp_refresh) = if archived_at_attach {
            (None, false)
        } else {
            self.rehydrate_claude_mcp_lease(&record.session_id, sidecars.id(), is_chat)
        };
        let driver = Driver {
            runs: self.clone(),
            id: record.session_id.clone(),
            cwd: record.cwd.as_deref().map(PathBuf::from),
            started_at_wall: scheduled::parse_rfc3339_system_time(&record.started_at),
            sidecars,
            link,
            record: record.run_id.clone(),
            live,
            recipe: None,
            tx,
            rx,
            shared,
            lease,
            queue,
            delivered_ahead,
            absorb: AbsorbWatch::default(),
            turn: None,
            ready: false,
            heard: Instant::now(),
            replaying,
            replay_open: false,
            replay_marked: false,
            // What the last server knew and the shim could not: whether a prompt
            // had gone in and not yet been answered.
            pending_turn: record.payload.turn_at,
            idle_since: None,
            seq: 0,
            fatal: None,
            background: BackgroundTasks::default(),
            scheduled: ScheduledTasks::default(),
            awaiting_background: false,
            awaiting_since: None,
            deaths: VecDeque::new(),
            rung: 0,
            recovering: false,
            retiring: false,
            retire_reason: None,
            retire_stage: RetireStage::None,
            retire_deadline: None,
            retire_permit: None,
            boot_retire_waiter: None,
            // Adopted processes may already own turn-spawned children from before
            // the server restarted; never treat them as startup children (N3).
            idle_guard: droppen_provider::idle_exit::IdleChildGuard::new(true),
            retire_cleanup: droppen_provider::ArchiveCleanup::default(),
            retire_child_targets: Vec::new(),
            retire_claude_pid: 0,
            parked_deliveries: Vec::new(),
            retire_waiters: Vec::new(),
            archived_at_attach,
            limit_hint: limits::HintSlot::default(),
            ahead_noted: None,
            // A queue held after a limit stays held across the restart: the
            // alternative is a pump that feeds it straight to the account that
            // refused, and a second decision about the same limit.
            hold: record.payload.hold.clone(),
            asked: Vec::new(),
            pending_permissions: Vec::new(),
            replay_asked: Vec::new(),
            replay_permissions: Vec::new(),
            replay_declines: Vec::new(),
            replay_gapped: false,
            // Empty, whatever the process is in the middle of: see the module
            // docs of `drafts` for why the replay does not rebuild it.
            draft: self.draft_writer(&record.session_id),
            phase_moved: std::sync::atomic::AtomicBool::new(false),
            pending_slash_model: None,
            mcp_lease,
            mcp_refresh,
        };
        // Backfill missing `model`/`effort`/safe `permission` for pre-upgrade
        // residents adopted from `runs.payload.fingerprint`.
        driver.backfill_live_picks();
        tracing::info!(
            session = %record.session_id,
            pid = record.cli_pid,
            shim = ?record.shim,
            turn = ?record.payload.turn_at,
            queued = outstanding,
            steered = driver.delivered_ahead.len(),
            "re-attached to a resident claude that outlived the last server"
        );
        tokio::spawn(driver.run());
    }
}

/// The backlog an attach inherits, split by whether claude already has it.
struct Inherited {
    /// Written to the running process' stdin before the last server stopped,
    /// and still sitting in its buffer.
    delivered_ahead: VecDeque<Pending>,
    /// Never written anywhere.
    queue: VecDeque<Pending>,
}

/// The messages an adopted resident may still be given, out of the ones the
/// record says were waiting.
///
/// Every message this server did not accept itself arrives without an
/// environment — the journal cannot hold one — so the only process it can be
/// delivered to is the one already running. That makes the fingerprint the whole
/// test, and it is applied as a *prefix*: the queue is answered in order, so a
/// message the running process cannot take blocks everything behind it whether
/// it is dropped or kept, and keeping it would only mean a driver that can
/// neither deliver nor restart, waiting for ever.
///
/// # Why a steered message is not simply re-queued
///
/// An attach re-attaches to the *same process*, through the shim socket the
/// journal names. A message that was steered into it went into that process'
/// stdin, and stdin is the process': it survives this server restarting, and
/// the CLI will run it when the turn in front of it ends. Putting it back in
/// the queue would therefore deliver it twice — the exact failure
/// [`Driver::recover`] refuses for a turn that was in flight, for the same
/// reason: the side effects of a prompt run once are not undone by running it
/// again.
///
/// So it goes back where it was, and the only thing that ever re-delivers it is
/// the death of the process holding it — see [`Driver::requeue_delivered`],
/// which runs against a pipe that is provably closed.
///
/// # A `live` nobody wrote down
///
/// Then nothing is vetoed. These messages were accepted by the server that
/// started the process, against the fingerprint it knew and this one does not,
/// and re-judging them with *less* information than the decision was first made
/// with can only be wrong more often. The queue is kept whole and the first
/// message to bring a recipe says what the process is.
fn inherited_queue(session: &str, queued: &[Queued], live: Option<&Fingerprint>) -> Inherited {
    let mut inherited = Inherited {
        delivered_ahead: VecDeque::new(),
        queue: VecDeque::new(),
    };
    for (index, message) in queued.iter().enumerate() {
        // …with one exception: a message that differs from the running process
        // in its login alone. That is what an account rotation leaves behind
        // when the server restarts while its continuation waits for background
        // work — the continuation and everything retargeted behind it name the
        // new account — and it is kept for the pump to rebuild a recipe for,
        // from the session's binding. One that does not match the binding is
        // failed out loud there, as before. See [`Driver::recipe_for_binding`].
        let kept_for_rebinding = live.is_some_and(|live| message.fingerprint.fits_but_for_login(live));
        if !message.fingerprint.accepted_by(live) && !kept_for_rebinding {
            tracing::warn!(
                session = %session,
                dropped = queued.len() - index,
                "a message waiting for settings this server cannot reproduce did not survive the restart"
            );
            break;
        }
        let pending = Pending {
            // A record from before the queue was addressable has no id, and a
            // message with no id is one no route could ever name. Minting one
            // keeps the message and gives it a handle.
            id: if message.id.is_empty() { new_uuid() } else { message.id.clone() },
            text: message.text.clone(),
            images: message.images.clone(),
            files: message.files.clone(),
            fingerprint: message.fingerprint.clone(),
            recipe: None,
            rotation_attempt: message.rotation_attempt,
            continuation: message.continuation.clone(),
        };
        if message.steered {
            inherited.delivered_ahead.push_back(pending);
        } else {
            inherited.queue.push_back(pending);
        }
    }
    inherited
}

// ------------------------------------------------------------------ the turn

/// The turn in flight: one message, and everything it produces.
struct Turn {
    /// What the API reports as this session's injection.
    run: Arc<RunEntry>,
    /// How far through claude's stdout this turn's prompt was written.
    ///
    /// The offset the journal records, kept here so that every rewrite of the
    /// record can restate it rather than having to remember whether it already
    /// had. See [`ClaudeRun::turn_at`].
    at: u64,
    /// Distinguishes this turn from the next, so a ladder rung that comes due
    /// after it ended cannot signal the turn that replaced it.
    seq: u64,
    /// The rung the interrupt ladder is on; `None` until Stop is pressed.
    ladder: Option<u8>,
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
    provisional: bool,
    /// The [`Pending::rotation_attempt`] of the message this turn answers; `0`
    /// for a turn claude opened by itself.
    rotation_attempt: u8,
}

// ---------------------------------------------------------------- the driver

/// The one task that owns a resident: its link, its queue and its state.
struct Driver {
    runs: Arc<ClaudeCodeRuns>,
    /// The session id the transcript is under, which `system:init` may correct.
    id: String,
    /// Working directory the resident runs in, used to read `<cwd>/.mcp.json`
    /// when distinguishing MCP children from non-MCP background processes.
    cwd: Option<PathBuf>,
    /// Wall-clock time when this process was launched, used as a fallback
    /// stale-age reference for archived sessions that never produced a transcript.
    started_at_wall: Option<SystemTime>,
    sidecars: Sidecars,
    link: Link,
    /// This process' `runs.json` entry.
    record: String,
    /// The settings the live process was started with, and what every message
    /// is compared against.
    ///
    /// `None` is "nobody wrote them down": a record from before the journal
    /// carried a fingerprint, adopted by a server new enough to look for one.
    /// Never a guess — see [`Fingerprint::accepted_by`] — and never for long:
    /// [`Driver::take_settings`] fills it in from the first message that brings
    /// a recipe and heals the record on disk at the same time, so an unknown
    /// survives at most one message rather than every restart from here on.
    live: Option<Fingerprint>,
    /// The whole recipe, for a process this server started.
    ///
    /// `None` after an attach. The journal records the settings but not the argv
    /// and emphatically not the environment — it holds an account's token — so a
    /// resident inherited from a previous server cannot be respawned from what is
    /// on disk. The first message to arrive fixes that: a message whose
    /// fingerprint fits the running process describes a process equivalent to it,
    /// which is precisely what a respawn needs. Until then the recovery ladder
    /// has nothing to spawn and says so.
    recipe: Option<Recipe>,
    /// A clone of the driver's own inbox, for the ladder's timers.
    tx: mpsc::UnboundedSender<Cmd>,
    rx: mpsc::UnboundedReceiver<Cmd>,
    shared: Arc<Mutex<ResidentState>>,
    /// The session's claim: released when the process is gone, and not before.
    lease: SessionLease,
    queue: VecDeque<Pending>,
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
    delivered_ahead: VecDeque<Pending>,
    /// Where the driver has read the transcript up to, looking for those folds.
    absorb: AbsorbWatch,
    turn: Option<Turn>,
    /// False until `system:init`. Nothing may be written before it.
    ready: bool,
    /// When claude last said anything at all, for the stall watchdog.
    heard: Instant,
    /// Whether what the link is handing out is still the session's history.
    ///
    /// True only for a driver built by [`ClaudeCodeRuns::attached`], and only
    /// until the replay reaches the offset the shim reported. Nothing may act
    /// while it holds — see [`Driver::replay`].
    replaying: bool,
    /// Whether the history replayed so far ends in the middle of a turn.
    ///
    /// Only meaningful while `replaying` is; settled and cleared by
    /// [`Driver::settle_replay`].
    replay_open: bool,
    /// Whether the replay has walked past the journal's turn mark without yet
    /// meeting that turn's `result` — the window in which an `init` is the
    /// turn's own first output rather than a fresh process' preamble ending.
    replay_marked: bool,
    /// The stdout offset the journal says a turn was written in at.
    ///
    /// Only ever set by [`ClaudeCodeRuns::attached`], and only until the
    /// replay walks past it. It is the half of the session's state that claude's
    /// stdout cannot carry — see [`ClaudeRun::turn_at`] — and it is
    /// consumed exactly like a line of the replay, in its place in the stream,
    /// so that a `result` recorded after it still ends the turn it opened.
    pending_turn: Option<u64>,
    /// When this resident last had nothing at all to do, for the idle shutdown.
    ///
    /// `None` whenever it does have something to do, so the clock starts from
    /// the moment the session went quiet rather than from the last tick.
    idle_since: Option<Instant>,
    seq: u64,
    /// Set when the driver is ending for a reason the tombstone cannot explain
    /// — a respawn whose replacement would not start, or a recovery ladder that
    /// ran out of rungs.
    fatal: Option<String>,
    /// The background tasks claude has started and not yet reported finished.
    ///
    /// Keyed by id rather than counted, because the authoritative event —
    /// `system:background_tasks_changed` — carries the whole live list every
    /// time it changes, so the honest thing to do with it is to replace the map.
    /// That also makes the whole mechanism replay-safe for free: re-running the
    /// history converges on the last list claude published, however many
    /// `task_started` lines went past on the way.
    background: BackgroundTasks,
    /// In-process session-only scheduled work (`CronCreate`, `/loop`,
    /// `ScheduleWakeup`) observed from the main thread's tool calls/results.
    scheduled: ScheduledTasks,
    /// Set when the head of the queue is waiting for background work to finish
    /// before its settings change may restart the process.
    awaiting_background: bool,
    /// When that wait began, for the ceiling on it.
    ///
    /// Separate from the flag because the flag is set and cleared on every pass
    /// through the pump — the watchdog re-pumps a parked driver once a minute —
    /// and a clock restarted by each of those would never run out.
    awaiting_since: Option<Instant>,
    /// When this resident's process died, for the crash-loop breaker.
    deaths: VecDeque<Instant>,
    /// Which rung of the recovery ladder the next respawn is on: 0 = resume,
    /// 1 = fork. Reset once a replacement gets as far as `system:init`.
    rung: u8,
    /// True from a recovery respawn until its replacement says `init`: the
    /// window in which a death with no turn and no queue is still the
    /// ladder's business rather than an idle process ending.
    recovering: bool,
    /// Set when this server is ending the process on purpose and an exit is
    /// therefore not a crash (idle grace retirement, archive, or boot cleanup).
    retiring: bool,
    /// Why this resident is retiring, once `self.retiring` is set.
    retire_reason: Option<RetireReason>,
    /// Current stage of graceful retirement (`StdinClosed` -> `SigtermSent` -> `TimedOut`).
    retire_stage: RetireStage,
    /// Next escalation deadline for an active graceful retirement.
    retire_deadline: Option<tokio::time::Instant>,
    /// Semaphore permit held while retiring an already-archived resident at boot.
    retire_permit: Option<tokio::sync::OwnedSemaphorePermit>,
    /// Abort handle of the single background waiter task acquiring a boot
    /// retirement semaphore slot when all slots are busy (avoids 100 ms polling
    /// and repeated directory scans while keeping the driver loop responsive).
    boot_retire_waiter: Option<tokio::task::AbortHandle>,
    /// Shared idle-retirement child-guard state (async guard re-arm, startup
    /// children, ceiling timer, and semaphore retry backoff).
    idle_guard: droppen_provider::idle_exit::IdleChildGuard,
    /// Side effects (cancelled scheduled tasks, terminated/surviving non-MCP
    /// children) captured when archiving a live resident, returned to
    /// `retire_waiters`.
    retire_cleanup: droppen_provider::ArchiveCleanup,
    /// Snapshot of non-MCP children captured at archive time; kept only in
    /// memory so `finish()` can verify `(pid, pgid, command)` before sending
    /// `SIGTERM` (N5) without ever logging or returning raw command lines (N4).
    retire_child_targets: Vec<children::ChildProcess>,
    /// PID of the retiring Claude process recorded at archive time for pgid
    /// verification during post-exit child cleanup.
    retire_claude_pid: u32,
    /// `Cmd::Deliver` `recorded` channels that arrived while `self.retiring`
    /// was already true. Held until `Driver::finish` releases `residents` and
    /// `lease` (or rejected on archive / SIGTERM timeout).
    parked_deliveries: Vec<tokio::sync::oneshot::Sender<LandOutcome>>,
    /// Callers waiting on `Cmd::Retire` (such as `ClaudeCode::archive`) for
    /// this driver to finish releasing `residents`, `journal`, and `lease`.
    retire_waiters: Vec<tokio::sync::oneshot::Sender<Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal>>>,
    /// True when `attached()` observed the session was already archived at boot.
    archived_at_attach: bool,
    /// A refused weekly window of unknown scope, waiting a few seconds for the
    /// `result` that says whose it was. The limit log's, and nothing else's;
    /// see [`limits::WindowHint`].
    limit_hint: limits::HintSlot,
    /// The near window a move ahead of a limit last found nowhere to go for,
    /// as `account window reset`: that outcome is logged once per window
    /// crossing rather than at every quiet point. See [`Driver::rotate_ahead`].
    ahead_noted: Option<String>,
    /// Set when a limit ended this session's turn and no account could take
    /// the session over: nothing more goes to the exhausted account until the
    /// limit lifts or somebody acts. See [`Driver::rotate_after_limit`].
    hold: Option<Hold>,
    /// The questions claude is blocked on, oldest first: in practice one, since
    /// the turn stops at the first. While any is here the session is waiting
    /// on the user and nothing may end the process or the turn from under it —
    /// see [`Driver::ask`].
    asked: Vec<OpenQuestion>,
    /// The tool permission prompts claude is blocked on, oldest first.
    pending_permissions: Vec<OpenPermission>,
    /// What the history replayed so far leaves open: questions and permission
    /// prompts nobody has settled yet. Only meaningful while `replaying` is;
    /// settled by [`Driver::settle_questions`].
    replay_asked: Vec<OpenQuestion>,
    replay_permissions: Vec<OpenPermission>,
    /// The other control requests the history leaves unanswered, by id: each
    /// is declined again when the replay ends, as a refusal is.
    replay_declines: Vec<String>,
    /// Whether the history replayed so far lost bytes to the shim's ring. A
    /// question asked inside the lost stretch is invisible to the replay, and
    /// only the record still knows claude is waiting on it — see
    /// [`Driver::recall_questions_lost_in_a_gap`].
    replay_gapped: bool,
    /// The count of the think claude is in the middle of, which the
    /// transcript cannot say, for the session feed's activity bar. See
    /// [`droppen_provider::drafts`].
    draft: droppen_provider::drafts::DraftWriter,
    /// Set by [`Driver::set_phase`] when the phase moved, and taken by the
    /// next [`Driver::publish`], which pokes the feed again: see `set_phase`.
    /// Atomic only because the driver is shared by reference across awaits.
    phase_moved: std::sync::atomic::AtomicBool,
    /// Pending in-session `/model <id>` command waiting for CLI confirmation
    /// (either via a `"Set model to …"` `result` on the same turn, or via a
    /// changed `system:init` model on the immediately following turn).
    pending_slash_model: Option<PendingSlashModel>,
    /// Process-scoped lease keeping this resident's extra MCP `rhm1` tokens
    /// live for as long as the process runs.
    mcp_lease: Option<Arc<dyn droppen_provider::McpLease>>,
    /// Set by [`Cmd::RefreshMcp`] when extra MCP servers change while this
    /// resident is busy; cleared once replaced.
    mcp_refresh: bool,
}
