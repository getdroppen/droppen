//! The host every provider's runs share ([`RunHost`]) and the registry over
//! it ([`InjectionRegistry`]): a run's entry and state, the runs map and its
//! journal, the watchdog's timings, whom a change is told to, and what a
//! provider's runs implement over the host ([`ProviderRuns`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;

use droppen_base::time::iso8601;
use droppen_instance::identity::ServerId;
use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use droppen_sessions::{Injection, InjectionRunState, SessionRef, Source};

use crate::decoration::SpawnDecoration;
#[cfg(any(test, feature = "test-support"))]
use crate::testing;
use crate::traits::{Alerts, ExtraSecrets, PermissionPicks, SessionFeeds, StalePicks};
use crate::{drafts, gate, idle_exit, pending, permissions, questions, receipts, runs, shim};

#[cfg(doc)]
use crate::registry::ProviderRegistry;
#[cfg(doc)]
use droppen_base::procs;

/// One run's mutable state.
pub struct RunState {
    /// Running, or how it ended.
    pub state: InjectionRunState,
    /// Why it failed, when it did.
    pub error: Option<String>,
    /// Whether it ended because it was stopped.
    pub interrupted: bool,
    pub(crate) started_at: String,
    /// When it ended, once it has.
    pub finished_at: Option<String>,
    /// `None` once the child has exited.
    pub(crate) pid: Option<u32>,
    /// What [`procs::start_token`] said about [`RunState::pid`] when the run was
    /// last known to be that process, so a signal can prove it still is.
    ///
    /// `None` on a run this server spawned, and that is not a gap: its CLI is
    /// still an unreaped child of this process, and the kernel cannot hand a pid
    /// out again before its parent has reaped it. Only an inherited pid — a
    /// number the previous server wrote in a file — needs the proof.
    pub(crate) pid_token: Option<String>,
    pub(crate) last_progress: Instant,
    pub(crate) idle_killed: bool,
    /// The session id the watchdog checks the transcript mtime of; a codex run
    /// re-points it once the real thread id is known.
    pub(crate) current_id: String,
    /// Identifies this run in `runs.json`, so completion removes its own entry.
    pub(crate) run_id: String,
    /// This run's cross-instance claim on the session, held for exactly as long
    /// as the CLI is running. `None` once it has finished, and on a run that
    /// never launched.
    pub(crate) lock: Option<gate::SessionLease>,
}

impl RunState {
    fn to_injection(&self) -> Injection {
        Injection {
            state: self.state,
            error: droppen_http::openapi_ext::Nullable(self.error.clone()),
            interrupted: self.interrupted,
            started_at: self.started_at.clone(),
            finished_at: droppen_http::openapi_ext::Nullable(self.finished_at.clone()),
        }
    }
}

/// A live or finished run.
pub struct RunEntry {
    /// Its state, which its driver or watcher writes.
    pub state: Mutex<RunState>,
    /// Flipped once the child has exited and the final state has been written.
    ///
    /// A `watch` rather than a `Notify`: `notify_waiters` stores no permit, so a
    /// waiter that arrives after the run finished — which is exactly what the
    /// codex handshake does when stdout closes first — would wait forever.
    pub finished: tokio::sync::watch::Sender<bool>,
}

impl RunEntry {
    /// A `Running` turn of session `id` in a resident process: one that
    /// outlives the turn, so the run has no process and no journal entry of
    /// its own.
    pub fn resident_turn(id: &str) -> Arc<Self> {
        let (finished, _) = tokio::sync::watch::channel(false);
        Arc::new(RunEntry {
            state: Mutex::new(RunState {
                state: InjectionRunState::Running,
                error: None,
                interrupted: false,
                started_at: iso8601(std::time::SystemTime::now()),
                finished_at: None,
                // The pid is the resident's, and the resident is not this turn's to
                // end: Stop goes through the driver's ladder, which is the reason
                // nothing here is allowed to signal it directly.
                pid: None,
                pid_token: None,
                last_progress: Instant::now(),
                idle_killed: false,
                current_id: id.to_string(),
                // The journal entry belongs to the *process*, not to the turn, so a
                // turn ending must never retire it.
                run_id: String::new(),
                lock: None,
            }),
            finished,
        })
    }

    /// This run's state, in the shape the API speaks.
    pub fn injection(&self) -> Injection {
        self.state.lock().expect("run state poisoned").to_injection()
    }
}

