//! A Claude login's quota reading: where it comes from, where it lives, and who
//! may write it.
//!
//! ## Two sources
//!
//! * **Sessions, first.** claude writes a `rate_limit_event` before nearly every
//!   turn, and every one of them — `allowed` as much as `rejected` — carries
//!   `rate_limit_info.unifiedWindows`: the utilization and reset instant of each
//!   window the login has. That is a reading, made by the very credential being
//!   billed, and it costs nothing. Claude's
//!   `droppen_provider_claude_code::quota::RateLimitWindows::windows_from_rate_limit_info` turns it
//!   into [`QuotaWindow`]s and a session's driver hands them to
//!   [`super::QuotaCache::ingest_session`].
//! * **The `/usage` probe, as a fallback.** Only when a login's newest window is
//!   older than the fallback threshold — nothing has run under it lately — and no
//!   probe of it has failed recently. See [`SharedReading::fallback`].
//!
//! ## Why the probe is rationed this hard
//!
//! An account's probe runs against its *usage login*, a real `claude auth login`
//! whose refresh token rotates: every refresh hands out a new one and retires the
//! old. Two instances on one machine share those directories, and if each probes
//! on its own schedule, both can refresh one expired access token with the same
//! refresh token. The second use reads as token reuse and the whole login is
//! revoked. So:
//!
//! * only one process machine-wide probes a given login at a time: a
//!   non-blocking `flock` on `<usage dir>/.rh-probe.lock` ([`ProbeLock`]). The
//!   loser does not wait and does not retry; the winner's result lands in the
//!   shared file;
//! * the reading lives in a file every instance reads ([`UsageLogin::reading_file`]),
//!   so the instance that did not probe sees the result too, and neither probes a
//!   login the other has just read.
//!
//! ## The shared file
//!
//! `<data>/accounts/<id>/usage.json` for an account, `<data>/local-usage.json`
//! for the user's own `~/.claude`. Every window carries the instant it was read
//! and where it came from; merging a new reading replaces the windows it names and
//! keeps the others with their own, older, instants. Every write is a
//! read-modify-write under a blocking `flock` on `<file>.lock` and lands by
//! rename, so a reader — which takes no lock — never sees half a file.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use super::{QuotaProbeError, QuotaWindow, UsageProbe, RATE_LIMIT_BACKOFF};
use crate::rest::iso_ms;
use crate::store::{account_dir_in, agy_home_dir_in, usage_config_dir_in, AccountKind, AccountProvider};
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_instance::paths::Paths;

/// How long after a transient probe failure (`probe_failed`) the fallback
/// leaves that login alone.
///
/// Half an hour matches [`RATE_LIMIT_BACKOFF`], so every transient failure
/// costs at most two probes an hour.
pub const PROBE_FAILURE_BACKOFF: Duration = Duration::from_secs(30 * 60);
/// How long after a `not_logged_in` verdict the fallback leaves that login
/// alone before trying once more.
///
/// Twelve hours stops the 30-minute retry loop (at most two probes a day while
/// idle) without permanently bricking accounts across upgrades if a CLI
/// `/usage` output format change ever produces a false `not_logged_in`.
/// `claude auth status --json`, which decides it, only looks for a token: by
/// itself it cannot tell a revoked refresh token from a live one, and it can
/// right after `/usage`, which drops a token that was refused. Re-verifying the
/// login clears the error immediately, and a newer local session heals
/// [`UsageLogin::Local`] immediately.
pub const NOT_LOGGED_IN_BACKOFF: Duration = Duration::from_secs(12 * 60 * 60);
/// How old a login's newest window may get before the fallback probe runs, unless
/// `DROPPEN_USAGE_FALLBACK_MS` says otherwise.
pub const DEFAULT_FALLBACK_AFTER: Duration = Duration::from_secs(15 * 60);
/// How often one login's session readings may be written to its shared file.
///
/// claude sends a `rate_limit_event` per turn, per session; a few busy sessions on
/// one account would otherwise rewrite the file several times a second. The
/// newest reading is held in memory in between — [`super::QuotaCache::cached`]
/// shows it at once — and flushed by the next write or when the interval is up.
pub const SESSION_FLUSH_EVERY: Duration = Duration::from_secs(15);
/// The probe lock's file name inside an account's usage login.
pub const PROBE_LOCK_NAME: &str = ".rh-probe.lock";

