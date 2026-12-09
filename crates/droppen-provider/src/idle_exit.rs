//! Shared post-turn idle-exit policy across Claude Code, Codex, and ACP.
//!
//! Caches the user's machine-wide preferences (`scope::PREFS`) and instance
//! pins (`scope::SESSION_PINS`) in process memory and invalidates immediately
//! via a `tokio::sync::watch` channel whenever Settings or pins change. Idle
//! drivers subscribe to [`subscribe`] rather than polling SQLite, eliminating
//! per-driver database traffic when idle exit is disabled, pinned-exempt, or
//! waiting on a long grace period.
//!
//! Because preferences live in SQLite rather than process environment
//! variables, changes made in Settings take effect immediately on both server
//! and Desktop (Tauri sidecar) without restarting, while
//! `DROPPEN_RESIDENT_IDLE_MS` remains supported as an explicit process-level
//! override.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use droppen_instance::db::scope;
use droppen_instance::paths::Paths;
use droppen_sessions::reference::local_key;
use droppen_sessions::Source;

/// Environment variable overriding the post-turn idle grace period in
/// milliseconds (`0` disables automatic idle exit).
pub const ENV_VAR: &str = "DROPPEN_RESIDENT_IDLE_MS";

/// Environment variable overriding the maximum duration an otherwise-idle
/// resident may be held open solely by heuristic non-MCP child-process matches
/// (`0` disables the ceiling; default [`DEFAULT_CHILD_BLOCK_MAX`] = 30 min).
pub const CHILD_BLOCK_MAX_ENV: &str = "DROPPEN_IDLE_CHILD_BLOCK_MAX_MS";

/// Default post-turn idle grace period (60 seconds).
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(60);

/// Minimum non-zero configurable idle grace period in seconds.
pub const MIN_IDLE_EXIT_SECONDS: u32 = 10;

/// Maximum configurable idle grace period in seconds (24 hours).
pub const MAX_IDLE_EXIT_SECONDS: u32 = 86_400;

/// Default ceiling for holding an otherwise-idle resident alive solely because
/// of unrecognized non-MCP child processes (30 minutes, matching ACP's
/// historical idle ceiling so unrecognized MCP servers cannot leak RAM
/// indefinitely). Never overrides active turns, scheduled tasks, active Codex
/// subagent threads, running ACP terminals, or `ps` failures.
pub const DEFAULT_CHILD_BLOCK_MAX: Duration = Duration::from_secs(30 * 60);

/// Maximum simultaneous graceful idle retirements across all providers (L12).
pub const IDLE_RETIRE_CONCURRENCY: usize = 8;

/// Jittered backoff (1–2 s) when all [`IDLE_RETIRE_CONCURRENCY`] permits are
/// busy so large idle batches stagger cleanly without hammering SQLite or `ps`
/// (R3-D).
pub fn retire_backoff(session_id: &str) -> Duration {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in session_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Duration::from_millis(1_000 + (hash % 1_000))
}

/// Fallback TTL for the shared in-process policy cache (and low-frequency
/// wakeup interval for idle drivers without an env override, N5 + R3-E) so
/// edits from a sibling process sharing `config_db` take effect in ~30–60 s
/// with at most one shared SQLite read per 30 s across the whole process.
pub const CROSS_PROCESS_CACHE_TTL: Duration = Duration::from_secs(30);

/// Subscribe to idle-exit policy changes (`scope::PREFS` and `scope::SESSION_PINS`).
pub fn subscribe() -> tokio::sync::watch::Receiver<u64> {
    droppen_sessions::pins::subscribe_idle_policy()
}

/// Notify subscribers and invalidate the shared in-process policy cache.
///
/// Called automatically by `PrefsStore::write` and `droppen_sessions::pins::set`;
/// tests that mutate SQLite directly should call this helper after writing.
pub fn notify_changed() {
    droppen_sessions::pins::notify_idle_policy_changed();
}