/// Every run remote-hand started, keyed [`SessionRef::scoped_key`].
///
/// The TypeScript keeps two module-level maps. Here they are one registry that
/// lives in the application state, so two servers in one process do not kill
/// each other's children.
///
/// What every provider's runs share: the runs map and its journal, the
/// receipts, questions and drafts, whom a change is told to, the accounts a
/// start is placed on, and the watchdog's timings. Each provider's own runs
/// reach it through themselves (`codex::app_server::CodexRuns`,
/// `claude_code::resident::ClaudeCodeRuns`, `acp::AcpRuns`).
pub struct RunHost {
    /// The stored logins, for one job only: taking the credentials this server
    /// injected back out of whatever the CLI printed. See
    /// [`RunHost::redact`].
    pub accounts: Arc<droppen_accounts::store::AccountsStore>,
    /// The quota readings, for one job only: every `rate_limit_event` a
    /// resident's claude writes is a reading of the login it runs on, and the
    /// driver files it here. The same handle `droppen_drive::Drive::quota`
    /// serves the panel from, so a reading is on the panel the moment it lands.
    pub quota: Arc<droppen_accounts::quota::QuotaCache>,
    /// This server's name, so the keys below can say whose they are.
    ///
    /// Only ever this process' own: everything keyed by it is in memory and
    /// dies with the registry. See [`RunHost::key_of`].
    server: ServerId,
    pub(crate) runs: Mutex<HashMap<String, Arc<RunEntry>>>,
    /// Where a resident's shim leaves its socket, stderr tail and tombstone.
    pub shim_dir: PathBuf,
    /// How long a codex run may make no progress before it is ended.
    pub(crate) idle_timeout: Duration,
    /// How long each rung of a resident's interrupt ladder waits for the turn to
    /// end before the next signal.
    ///
    /// The ladder starts polite — a `control_request` that ends the turn and
    /// leaves the process alive — and escalates only because a wedged CLI cannot
    /// answer it. Five seconds is well past what a healthy claude takes to write
    /// the turn's `result`, and short enough that a Stop button still feels like
    /// one.
    pub interrupt_step: Duration,
    /// How often the watchdog checks.
    pub watchdog_interval: Duration,
    /// Where transcripts are discovered, for the idle watchdog.
    pub paths: Arc<Paths>,
    /// The record of in-flight runs, in this server's own instance directory.
    pub journal: runs::RunsFile,
    /// The session feed and the list feed, told when a driver changes something
    /// no file shows. Set once, at startup; empty in tests that build no app.
    listeners: std::sync::OnceLock<Listeners>,
    /// Where the drivers send a turn's end, a question and a rotation for the
    /// phone. Set once, at startup; empty in tests that build no app.
    pub alerts: std::sync::OnceLock<Arc<dyn Alerts>>,
    /// Where a driver puts a session's permission pick back when the mode it
    /// picked could not be run. Set once, at startup; empty in tests that build
    /// no app.
    pub picks: std::sync::OnceLock<Arc<dyn PermissionPicks>>,
    /// Additional stored credential values (such as instance-scoped extra MCP
    /// server headers and env vars) to strip via exact-value redaction in
    /// [`RunHost::redact`]. Set once, at startup; empty in tests that build no
    /// drive.
    pub(crate) extra_secrets: std::sync::OnceLock<Arc<dyn ExtraSecrets>>,
    /// The idempotency claims and receipts of messages a client named, in
    /// this instance's database. The drivers report into it by queue id; see
    /// [`receipts`].
    receipts: Arc<receipts::Receipts>,
    /// Crash-recovery rows for unsettled non-shim messages; see [`pending`].
    pending: pending::PendingMessages,
    /// The questions claude stopped to ask, in this instance's database. The
    /// drivers open and close them; the answer routes compare-and-set them.
    /// See [`questions`].
    pub(crate) questions: Arc<questions::Questions>,
    /// The tool permission prompts agents stopped to ask, in this instance's
    /// database. See [`permissions`].
    pub(crate) permissions: Arc<permissions::Permissions>,
    /// What each resident claude is thinking right now, as a running count;
    /// written by the drivers, read by the session feeds. See [`drafts`].
    pub drafts: drafts::Drafts,
    /// Per-session user-visible notices recorded by providers (e.g. when a
    /// stored cold-resume setting was skipped on Codex because it is no longer
    /// supported). Keyed by `"<source>/<id>"`.
    pub(crate) notices: Mutex<HashMap<String, Vec<String>>>,
    /// What each session was told of its account's windows about to run out
    /// with nowhere to move ahead to; see [`crate::rotation::StuckNotices`].
    pub stuck_notices: crate::rotation::StuckNotices,
    /// Shared concurrency limit for graceful idle retirements across all
    /// providers (L12: prevents CPU/I/O spikes when switching from `0` to `N`
    /// seconds wakes many idle drivers simultaneously).
    retire_semaphore: Arc<tokio::sync::Semaphore>,
    /// What the spawn gate and the session's claim were at each traced point
    /// of a spawn; see [`testing::Step`].
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) steps: Mutex<Vec<testing::Step>>,
    /// The spawn gate of the provider registry over this host, while that
    /// registry lasts: one registry per host, as two would each run a part
    /// of one source's sessions ([`Self::hold_gate`]). The steps are read off
    /// it.
    pub(crate) gate: Mutex<Weak<gate::SpawnGate>>,
}