/// Where an account's quota reading came from: the rate-limit events of a live session, or the `/usage` probe the server falls back to when no session has run for a while.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum QuotaReadingSource {
    /// A `rate_limit_event` a running session wrote.
    Session,
    /// The fallback `claude -p /usage` probe.
    Probe,
}

/// Which login a reading belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UsageLogin {
    /// The user's own `~/.claude`.
    Local,
    /// The user's own `~/.gemini` (Antigravity local login).
    AgyLocal,
    /// A stored account, by uuid.
    Account(String),
}

/// Everything a probe of one login needs to know about the disk.
#[derive(Debug, Clone)]
pub struct ProbeTarget {
    /// Which provider's [`crate::login::Login::probe`] runs against this target.
    pub provider: AccountProvider,
    /// Config/home directory for the probe; `None` for the user's own local login.
    pub config_dir: Option<PathBuf>,
    /// The machine-wide probe lock.
    pub lock: PathBuf,
    /// The shared reading file the result is merged into.
    pub reading_file: PathBuf,
}

impl UsageLogin {
    /// The shared reading file; `None` for an account id that is not a uuid,
    /// which can therefore never name a directory of its own.
    pub fn reading_file(&self, paths: &Paths) -> Option<PathBuf> {
        match self {
            UsageLogin::Local => Some(paths.data_dir().join("local-usage.json")),
            UsageLogin::AgyLocal => Some(paths.data_dir().join("local-agy-usage.json")),
            UsageLogin::Account(id) => account_dir_in(paths, id).ok().map(|dir| dir.join("usage.json")),
        }
    }

    /// Where a probe of this login runs and what it locks.
    pub fn probe_target(&self, paths: &Paths) -> Option<ProbeTarget> {
        self.probe_target_for(paths, AccountProvider::Claude)
    }

    /// Where a probe of this login runs and what it locks, for a specific
    /// [`AccountProvider`].
    pub fn probe_target_for(&self, paths: &Paths, provider: AccountProvider) -> Option<ProbeTarget> {
        let default_kind = match (self, provider) {
            (UsageLogin::Local | UsageLogin::AgyLocal, _) => AccountKind::Local,
            (UsageLogin::Account(_), AccountProvider::Agy) => AccountKind::NativeLogin,
            (UsageLogin::Account(_), AccountProvider::Claude) => AccountKind::OauthToken,
            (UsageLogin::Account(_), AccountProvider::Codex) => AccountKind::Env,
        };
        self.probe_target_for_kind(paths, provider, default_kind)
    }