#[derive(Debug, Clone)]
struct CachedPolicy {
    generation: u64,
    loaded_at: Instant,
    grace: Option<Duration>,
    keep_pinned_alive: bool,
    pinned_keys: HashSet<String>,
}

static POLICY_CACHE: LazyLock<Mutex<HashMap<(PathBuf, PathBuf), CachedPolicy>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn load_policy(paths: &Paths, generation: u64) -> CachedPolicy {
    let prefs = droppen_instance::db::at(paths.config_db()).kv_scope(scope::PREFS);
    let grace = match prefs
        .get("idleExitSeconds")
        .and_then(|s| s.trim().parse::<u32>().ok())
    {
        Some(0) => None,
        Some(secs) if (MIN_IDLE_EXIT_SECONDS..=MAX_IDLE_EXIT_SECONDS).contains(&secs) => {
            Some(Duration::from_secs(u64::from(secs)))
        }
        _ => Some(DEFAULT_IDLE_EXIT),
    };
    let keep_pinned_alive = prefs.get("keepPinnedAlive").map(String::as_str) == Some("on");
    let pinned_keys = if keep_pinned_alive {
        droppen_instance::db::at(paths.instance_db())
            .kv_scope(scope::SESSION_PINS)
            .into_keys()
            .collect()
    } else {
        HashSet::new()
    };
    CachedPolicy {
        generation,
        loaded_at: Instant::now(),
        grace,
        keep_pinned_alive,
        pinned_keys,
    }
}

fn cached_policy(paths: &Paths) -> CachedPolicy {
    let generation = *subscribe().borrow();
    let key = (paths.config_db(), paths.instance_db());
    {
        let cache = POLICY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.get(&key) {
            if entry.generation == generation && entry.loaded_at.elapsed() < CROSS_PROCESS_CACHE_TTL {
                return entry.clone();
            }
        }
    }
    let fresh = load_policy(paths, generation);
    let mut cache = POLICY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 64 {
        cache.clear();
    }
    cache.insert(key, fresh.clone());
    fresh
}

/// Parse `DROPPEN_RESIDENT_IDLE_MS` into an explicit override:
/// - `None`: env var unset or invalid (fall back to stored preferences).
/// - `Some(None)`: `"0"` explicitly disables automatic idle exit.
/// - `Some(Some(d))`: positive millisecond override.
pub fn parse_env_idle_ms(raw: Option<&str>) -> Option<Option<Duration>> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let ms = trimmed.parse::<u64>().ok()?;
    if ms == 0 {
        Some(None)
    } else {
        Some(Some(Duration::from_millis(ms)))
    }
}

/// Read the `DROPPEN_RESIDENT_IDLE_MS` environment override, if set.
pub fn env_override() -> Option<Option<Duration>> {
    parse_env_idle_ms(std::env::var(ENV_VAR).ok().as_deref())
}

/// Read the ceiling on holding an idle resident solely for unrecognized
/// non-MCP child processes (`DROPPEN_IDLE_CHILD_BLOCK_MAX_MS`, default 30 min;
/// `"0"` disables the ceiling).
pub fn child_block_max_hold() -> Option<Duration> {
    match parse_env_idle_ms(std::env::var(CHILD_BLOCK_MAX_ENV).ok().as_deref()) {
        Some(explicit) => explicit,
        None => Some(DEFAULT_CHILD_BLOCK_MAX),
    }
}

/// Read the configured post-turn idle grace from the shared policy cache.
///
/// Missing or invalid rows fall back to [`DEFAULT_IDLE_EXIT`] (60 s); `"0"`
/// returns `None` (automatic idle exit disabled).
pub fn configured_grace(paths: &Paths) -> Option<Duration> {
    cached_policy(paths).grace
}

/// Whether the user enabled the optional pinned-session exemption
/// (`keepPinnedAlive == "on"` in `scope::PREFS`).
pub fn keep_pinned_alive(paths: &Paths) -> bool {
    cached_policy(paths).keep_pinned_alive
}