/// The host whose runs every provider shares ([`RunHost`]), what a provider
/// needs to make its own runs on it, and where the runs the previous server
/// left behind are adopted ([`Self::adopt_all`]), each by the provider of its
/// CLI.
///
/// Made by [`InjectionRegistry::new`] alone (or, for a test, by
/// `testing::injection_registry_on`), never as a struct literal: its fields
/// are read everywhere, but no other crate builds one.
#[non_exhaustive]
pub struct InjectionRegistry {
    /// What its runs share with every provider's.
    pub host: Arc<RunHost>,
    /// This server's own instance directory, where a provider keeps what is
    /// its runs' alone (Claude Code's flight recordings).
    pub instance: InstanceDirs,
    /// What a claude spawn's environment gains before it starts: on the send
    /// path, and for the process an automatic rotation moves a session to,
    /// which a driver builds by itself.
    pub decoration: Arc<dyn SpawnDecoration>,
}

/// How a host's watchdog and interrupt ladder are timed.
pub(crate) struct Timings {
    /// [`RunHost::idle_timeout`].
    pub(crate) idle_timeout: Duration,
    /// [`RunHost::interrupt_step`].
    pub(crate) interrupt_step: Duration,
    /// [`RunHost::watchdog_interval`].
    pub(crate) watchdog_interval: Duration,
}

/// Whoever follows a session from outside the driver: the per-session feed and
/// the session list.
struct Listeners {
    feeds: Arc<dyn SessionFeeds>,
    refresh: droppen_http::refresh::Refresh,
}

/// A duration from the environment, in milliseconds, or the fallback
/// ([`droppen_base::env::var`]).
pub fn env_ms(name: &str, fallback: Duration) -> Duration {
    droppen_base::env::var(name)
        .and_then(|raw| raw.parse::<f64>().ok())
        .filter(|ms| ms.is_finite() && *ms > 0.0)
        .map(Duration::from_secs_f64_millis)
        .unwrap_or(fallback)
}

trait DurationFromMillis {
    fn from_secs_f64_millis(ms: f64) -> Duration;
}
impl DurationFromMillis for Duration {
    fn from_secs_f64_millis(ms: f64) -> Duration {
        Duration::from_secs_f64(ms / 1000.0)
    }
}

impl InjectionRegistry {
    /// A registry with the timeouts the environment asks for.
    ///
    /// Runs are killed for being *stuck*, never for taking long: a healthy
    /// agentic run can legitimately work for hours, and a wall-clock cap would
    /// execute it mid-task.
    ///
    /// `instance` says where the session shims go and where a provider keeps
    /// what is its runs' alone ([`InjectionRegistry::instance`]), and it is the
    /// only per-instance thing here: the session claims deliberately live one
    /// level up, in the data directory every instance shares. `decoration` is
    /// what a claude spawn's environment gains before it starts.
    pub fn new(
        paths: Arc<Paths>,
        instance: &InstanceDirs,
        accounts: Arc<droppen_accounts::store::AccountsStore>,
        quota: Arc<droppen_accounts::quota::QuotaCache>,
        decoration: Arc<dyn SpawnDecoration>,
    ) -> Arc<Self> {
        Arc::new(Self {
            host: RunHost::new(paths, instance, accounts, quota),
            instance: instance.clone(),
            decoration,
        })
    }
}