    /// Where a probe of this login runs and what it locks, for a specific
    /// [`AccountProvider`] and [`AccountKind`].
    ///
    /// Codex never uses file-backed `accounts/<id>/usage.json` probes (its
    /// local quota lives solely in [`super::CodexQuotaCache`]). A
    /// [`AccountKind::Local`] account probes the machine's own home
    /// (`config_dir: None`) under the shared machine-wide local probe lock.
    pub fn probe_target_for_kind(&self, paths: &Paths, provider: AccountProvider, kind: AccountKind) -> Option<ProbeTarget> {
        if provider == AccountProvider::Codex {
            return None;
        }
        let reading_file = self.reading_file(paths)?;
        Some(match self {
            UsageLogin::Local => ProbeTarget {
                provider: AccountProvider::Claude,
                config_dir: None,
                lock: paths.data_dir().join("local-usage.probe.lock"),
                reading_file,
            },
            UsageLogin::AgyLocal => ProbeTarget {
                provider: AccountProvider::Agy,
                config_dir: None,
                lock: paths.data_dir().join("local-agy-usage.probe.lock"),
                reading_file,
            },
            UsageLogin::Account(id) => {
                if kind == AccountKind::Local {
                    let lock_name = match provider {
                        AccountProvider::Claude => "local-usage.probe.lock",
                        AccountProvider::Agy => "local-agy-usage.probe.lock",
                        AccountProvider::Codex => return None,
                    };
                    ProbeTarget {
                        provider,
                        config_dir: None,
                        lock: paths.data_dir().join(lock_name),
                        reading_file,
                    }
                } else {
                    let dir = match provider {
                        AccountProvider::Agy => agy_home_dir_in(paths, id).ok()?,
                        AccountProvider::Claude => usage_config_dir_in(paths, id).ok()?,
                        AccountProvider::Codex => return None,
                    };
                    ProbeTarget {
                        provider,
                        lock: probe_lock_path(&dir),
                        config_dir: Some(dir),
                        reading_file,
                    }
                }
            }
        })
    }
}

/// The probe lock of a usage login directory.
///
/// Public because the model-list probe spawns the same CLI against the same
/// login, and is exactly as able to refresh its token.
pub fn probe_lock_path(config_dir: &Path) -> PathBuf {
    config_dir.join(PROBE_LOCK_NAME)
}

// ---------------------------------------------------------- the shared file

/// One window as the shared file keeps it: the reading and when it was made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredWindow {
    /// See [`QuotaWindow::label`].
    pub label: String,
    /// See [`QuotaWindow::used_percent`].
    pub used_percent: f64,
    /// See [`QuotaWindow::remaining_percent`].
    pub remaining_percent: f64,
    /// See [`QuotaWindow::window_minutes`].
    pub window_minutes: i64,
    /// See [`QuotaWindow::resets_at`].
    #[serde(default)]
    pub resets_at: Option<String>,
    /// Epoch milliseconds of the reading this window came from.
    pub read_at_ms: i64,
    /// Where that reading came from.
    pub source: QuotaReadingSource,
}

impl StoredWindow {
    /// A window read at `at_ms` from `source`.
    pub fn new(window: QuotaWindow, at_ms: i64, source: QuotaReadingSource) -> Self {
        StoredWindow {
            label: window.label,
            used_percent: window.used_percent,
            remaining_percent: window.remaining_percent,
            window_minutes: window.window_minutes,
            resets_at: window.resets_at.0,
            read_at_ms: at_ms,
            source,
        }
    }

    /// The window as the API shows it, stamped with when it was read.
    pub fn to_window(&self) -> QuotaWindow {
        QuotaWindow {
            label: self.label.clone(),
            used_percent: self.used_percent,
            remaining_percent: self.remaining_percent,
            window_minutes: self.window_minutes,
            resets_at: Nullable(self.resets_at.clone()),
            updated_at: Optional(Some(iso_ms(self.read_at_ms))),
        }
    }

    /// When this window resets, in epoch milliseconds, if stated and valid ISO-8601.
    pub fn resets_at_ms(&self) -> Option<i64> {
        self.resets_at.as_deref().and_then(droppen_base::time::parse_iso_ms)
    }

    /// Whether this window's reset instant has already passed at `now_ms`.
    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.resets_at_ms().is_some_and(|at| at <= now_ms)
    }
}