/// Shared process-level post-turn idle-grace override (`DROPPEN_RESIDENT_IDLE_MS`)
/// with a test-only setter that notifies subscribers on change.
#[derive(Debug)]
pub struct IdlePolicyOverride(Mutex<Option<Option<Duration>>>);

impl IdlePolicyOverride {
    /// Initialize from `DROPPEN_RESIDENT_IDLE_MS` in the current process environment.
    pub fn from_env() -> Self {
        Self(Mutex::new(parse_env_idle_ms(droppen_base::env::var(ENV_VAR).as_deref())))
    }

    /// Current explicit override (`None` = use live `scope::PREFS`).
    pub fn get(&self) -> Option<Option<Duration>> {
        *self.0.lock().expect("idle_exit_override poisoned")
    }

    /// Replace the override and notify idle-exit subscribers.
    pub fn set(&self, value: Option<Option<Duration>>) {
        *self.0.lock().expect("idle_exit_override poisoned") = value;
        notify_changed();
    }

    /// Effective post-turn idle grace for `(source, id)` under `paths`.
    pub fn effective_grace(&self, paths: &Paths, source: Source, id: &str) -> Option<Duration> {
        effective_grace(paths, self.get(), source, id)
    }
}

/// Effective post-turn idle grace for session `(source, id)` right now.
///
/// Precedence:
/// 1. `env_override` (`Some(None)` disables; `Some(Some(d))` sets base grace).
/// 2. Stored `idleExitSeconds` in `scope::PREFS` (`0` disables; default 60 s).
/// 3. If `keepPinnedAlive == "on"` and the session is pinned on this instance,
///    returns `None` (exempt from automatic idle exit).
pub fn effective_grace(
    paths: &Paths,
    env_override: Option<Option<Duration>>,
    source: Source,
    id: &str,
) -> Option<Duration> {
    let policy = cached_policy(paths);
    let base = match env_override {
        Some(explicit) => explicit,
        None => policy.grace,
    };
    let grace = base?;
    if policy.keep_pinned_alive && policy.pinned_keys.contains(&local_key(source, id)) {
        return None;
    }
    Some(grace)
}

/// Shared idle-retirement child-guard state machine across Claude Code, Codex,
/// ACP, and Antigravity drivers.
///
/// Tracks the asynchronous guard re-arm flag, deduplicated child-block logging,
/// pre-first-turn startup child capture (`N3`), child-block ceiling tracking,
/// and shared retirement semaphore jitter backoff (`L12` + `R3-D`).
#[derive(Debug, Default)]
pub struct IdleChildGuard {
    was_blocked_by_async_guard: bool,
    last_child_block_pids: Option<Vec<u32>>,
    child_block_since: Option<Instant>,
    startup_children: Option<crate::children::StartupChildren>,
    startup_children_captured: bool,
    idle_retire_backoff: Option<tokio::time::Instant>,
}

/// Decision returned by [`IdleChildGuard::evaluate_children`].
#[derive(Debug)]
pub enum ChildGuardOutcome {
    /// No non-MCP children remain and no async guard just cleared: caller may
    /// proceed to graceful retirement.
    Clear,
    /// An async guard cleared between the last probe and now: caller should
    /// reset `idle_since = Instant::now()` and wait one full grace period.
    ResetGrace,
    /// Live non-MCP children (or a process-table read failure) block
    /// retirement: caller should reset `idle_since = Instant::now()` and keep
    /// the resident alive. `newly_logged_summary` is `Some` only when this
    /// exact PID set has not been logged yet.
    Blocked {
        /// Human-readable summary of blocking children when newly observed.
        newly_logged_summary: Option<String>,
    },
    /// Pre-first-turn startup children hit `max_hold`: caller should log,
    /// surface `notice`, and proceed with retirement.
    CeilingReached {
        /// Configured ceiling duration.
        cap: Duration,
        /// How long the idle resident was held by startup children.
        blocked_for: Duration,
        /// Human-readable summary of the startup children.
        summary: String,
        /// User-facing notice formatted by [`crate::children::format_child_ceiling_notice`].
        notice: String,
    },
}