/// Policy for applying a session's stored permission pick on a live process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivePermissionPolicy {
    /// Never apply stored picks (instant chats).
    Ignore,
    /// Only tighten a dangerous or unknown live process to a stored safe mode;
    /// leave safe-to-safe transitions unchanged (ACP, Claude Code).
    TightenDangerous,
    /// Apply any stored pick unless it would widen a safe or unknown live
    /// process into a dangerous mode (Codex, Antigravity).
    ApplyNonWidening,
}

/// Effective permission resolved for a live turn or steer ([`RunHost::live_permission`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LivePermission {
    /// Keep the running process's current permission mode.
    KeepLive,
    /// Permission explicitly specified on the message itself.
    Explicit(String),
    /// Permission adopted from the session's stored pick at dequeue or steer time.
    Stored(String),
}

impl RunHost {
    /// The host of a registry's runs, the watchdog timed as the environment
    /// asks ([`InjectionRegistry::new`]).
    fn new(
        paths: Arc<Paths>,
        instance: &InstanceDirs,
        accounts: Arc<droppen_accounts::store::AccountsStore>,
        quota: Arc<droppen_accounts::quota::QuotaCache>,
    ) -> Arc<Self> {
        let timings = Timings {
            idle_timeout: env_ms("DROPPEN_IDLE_TIMEOUT_MS", Duration::from_secs(20 * 60)),
            interrupt_step: env_ms("DROPPEN_INTERRUPT_STEP_MS", Duration::from_secs(1)),
            watchdog_interval: env_ms("DROPPEN_WATCHDOG_INTERVAL_MS", Duration::from_secs(60)),
        };
        Self::timed(paths, instance, accounts, quota, timings)
    }

    /// The host of a registry's runs, the watchdog timed by `timings`.
    pub(crate) fn timed(
        paths: Arc<Paths>,
        instance: &InstanceDirs,
        accounts: Arc<droppen_accounts::store::AccountsStore>,
        quota: Arc<droppen_accounts::quota::QuotaCache>,
        timings: Timings,
    ) -> Arc<Self> {
        let db = droppen_instance::db::at(paths.instance_db());
        let receipts = Arc::new(receipts::Receipts::new(db.clone()));
        let questions = Arc::new(questions::Questions::new(db.clone()));
        let permissions = Arc::new(permissions::Permissions::new(db.clone()));
        Arc::new(Self {
            receipts,
            pending: pending::PendingMessages::new(db.clone()),
            questions,
            permissions,
            accounts,
            quota,
            server: ServerId::local(&paths),
            runs: Mutex::new(HashMap::new()),
            shim_dir: instance.session_shims(),
            idle_timeout: timings.idle_timeout,
            interrupt_step: timings.interrupt_step,
            watchdog_interval: timings.watchdog_interval,
            journal: runs::RunsFile::with_db(db),
            listeners: std::sync::OnceLock::new(),
            alerts: std::sync::OnceLock::new(),
            picks: std::sync::OnceLock::new(),
            extra_secrets: std::sync::OnceLock::new(),
            drafts: drafts::Drafts::default(),
            notices: Mutex::new(HashMap::new()),
            stuck_notices: crate::rotation::StuckNotices::default(),
            retire_semaphore: Arc::new(tokio::sync::Semaphore::new(idle_exit::IDLE_RETIRE_CONCURRENCY)),
            #[cfg(any(test, feature = "test-support"))]
            steps: Mutex::new(Vec::new()),
            gate: Mutex::new(Weak::new()),
            paths,
        })
    }

    /// Give the drivers someone to tell. Called once, when the application
    /// state is assembled; a second call is ignored.
    pub fn attach_listeners(&self, feeds: Arc<dyn SessionFeeds>, refresh: droppen_http::refresh::Refresh) {
        let _ = self.listeners.set(Listeners { feeds, refresh });
    }

    /// Give the drivers somewhere to send their alerts. Called once, when the
    /// application state is assembled and before any driver runs; a second
    /// call is ignored.
    pub fn attach_alerts(&self, alerts: Arc<dyn Alerts>) {
        let _ = self.alerts.set(alerts);
    }

    /// Give the drivers the session picks to put back ([`PermissionPicks`]).
    /// Called once, when the application state is assembled; a second call is
    /// ignored.
    pub fn attach_picks(&self, picks: Arc<dyn PermissionPicks>) {
        let _ = self.picks.set(picks);
    }