/// Merge `incoming` into `windows` by label.
///
/// A window the new reading names is replaced; one it does not name keeps its
/// own, older, instant. The one exception is a reading *older* than the window
/// already held — two instances, or a probe that took a while beside a session
/// that did not — which loses, so the order writes happen to land in cannot
/// wind a window back.
fn merge_into(windows: &mut Vec<StoredWindow>, incoming: impl IntoIterator<Item = StoredWindow>) {
    for new in incoming {
        match windows.iter_mut().find(|held| held.label == new.label) {
            Some(held) if held.read_at_ms > new.read_at_ms => {}
            Some(held) => *held = new,
            None => windows.push(new),
        }
    }
    // Shortest window first, windows of unknown length last: `5h`, `weekly`,
    // `weekly (Fable)`, whichever source put them there first.
    windows.sort_by(|a, b| (a.window_minutes == 0, a.window_minutes, &a.label).cmp(&(b.window_minutes == 0, b.window_minutes, &b.label)));
}

/// What the shared file holds for one login.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SharedReading {
    /// Every window ever read, each with its own instant.
    pub windows: Vec<StoredWindow>,
    /// The last fallback probe's failure; `None` once a probe succeeds.
    pub probe_error: Option<QuotaProbeError>,
    /// When that failure happened, epoch milliseconds.
    pub probe_error_at_ms: Option<i64>,
    /// Whether that failure was a 429, which backs off for
    /// [`RATE_LIMIT_BACKOFF`] rather than [`PROBE_FAILURE_BACKOFF`].
    pub probe_rate_limited: bool,
    /// When the last probe of any outcome finished, epoch milliseconds.
    pub probed_at_ms: Option<i64>,
}

/// Whether the fallback probe should run for a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// The newest window is recent enough.
    Fresh,
    /// A probe failed recently (or reported `not_logged_in`); leave the login
    /// alone until this instant.
    BackingOff {
        /// Epoch milliseconds.
        until_ms: i64,
    },
    /// Probe it.
    Due,
}

impl SharedReading {
    /// Merge one reading's windows, all read at `at_ms`.
    ///
    /// Session readings also prune any stored window absent from `windows`
    /// whose `resets_at` has already passed by `at_ms`.
    pub fn merge(&mut self, windows: Vec<QuotaWindow>, at_ms: i64, source: QuotaReadingSource) {
        let stored: Vec<StoredWindow> = windows.into_iter().map(|w| StoredWindow::new(w, at_ms, source)).collect();
        match source {
            QuotaReadingSource::Session => self.merge_session_stored(&stored),
            QuotaReadingSource::Probe => merge_into(&mut self.windows, stored),
        }
    }

    /// Merge windows that already carry their instants.
    pub fn merge_stored(&mut self, windows: &[StoredWindow]) {
        merge_into(&mut self.windows, windows.iter().cloned());
    }

    /// Merge session windows that already carry their instants, then prune any
    /// previously stored window absent from this reading whose `resets_at` has
    /// already passed.
    pub fn merge_session_stored(&mut self, windows: &[StoredWindow]) {
        if windows.is_empty() {
            return;
        }
        let at_ms = windows.iter().map(|w| w.read_at_ms).max().unwrap_or(i64::MIN);
        merge_into(&mut self.windows, windows.iter().cloned());
        self.windows
            .retain(|held| windows.iter().any(|incoming| incoming.label == held.label) || !held.is_expired(at_ms));
    }

    /// Forget a remembered probe failure, keeping any stored windows.
    ///
    /// Also clears `probed_at_ms` so re-verifying a login after a recent
    /// failed probe makes the fallback due immediately instead of waiting out
    /// `fallback_after`.
    pub fn clear_probe_error(&mut self) {
        self.probe_error = None;
        self.probe_error_at_ms = None;
        self.probe_rate_limited = false;
        self.probed_at_ms = None;
    }