impl IdleChildGuard {
    /// Create a guard for a freshly spawned (`adopted = false`) or adopted
    /// (`adopted = true`) resident process. Adopted residents bypass startup
    /// child capture because pre-first-turn state is unknown.
    pub fn new(adopted: bool) -> Self {
        Self {
            startup_children_captured: adopted,
            ..Self::default()
        }
    }

    /// Reset startup-child capture state when respawning a fresh child process.
    pub fn reset_for_respawn(&mut self) {
        self.startup_children = None;
        self.startup_children_captured = false;
    }

    /// Clear any pending retirement semaphore retry deadline at the start of
    /// an idle check.
    pub fn clear_backoff(&mut self) {
        self.idle_retire_backoff = None;
    }

    /// Clear transient child-block and backoff state when the driver becomes
    /// busy again.
    pub fn on_busy(&mut self) {
        self.child_block_since = None;
        self.idle_retire_backoff = None;
    }

    /// Clear the startup child-block start timestamp (e.g. when entering a
    /// busy state without touching backoff).
    pub fn clear_child_block(&mut self) {
        self.child_block_since = None;
    }

    /// Clear the async-guard re-arm flag (e.g. after a turn ends cleanly).
    pub fn clear_async_guard(&mut self) {
        self.was_blocked_by_async_guard = false;
    }

    /// Record that a provider-specific async guard (running terminal, active
    /// background task, or active Codex subagent thread) blocked retirement.
    pub fn note_async_guard_blocked(&mut self) {
        self.child_block_since = None;
        self.was_blocked_by_async_guard = true;
    }

    /// Whether pre-first-turn startup children still need to be captured for
    /// the current child process.
    pub fn needs_startup_capture(&self) -> bool {
        !self.startup_children_captured
    }

    /// Store the captured pre-first-turn startup children for the current
    /// child process.
    pub fn record_startup_children(&mut self, children: Option<crate::children::StartupChildren>) {
        self.startup_children_captured = true;
        self.startup_children = children;
    }

    /// Compute the next wakeup deadline for an idle driver's `tokio::select!`.
    ///
    /// Caps idle sleeps at [`CROSS_PROCESS_CACHE_TTL`] when no `env_override`
    /// is active so cross-process `config.db` edits take effect within ~30–60 s
    /// without per-session SQLite polling (`N5` + `R3-E`).
    pub fn next_deadline(
        &self,
        idle_since: Instant,
        effective_grace: Option<Duration>,
        env_override: Option<Option<Duration>>,
    ) -> Option<tokio::time::Instant> {
        if let Some(backoff) = self.idle_retire_backoff {
            return Some(backoff);
        }
        match effective_grace {
            Some(after) => {
                let target = tokio::time::Instant::from_std(idle_since + after);
                let capped = if env_override.is_none() {
                    target.min(tokio::time::Instant::now() + CROSS_PROCESS_CACHE_TTL)
                } else {
                    target
                };
                Some(capped)
            }
            None if env_override != Some(None) => Some(tokio::time::Instant::now() + CROSS_PROCESS_CACHE_TTL),
            None => None,
        }
    }