    /// Resolve the effective permission mode for a message about to start a
    /// turn on, or steer into, a live resident process.
    ///
    /// - [`LivePermissionPolicy::Ignore`] always keeps live.
    /// - Explicit message permission always wins; missing stored pick keeps live.
    /// - [`LivePermissionPolicy::TightenDangerous`] adopts a stored safe mode
    ///   only when the live mode is dangerous or unknown.
    /// - [`LivePermissionPolicy::ApplyNonWidening`] adopts any stored pick
    ///   except dangerous over a non-dangerous (safe or unknown) live mode.
    pub fn live_permission(
        &self,
        source: Source,
        id: &str,
        explicit: Option<&str>,
        live_mode: Option<&str>,
        policy: LivePermissionPolicy,
    ) -> LivePermission {
        if policy == LivePermissionPolicy::Ignore {
            return LivePermission::KeepLive;
        }
        if let Some(explicit) = explicit.map(str::trim).filter(|mode| !mode.is_empty()) {
            return LivePermission::Explicit(explicit.to_owned());
        }
        let Some(stored) = self
            .picks
            .get()
            .and_then(|picks| picks.stored_permission(source, id))
            .map(|mode| mode.trim().to_owned())
            .filter(|mode| !mode.is_empty())
        else {
            return LivePermission::KeepLive;
        };
        let stored_dangerous = crate::models::is_dangerous_permission(&stored);
        let live_dangerous = live_mode.is_some_and(crate::models::is_dangerous_permission);
        match policy {
            LivePermissionPolicy::Ignore => LivePermission::KeepLive,
            LivePermissionPolicy::TightenDangerous if !stored_dangerous && (live_mode.is_none() || live_dangerous) => {
                LivePermission::Stored(stored)
            }
            LivePermissionPolicy::ApplyNonWidening if !stored_dangerous || live_dangerous => LivePermission::Stored(stored),
            _ => LivePermission::KeepLive,
        }
    }

    /// Clear a stale stored permission pick, log a warning, and record a notice.
    pub fn clear_stale_live_permission(&self, source: Source, id: &str, provider: &str, picked: &str) {
        if let Some(picks) = self.picks.get() {
            picks.clear_stale_picks(source, id, &StalePicks { permission: Some(picked.to_owned()), ..Default::default() });
        }
        let label = self.redact(picked);
        tracing::warn!(?source, session = %id, permission = %label, provider, "skipping stale stored permission");
        self.record_notice(source, id, format!("Skipped saved permission mode \"{label}\" because {provider} no longer offers it."));
    }

    /// Handle a stored permission pick that `provider` no longer offers on a
    /// live session: refuse (keeping the stored pick so later messages are also
    /// refused, and recording a deduplicated notice cleared once a supported
    /// mode is picked) when `live_mode` is dangerous; otherwise clear it and
    /// proceed.
    pub fn reject_or_clear_stale_live_permission(
        &self,
        source: Source,
        id: &str,
        provider: &str,
        picked: &str,
        live_mode: Option<&str>,
    ) -> Result<(), String> {
        if let Some(running) = live_mode.filter(|mode| crate::models::is_dangerous_permission(mode)) {
            let label = self.redact(picked);
            tracing::warn!(?source, session = %id, permission = %label, running, provider, "refusing turn for stale stored permission on dangerous live process");
            self.record_notice(
                source,
                id,
                format!(
                    "Skipped saved permission mode \"{label}\" because {provider} no longer offers it. A message without its own mode was refused because the session was in dangerous mode \"{running}\" at the time; pick a supported mode."
                ),
            );
            let reason = format!(
                "{provider} is still in dangerous permission mode \"{running}\" and no longer offers saved mode \"{label}\"; pick a supported mode before sending again"
            );
            return Err(reason);
        }
        self.clear_stale_live_permission(source, id, provider, picked);
        Ok(())
    }

    /// Give [`RunHost::redact`] an additional exact-value secret source
    /// ([`ExtraSecrets`]). Called once when the drive is assembled; a second
    /// call is ignored.
    pub fn attach_extra_secrets(&self, source: Arc<dyn ExtraSecrets>) {
        let _ = self.extra_secrets.set(source);
    }

    /// Shared semaphore capping simultaneous graceful idle retirements across
    /// all providers (L12).
    pub fn retire_semaphore(&self) -> &Arc<tokio::sync::Semaphore> {
        &self.retire_semaphore
    }

    /// The spawn gate of the provider registry over this host, while it lasts:
    /// for a driver that starts its session's process again by itself.
    pub fn spawn_gate(&self) -> Option<Arc<gate::SpawnGate>> {
        self.gate.lock().expect("held gate").upgrade()
    }