    /// Clear a remembered [`QuotaProbeError::NotLoggedIn`] verdict when a newer
    /// session reading proves the same login is signed in again.
    ///
    /// Valid for logins whose sessions and `/usage` probe share one credential
    /// ([`UsageLogin::Local`], [`UsageLogin::AgyLocal`], and [`AccountKind::Local`]
    /// accounts): stored OAuth accounts run sessions on a long-lived
    /// `setup-token` while `/usage` uses a separate OAuth config dir.
    pub fn heal_not_logged_in_if_newer(&mut self, windows: &[StoredWindow]) {
        if self.probe_error != Some(QuotaProbeError::NotLoggedIn) {
            return;
        }
        let newest_in = windows.iter().map(|w| w.read_at_ms).max();
        let failed_at = self.probe_error_at_ms.unwrap_or(i64::MIN);
        if newest_in.is_some_and(|at| at > failed_at) {
            self.clear_probe_error();
        }
    }

    /// Whether this reading records a [`QuotaProbeError::NotLoggedIn`] verdict of
    /// a probe started before `before_ms`. One without a time is not known to be.
    pub fn is_not_logged_in_before(&self, before_ms: i64) -> bool {
        self.probe_error == Some(QuotaProbeError::NotLoggedIn) && self.probe_error_at_ms.is_some_and(|at| at < before_ms)
    }

    /// Whether this reading records a [`QuotaProbeError::NotLoggedIn`] verdict
    /// with no newer session/probe window that supersedes it.
    pub fn is_unhealed_not_logged_in(&self) -> bool {
        if self.probe_error != Some(QuotaProbeError::NotLoggedIn) {
            return false;
        }
        let failed_at = self.probe_error_at_ms.or(self.probed_at_ms).unwrap_or(i64::MIN);
        self.newest().is_none_or(|w| w.read_at_ms <= failed_at)
    }

    /// Record a finished probe, stamped with the instant it **started**
    /// (`started_at_ms`).
    ///
    /// A clean probe is a full snapshot that replaces the stored windows while
    /// preserving any window recorded at or after `started_at_ms` (so a session
    /// reading that landed while the 1.5–20 s probe was in flight survives and
    /// wins over the probe's older snapshot). A failed probe keeps whatever was
    /// already stored so a failure never blanks the panel.
    pub fn record_probe(&mut self, probe: UsageProbe, started_at_ms: i64) {
        match probe.error {
            None => {
                let newer_existing: Vec<StoredWindow> = self.windows.drain(..).filter(|w| w.read_at_ms >= started_at_ms).collect();
                let incoming = probe
                    .windows
                    .into_iter()
                    .map(|w| StoredWindow::new(w, started_at_ms, QuotaReadingSource::Probe));
                merge_into(&mut self.windows, incoming);
                merge_into(&mut self.windows, newer_existing);
                self.clear_probe_error();
                self.probed_at_ms = Some(started_at_ms);
            }
            Some(error) => {
                self.probed_at_ms = Some(started_at_ms);
                self.probe_error = Some(error);
                self.probe_error_at_ms = Some(started_at_ms);
                self.probe_rate_limited = probe.rate_limited;
            }
        }
    }

    /// The stored windows whose reset instant has not yet passed at `now_ms`.
    pub fn active_windows(&self, now_ms: i64) -> Vec<&StoredWindow> {
        self.windows.iter().filter(|w| !w.is_expired(now_ms)).collect()
    }

    /// The most recently read window.
    pub fn newest(&self) -> Option<&StoredWindow> {
        self.windows.iter().max_by_key(|w| w.read_at_ms)
    }