    /// Try to acquire a shared idle-retirement permit (`L12` + `R3-D`). On
    /// contention, schedules a jittered retry backoff and returns `None`.
    pub fn try_acquire_retire_permit(
        &mut self,
        host: &crate::RunHost,
        session_id: &str,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        match host.retire_semaphore().clone().try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(_) => {
                self.idle_retire_backoff = Some(tokio::time::Instant::now() + retire_backoff(session_id));
                None
            }
        }
    }

    /// Evaluate `descendants` and handle logging/ceiling notices uniformly.
    ///
    /// Returns `true` when the driver may proceed with graceful retirement
    /// (`Clear` or `CeilingReached`), or `false` when it should keep running
    /// and reset its idle timer (`ResetGrace` or `Blocked`).
    pub fn check_children(
        &mut self,
        descendants: Result<Vec<crate::children::ChildProcess>, ()>,
        max_hold: Option<Duration>,
        kind: &str,
        session_id: &str,
        on_ceiling: impl FnOnce(String),
    ) -> bool {
        match self.evaluate_children(descendants, max_hold) {
            ChildGuardOutcome::Clear => true,
            ChildGuardOutcome::ResetGrace => false,
            ChildGuardOutcome::Blocked { newly_logged_summary } => {
                if let Some(summary) = newly_logged_summary {
                    tracing::info!(
                        session = %session_id,
                        children = %summary,
                        "keeping idle {kind} alive because non-MCP child processes are running"
                    );
                }
                false
            }
            ChildGuardOutcome::CeilingReached {
                blocked_for,
                summary,
                notice,
                ..
            } => {
                tracing::warn!(
                    session = %session_id,
                    ?blocked_for,
                    children = %summary,
                    "idle startup child-block ceiling reached; retiring idle {kind}"
                );
                on_ceiling(notice);
                true
            }
        }
    }

    /// Evaluate the result of listing live non-MCP descendant processes and
    /// advance the guard state machine.
    pub fn evaluate_children(
        &mut self,
        result: Result<Vec<crate::children::ChildProcess>, ()>,
        max_hold: Option<Duration>,
    ) -> ChildGuardOutcome {
        match result {
            Ok(list) if list.is_empty() => {
                self.last_child_block_pids = None;
                self.child_block_since = None;
                if self.was_blocked_by_async_guard {
                    self.was_blocked_by_async_guard = false;
                    ChildGuardOutcome::ResetGrace
                } else {
                    ChildGuardOutcome::Clear
                }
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
                    max_hold.and_then(|cap| (blocked_since.elapsed() >= cap).then_some((cap, blocked_since.elapsed())))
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
                    let notice = crate::children::format_child_ceiling_notice(cap, &summary);
                    self.was_blocked_by_async_guard = false;
                    self.last_child_block_pids = None;
                    self.child_block_since = None;
                    ChildGuardOutcome::CeilingReached {
                        cap,
                        blocked_for,
                        summary,
                        notice,
                    }
                } else {
                    let pids: Vec<u32> = list.iter().map(|c| c.pid).collect();
                    let newly_logged_summary = if self.last_child_block_pids.as_deref() != Some(pids.as_slice()) {
                        self.last_child_block_pids = Some(pids);
                        Some(summary)
                    } else {
                        None
                    };
                    self.was_blocked_by_async_guard = true;
                    ChildGuardOutcome::Blocked { newly_logged_summary }
                }
            }
            Err(()) => {
                // Fail closed when the process table cannot be read (never overridden by ceiling).
                self.child_block_since = None;
                self.was_blocked_by_async_guard = true;
                ChildGuardOutcome::Blocked {
                    newly_logged_summary: None,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_pref(paths: &Paths, key: &str, value: &str) {
        droppen_instance::db::at(paths.config_db())
            .write(|tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO kv (scope, key, value) VALUES (?1, ?2, ?3)",
                    (scope::PREFS, key, value),
                )?;
                Ok(())
            })
            .expect("write pref");
        notify_changed();
    }

    #[test]
    fn parse_env_idle_ms_handles_absent_zero_positive_and_invalid() {
        assert_eq!(parse_env_idle_ms(None), None);
        assert_eq!(parse_env_idle_ms(Some("")), None);
        assert_eq!(parse_env_idle_ms(Some("bogus")), None);
        assert_eq!(parse_env_idle_ms(Some("-5")), None);
        assert_eq!(parse_env_idle_ms(Some("0")), Some(None));
        assert_eq!(parse_env_idle_ms(Some(" 0 ")), Some(None));
        assert_eq!(parse_env_idle_ms(Some("2500")), Some(Some(Duration::from_millis(2500))));
    }

    #[test]
    fn effective_grace_respects_defaults_prefs_env_and_pinned_exemption() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        // Default when unset is 60s.
        assert_eq!(
            effective_grace(&paths, None, Source::Claude, "s1"),
            Some(DEFAULT_IDLE_EXIT)
        );

        // Stored pref overrides default; 0 disables.
        set_pref(&paths, "idleExitSeconds", "120");
        assert_eq!(
            effective_grace(&paths, None, Source::Codex, "s1"),
            Some(Duration::from_secs(120))
        );
        set_pref(&paths, "idleExitSeconds", "0");
        assert_eq!(effective_grace(&paths, None, Source::Acp, "s1"), None);

        // Invalid or out-of-range stored values (too small 1..=9 or > 86400) fall back to 60s.
        set_pref(&paths, "idleExitSeconds", "5");
        assert_eq!(
            effective_grace(&paths, None, Source::Claude, "s1"),
            Some(DEFAULT_IDLE_EXIT)
        );
        set_pref(&paths, "idleExitSeconds", "999999");
        assert_eq!(
            effective_grace(&paths, None, Source::Claude, "s1"),
            Some(DEFAULT_IDLE_EXIT)
        );

        // Env override beats stored pref.
        set_pref(&paths, "idleExitSeconds", "300");
        assert_eq!(
            effective_grace(&paths, Some(Some(Duration::from_millis(500))), Source::Claude, "s1"),
            Some(Duration::from_millis(500))
        );
        assert_eq!(effective_grace(&paths, Some(None), Source::Claude, "s1"), None);

        // Pinned session is NOT exempt when keepPinnedAlive is off (default).
        droppen_sessions::pins::set(&paths, Source::Codex, "pinned-1", true).expect("pin");
        assert_eq!(
            effective_grace(&paths, None, Source::Codex, "pinned-1"),
            Some(Duration::from_secs(300))
        );

        // Turning keepPinnedAlive on exempts ONLY pinned sessions.
        set_pref(&paths, "keepPinnedAlive", "on");
        assert_eq!(effective_grace(&paths, None, Source::Codex, "pinned-1"), None);
        assert_eq!(
            effective_grace(&paths, Some(Some(Duration::from_millis(500))), Source::Codex, "pinned-1"),
            None
        );
        assert_eq!(
            effective_grace(&paths, None, Source::Codex, "unpinned-1"),
            Some(Duration::from_secs(300))
        );

        // Unpinning immediately restores automatic idle exit via watch notification.
        droppen_sessions::pins::set(&paths, Source::Codex, "pinned-1", false).expect("unpin");
        assert_eq!(
            effective_grace(&paths, None, Source::Codex, "pinned-1"),
            Some(Duration::from_secs(300))
        );
    }

    #[tokio::test]
    async fn watch_notifies_subscribers_on_pref_and_pin_changes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let mut rx = subscribe();
        let before = *rx.borrow();
        droppen_sessions::pins::set(&paths, Source::Claude, "s1", true).expect("pin");
        rx.changed().await.expect("watch changed");
        assert_ne!(*rx.borrow(), before);
    }

    #[test]
    fn child_block_max_hold_defaults_to_30m_and_supports_zero_disable() {
        // Default constant matches ACP's historical 30-minute ceiling.
        assert_eq!(DEFAULT_CHILD_BLOCK_MAX, Duration::from_secs(30 * 60));
        // `child_block_max_hold` delegates to `parse_env_idle_ms`.
        assert_eq!(parse_env_idle_ms(None).unwrap_or(Some(DEFAULT_CHILD_BLOCK_MAX)), Some(Duration::from_secs(1800)));
        assert_eq!(parse_env_idle_ms(Some("0")).unwrap_or(Some(DEFAULT_CHILD_BLOCK_MAX)), None);
        assert_eq!(
            parse_env_idle_ms(Some("45000")).unwrap_or(Some(DEFAULT_CHILD_BLOCK_MAX)),
            Some(Duration::from_millis(45_000))
        );
    }
}