    /// Tell the session's feed and the session list that it changed in a way
    /// no file shows: its account binding and its rotation record, today.
    pub fn announce(&self, source: Source, id: &str) {
        let Some(listeners) = self.listeners.get() else { return };
        listeners.feeds.poke(&self.key_of(source, id));
        listeners.refresh.request_refresh(Some((&source, id)));
    }

    /// Ask the session list, and nothing else, to look again.
    ///
    /// The other narrow half of [`RunHost::announce`], for a change
    /// the session's own view must hear about in a particular order: a resident
    /// that took a steered message off its queue on the transcript's word pokes
    /// the feed only once that feed has shown the transcript — see
    /// `claude_code::resident::Driver::on_absorb` — while the list, which shows no
    /// transcript, can be told straight away.
    pub fn refresh_list(&self) {
        let Some(listeners) = self.listeners.get() else { return };
        listeners.refresh.request_refresh(None);
    }

    /// Push one session's state to whoever is watching it, and nothing else.
    ///
    /// The narrow half of [`RunHost::announce`], for a change only
    /// the session's own view shows — a message's receipt — and that the list
    /// has no column for.
    pub fn poke_feed(&self, source: Source, id: &str) {
        let Some(listeners) = self.listeners.get() else { return };
        listeners.feeds.poke(&self.key_of(source, id));
    }

    /// The idempotency claims and receipts of messages a client named.
    pub fn receipts(&self) -> &Arc<receipts::Receipts> {
        &self.receipts
    }

    /// Pending accepted messages for non-shim providers.
    pub fn pending(&self) -> &pending::PendingMessages {
        &self.pending
    }

    /// The questions claude stopped to ask, and what became of them.
    pub fn questions(&self) -> &Arc<questions::Questions> {
        &self.questions
    }

    /// The tool permission prompts agents asked, and what became of them.
    pub fn permissions(&self) -> &Arc<permissions::Permissions> {
        &self.permissions
    }

    /// A driver's word on what became of the message travelling as `qid`.
    ///
    /// Cheap for a message nobody named — the update finds no row — and a
    /// poke of the session's feed for one somebody did, so the receipt reaches
    /// the page without waiting for the next poll.
    pub fn note_receipt(&self, source: Source, session: &str, qid: &str, status: droppen_sessions::delivery::ReceiptStatus) {
        self.record_receipt(source, session, qid, status, status != droppen_sessions::delivery::ReceiptStatus::Queued);
    }

    /// Record an unsettled non-shim message for crash recovery (idempotent per
    /// `qid`), stripping any cross-session envelope, redacting secrets over the
    /// full body before clipping, and collapsing whitespace.
    pub fn note_waiting(&self, source: Source, session: &str, qid: &str, text: &str) {
        let preview = pending::build_preview(self, text);
        self.pending.record(qid, source, session, preview);
    }

    /// Mark `qid` as sent; drop its pending row only when `told` is `true`
    /// (the user message was written to the transcript), keeping it for
    /// startup recovery otherwise.
    pub fn note_sent(&self, source: Source, session: &str, qid: &str, told: bool) {
        self.record_receipt(source, session, qid, droppen_sessions::delivery::ReceiptStatus::Sent, told);
    }

    /// Mark `qid` as failed; drop its pending row only when `told` is `true`
    /// (written to the transcript or withdrawn), keeping it for recovery otherwise.
    pub fn note_failed(&self, source: Source, session: &str, qid: &str, told: bool) {
        self.record_receipt(source, session, qid, droppen_sessions::delivery::ReceiptStatus::Failed, told);
    }

    fn record_receipt(&self, source: Source, session: &str, qid: &str, status: droppen_sessions::delivery::ReceiptStatus, clear_pending: bool) {
        let changed = self.receipts.mark(qid, status, session, receipts::now_ms());
        if clear_pending {
            self.pending.remove(qid);
        }
        if changed {
            self.poke_feed(source, session);
        }
    }

    /// The key one session's run, resident or feed entry is filed under here.
    ///
    /// [`SessionRef::scoped_key`], so the server is part of it. Every map it
    /// keys is in this process' memory and dies with it — nothing durable and
    /// nothing on the wire is spelled this way, which is exactly what makes the
    /// prefix free.
    pub fn key_of(&self, source: Source, id: &str) -> String {
        SessionRef::new(self.server.clone(), source, id).scoped_key()
    }