    /// Whether the fallback probe should run now.
    ///
    /// A `NotLoggedIn` verdict backs off for [`NOT_LOGGED_IN_BACKOFF`] (12 h)
    /// — stopping the 30-minute retry loop while still self-healing after an
    /// upgrade if a `/usage` format change ever misclassified a live login.
    /// Re-verifying the login (or, for the local login, a newer session
    /// reading) clears it immediately. A transient failure (`ProbeFailed` /
    /// 429) backs off for [`PROBE_FAILURE_BACKOFF`] or [`RATE_LIMIT_BACKOFF`],
    /// winning over staleness so a failing probe is not hammered.
    ///
    /// Freshness is the newer of the latest active window and the last clean
    /// probe (`probed_at_ms`): a login whose session windows have all reset
    /// becomes due once, and a clean probe whose windows all already reset
    /// still stays `Fresh` for `fallback_after` so the 60 s sweep stays within
    /// the ≤4 probes/hour budget.
    pub fn fallback(&self, now_ms: i64, fallback_after: Duration) -> Fallback {
        if let (Some(error), Some(at)) = (self.probe_error, self.probe_error_at_ms) {
            let backoff = match error {
                QuotaProbeError::NotLoggedIn => NOT_LOGGED_IN_BACKOFF,
                QuotaProbeError::ProbeFailed if self.probe_rate_limited => RATE_LIMIT_BACKOFF,
                QuotaProbeError::ProbeFailed => PROBE_FAILURE_BACKOFF,
            };
            let until_ms = at.saturating_add(backoff.as_millis() as i64);
            if now_ms < until_ms {
                return Fallback::BackingOff { until_ms };
            }
        }
        let newest_active_at = self.active_windows(now_ms).into_iter().map(|w| w.read_at_ms).max();
        let clean_probe_at = self.probe_error.is_none().then_some(self.probed_at_ms).flatten();
        let freshest = match (newest_active_at, clean_probe_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        match freshest {
            Some(at) if now_ms.saturating_sub(at) < fallback_after.as_millis() as i64 => Fallback::Fresh,
            _ => Fallback::Due,
        }
    }
}

/// Read a login's shared file. Takes no lock: writes land by rename.
///
/// A missing file is an empty reading; so is an unreadable one, with a warning,
/// because the next write replaces it whole.
pub fn load(path: &Path) -> SharedReading {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::warn!(path = %path.display(), %error, "quota: the shared reading file is not readable; starting it afresh");
            SharedReading::default()
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => SharedReading::default(),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "quota: cannot read the shared reading file");
            SharedReading::default()
        }
    }
}

/// Read, change and write a login's shared file, under its lock.
///
/// The lock is `<file>.lock` and blocking: every holder is one of these short
/// read-modify-writes, never a probe. The new contents go to a temporary file
/// beside the real one and are renamed over it.
pub fn update(path: &Path, change: impl FnOnce(&mut SharedReading)) -> io::Result<SharedReading> {
    let parent = path.parent().ok_or_else(|| io::Error::other("a reading file has no directory"))?;
    std::fs::create_dir_all(parent)?;
    let _lock = Flock::exclusive(&with_suffix(path, ".lock"))?;
    let mut reading = load(path);
    change(&mut reading);
    let bytes = serde_json::to_vec_pretty(&reading).map_err(io::Error::other)?;
    write_atomic(path, &bytes)?;
    Ok(reading)
}