    /// Put `run` in the runs map as session `id`'s of `source`, in place of
    /// any run there.
    pub fn publish_run(&self, source: Source, id: &str, run: Arc<RunEntry>) {
        self.runs.lock().expect("injections poisoned").insert(self.key_of(source, id), run);
    }

    /// Take session `id`'s run of `source` out of the runs map, if there is one.
    pub fn withdraw_run(&self, source: Source, id: &str) {
        self.runs.lock().expect("injections poisoned").remove(&self.key_of(source, id));
    }

    /// Session `id`'s run of `source`, if the runs map has one and it is
    /// still running: its state read under the map's lock.
    pub fn running_run(&self, source: Source, id: &str) -> Option<Arc<RunEntry>> {
        let runs = self.runs.lock().expect("injections poisoned");
        runs.get(&self.key_of(source, id))
            .filter(|run| run.state.lock().expect("run state poisoned").state == InjectionRunState::Running)
            .cloned()
    }

    /// Move session `from`'s run of `source` to session `to`, which it watches
    /// from now on, under one hold of the map's lock; nothing when `from` has
    /// no run.
    pub fn rename_run(&self, source: Source, from: &str, to: &str) {
        let mut runs = self.runs.lock().expect("injections poisoned");
        if let Some(run) = runs.remove(&self.key_of(source, from)) {
            run.state.lock().expect("run state poisoned").current_id = to.to_string();
            runs.insert(self.key_of(source, to), run);
        }
    }

    /// The state of this session's run in the runs map: a turn a resident
    /// published there, or a run adopted from the previous server.
    pub fn run_injection(&self, source: Source, id: &str) -> Option<Injection> {
        self.runs
            .lock()
            .expect("injections poisoned")
            .get(&self.key_of(source, id))
            .map(|run| run.injection())
    }

    /// What `parts`' processes and the runs map say of their sessions, in one
    /// pass: the session list's snapshot when `parts` are every provider's
    /// runs ([`ProviderRegistry::driver_states`]).
    ///
    /// Taken once per listing rather than asked per row: a list of two hundred
    /// sessions would otherwise take the residents lock and the runs lock four
    /// hundred times, against a registry every send and every driver contends
    /// on. Both registries are bounded by sessions this server process has
    /// driven, rather than by transcript or list rows, so the snapshot is cheap
    /// to make and cheap to carry.
    pub(crate) fn snapshot<'a>(&self, parts: impl IntoIterator<Item = &'a dyn ProviderRuns>) -> droppen_sessions::DriverStates {
        let mut states = DriverStatesBuilder::default();
        for runs in parts {
            runs.add_to(&mut states);
        }
        // Last, so that where a run here and a CLI's own handle share a key,
        // the run's finishing time is the one the list shows.
        for (key, run) in self.runs.lock().expect("injections poisoned").iter() {
            states.run(key.clone(), run.injection());
        }
        droppen_sessions::DriverStates::new(self.server.clone(), states.residents, states.running, states.finished)
    }

    /// The snapshot a driver of `runs` hands the alert for one of their
    /// sessions' turns ([`Alerts::turn`]): `runs`' own processes and the runs
    /// map, which is all the alert reads of that session. Taken synchronously
    /// by the driver, as the alert asks.
    pub fn driver_states_of(&self, runs: &dyn ProviderRuns) -> droppen_sessions::DriverStates {
        self.snapshot([runs])
    }

    /// Lend the spawn gate of the provider registry over this host: one at a
    /// time, as two registries would each run a part of one source's
    /// sessions. A second, while the first's gate lasts, is refused.
    ///
    /// The refusal follows the registry's lifetime, which is its gate's, not
    /// its runs': a registry dropped while a driver still holds its runs lets
    /// a new one in. Nothing in production drops one: the entry builds one and
    /// keeps it for the life of the server.
    pub(crate) fn hold_gate(&self, gate: &Arc<gate::SpawnGate>) {
        let mut held = self.gate.lock().expect("held gate");
        if held.strong_count() > 0 {
            drop(held);
            panic!("a provider registry is over this host already: one per host");
        }
        *held = Arc::downgrade(gate);
    }
}