/// `path` with `suffix` appended to its file name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(|name| name.to_os_string()).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// Write `bytes` to `path` so a reader sees the old file or the new one, never
/// a mixture.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = with_suffix(path, &format!(".tmp.{}", std::process::id()));
    let written = (|| {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    let renamed = written.and_then(|()| std::fs::rename(&tmp, path));
    if renamed.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    renamed
}

/// An exclusive `flock`, released when dropped.
///
/// `flock` locks belong to the open file description, so two separate opens of
/// one file contend even inside a single process — which is what lets one
/// instance's probe lock hold off a second attempt of its own, and what the
/// tests use to stand in for a second instance.
struct Flock {
    file: File,
}

impl Flock {
    fn open(path: &Path) -> io::Result<File> {
        OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
    }

    /// Wait for the lock.
    fn exclusive(path: &Path) -> io::Result<Flock> {
        let file = Self::open(path)?;
        loop {
            // SAFETY: `flock` on a descriptor this function owns; it touches no
            // memory of ours.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(Flock { file });
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    /// Take the lock if nobody holds it; `None` if somebody does.
    fn try_exclusive(path: &Path) -> io::Result<Option<Flock>> {
        let file = Self::open(path)?;
        // SAFETY: as above.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(Flock { file }));
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(error)
        }
    }
}

impl Drop for Flock {
    fn drop(&mut self) {
        // Closing the descriptor would release it anyway; saying so is cheaper
        // than relying on the order fields are dropped in.
        // SAFETY: as above.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// The machine-wide right to probe one usage login, held for the whole probe.
pub struct ProbeLock {
    _lock: Flock,
}

impl ProbeLock {
    /// Take it if nobody on this machine holds it; `None` if somebody does.
    ///
    /// Never waits: a probe that finds another one running has nothing to add,
    /// because that one's result is about to land in the shared file.
    pub fn try_acquire(path: &Path) -> io::Result<Option<ProbeLock>> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(Flock::try_exclusive(path)?.map(|lock| ProbeLock { _lock: lock }))
    }
}

// ------------------------------------------------------------- the throttle

/// Session readings for one login, held between writes of its shared file.
#[derive(Debug, Default)]
pub struct Throttle {
    /// When the file was last written from here.
    last_write: Option<Instant>,
    /// Readings not yet written, merged by label.
    pending: Vec<StoredWindow>,
    /// Whether a flush of `pending` is already scheduled.
    scheduled: bool,
    /// Whether newer session windows for this login may heal a stored
    /// [`QuotaProbeError::NotLoggedIn`] verdict (true for local logins).
    heal_not_logged_in: bool,
}

/// What to do with a session reading that was just offered.
#[derive(Debug, PartialEq)]
pub enum Offer {
    /// Write these windows now.
    Write(Vec<StoredWindow>),
    /// Held. `Some` asks for a flush this far from now; `None` means one is
    /// already on its way.
    Hold(Option<Duration>),
}

impl Throttle {
    /// Offer a reading; it is written at once unless the file was written less
    /// than [`SESSION_FLUSH_EVERY`] ago.
    pub fn offer(&mut self, now: Instant, windows: Vec<StoredWindow>) -> Offer {
        merge_into(&mut self.pending, windows);
        match self.last_write {
            Some(at) if now.saturating_duration_since(at) < SESSION_FLUSH_EVERY => {
                if self.scheduled {
                    Offer::Hold(None)
                } else {
                    self.scheduled = true;
                    Offer::Hold(Some(SESSION_FLUSH_EVERY - now.saturating_duration_since(at)))
                }
            }
            _ => {
                self.last_write = Some(now);
                self.scheduled = false;
                Offer::Write(std::mem::take(&mut self.pending))
            }
        }
    }

    /// Everything held, to be written now, whatever the clock says; `None` when
    /// nothing is held.
    pub fn take(&mut self, now: Instant) -> Option<Vec<StoredWindow>> {
        self.scheduled = false;
        if self.pending.is_empty() {
            return None;
        }
        self.last_write = Some(now);
        Some(std::mem::take(&mut self.pending))
    }

    /// Everything held, when the interval since the last write is up.
    pub fn due(&mut self, now: Instant) -> Option<Vec<StoredWindow>> {
        if self.last_write.is_some_and(|at| now.saturating_duration_since(at) < SESSION_FLUSH_EVERY) {
            return None;
        }
        self.take(now)
    }

    /// What is held right now.
    pub fn pending(&self) -> &[StoredWindow] {
        &self.pending
    }

    /// Record whether session readings for this login may heal a remembered
    /// [`QuotaProbeError::NotLoggedIn`] verdict.
    pub fn note_heal(&mut self, heal: bool) {
        self.heal_not_logged_in |= heal;
    }

    /// Whether session readings for this login may heal [`QuotaProbeError::NotLoggedIn`].
    pub fn heals_not_logged_in(&self) -> bool {
        self.heal_not_logged_in
    }
}

#[cfg(test)]
mod tests;