/// A provider's runs, kept by the provider rather than here: what the session
/// list shows of them ([`ProviderRegistry::driver_states`]), and what becomes
/// of a run of its CLI that the previous server left behind
/// ([`InjectionRegistry::adopt_all`]).
///
/// The record each method is handed is one of this provider's own CLI: adoption
/// hands each run to the provider of the source it names.
pub trait ProviderRuns: Send + Sync {
    /// The source whose sessions they run.
    fn source(&self) -> Source;

    /// The host they run on.
    fn host(&self) -> &Arc<RunHost>;

    /// Add its sessions' processes and the state of their runs to `states`.
    fn add_to(&self, states: &mut DriverStatesBuilder);

    /// Its CLI, as an ended run's error names it.
    fn cli_name(&self) -> &'static str;

    /// Whether the provider can read its part of `record`. A run it cannot is
    /// one this version cannot read, and is not adopted. Defaults to `false`
    /// for providers that do not journal restart-adoptable runs.
    fn readable(&self, _record: &runs::RunRecord) -> bool {
        false
    }

    /// Whether `record` holds state of the provider's own that outlives its
    /// process: such a run is re-attached to through its shim while it lives,
    /// and handed back ([`ProviderRuns::dead`]) rather than buried once it has
    /// gone.
    fn holds_state(&self, _record: &runs::RunRecord) -> bool {
        false
    }

    /// Take back a run whose process is gone and that holds state of the
    /// provider's own ([`ProviderRuns::holds_state`]).
    fn dead(&self, _record: runs::RunRecord) {}

    /// Drive again the process `record` names, whose shim answered: `link` is
    /// its stdio, and `lease` its session's claim. Providers without a shim
    /// drop the unexpected record with a warning.
    fn attach(self: Arc<Self>, record: runs::RunRecord, _sidecars: shim::Sidecars, _link: shim::Link, _lease: gate::SessionLease) {
        tracing::warn!(source = ?self.source(), session = %record.session_id, "unexpected shim run for non-shim provider; ignoring");
    }

    /// Whether the session's transcript ends mid-turn, for a run whose process
    /// went with the last server. Defaults to `false` for providers that do not
    /// adopt orphaned runs.
    fn was_cut_short<'a>(&'a self, _record: &'a runs::RunRecord) -> BoxFuture<'a, bool> {
        Box::pin(std::future::ready(false))
    }

    /// When session `id`'s transcript was last written, on the clock an
    /// adopted run's watchdog counts progress by. Defaults to `None`.
    fn last_write<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Option<Instant>> {
        Box::pin(std::future::ready(None))
    }

    /// The sessions whose questions can still be answered in the turn that
    /// asked them: those whose process came back with them.
    fn question_holders(&self) -> Vec<String> {
        Vec::new()
    }

    /// The sessions whose tool permission prompts can still be answered in the
    /// turn that asked them. Defaults to [`Self::question_holders`]; providers
    /// that support permissions without questions override this.
    fn permission_holders(&self) -> Vec<String> {
        self.question_holders()
    }

    /// Filenames inside `<instance>/mcp-configs/` that `record` may legitimately
    /// reference while its CLI process is alive, so startup orphan cleanup does
    /// not remove them.
    fn mcp_config_names(&self, _record: &runs::RunRecord) -> Vec<String> {
        Vec::new()
    }

    /// Append an offline restart-recovery error to an active transcript without
    /// creating missing or editing archived files. Returns `false` on I/O failure.
    fn record_lost_messages<'a>(&'a self, _session_id: &'a str, _message: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(std::future::ready(true))
    }
}

/// The session list's view of the runs, gathered a CLI at a time; see
/// [`ProviderRuns::add_to`].
#[derive(Default)]
pub struct DriverStatesBuilder {
    residents: HashMap<String, droppen_sessions::ResidentInfo>,
    running: std::collections::HashSet<String>,
    finished: HashMap<String, String>,
}

impl DriverStatesBuilder {
    /// A resident the list is to show, under its [`RunHost::key_of`]
    /// key: every CLI files its sessions under that one key, so
    /// [`droppen_sessions::DriverStates::resident`] finds any of them with it.
    pub fn resident(&mut self, key: String, info: droppen_sessions::ResidentInfo) {
        self.residents.insert(key, info);
    }

    /// A run's state under its key: running, or finished at a time. A later
    /// finish under the same key replaces an earlier one's time.
    pub fn run(&mut self, key: String, injection: Injection) {
        if injection.state == InjectionRunState::Running {
            self.running.insert(key);
        } else if let Some(at) = injection.finished_at.0 {
            self.finished.insert(key, at);
        }
    }
}
