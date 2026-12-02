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
use crate::store::{account_dir_in, usage_config_dir_in};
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
/// `/usage` output format change ever produces a false `not_logged_in`
/// (remember `claude auth status --json` checks local token presence only and
/// cannot tell a revoked refresh token from a live one). Re-verifying the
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
    /// A stored account, by uuid.
    Account(String),
}

/// Everything a probe of one login needs to know about the disk.
#[derive(Debug, Clone)]
pub struct ProbeTarget {
    /// `CLAUDE_CONFIG_DIR` for the probe; `None` for the user's own login.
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
            UsageLogin::Account(id) => account_dir_in(paths, id).ok().map(|dir| dir.join("usage.json")),
        }
    }

    /// Where a probe of this login runs and what it locks.
    ///
    /// An account's lock sits in its usage login, `<data>/accounts/<id>/claude`,
    /// which is exactly the directory whose refresh token it protects. The local
    /// login's lock sits next to its reading file rather than in `~/.claude`:
    /// the user's own root is never written to by this server.
    pub fn probe_target(&self, paths: &Paths) -> Option<ProbeTarget> {
        let reading_file = self.reading_file(paths)?;
        Some(match self {
            UsageLogin::Local => ProbeTarget {
                config_dir: None,
                lock: paths.data_dir().join("local-usage.probe.lock"),
                reading_file,
            },
            UsageLogin::Account(id) => {
                let dir = usage_config_dir_in(paths, id).ok()?;
                ProbeTarget {
                    lock: probe_lock_path(&dir),
                    config_dir: Some(dir),
                    reading_file,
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
        self.windows.retain(|held| {
            windows.iter().any(|incoming| incoming.label == held.label) || !held.is_expired(at_ms)
        });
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
    /// Only valid for logins whose sessions and `/usage` probe share one
    /// credential ([`UsageLogin::Local`]): stored accounts run sessions on a
    /// long-lived `setup-token` while `/usage` uses a separate OAuth config dir.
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
                let newer_existing: Vec<StoredWindow> = self
                    .windows
                    .drain(..)
                    .filter(|w| w.read_at_ms >= started_at_ms)
                    .collect();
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const MINUTE: i64 = 60_000;

    fn stored(label: &str, minutes: i64, used: f64, at_ms: i64, source: QuotaReadingSource) -> StoredWindow {
        StoredWindow::new(QuotaWindow::new(label.to_string(), minutes, used, None), at_ms, source)
    }

    fn labels(windows: &[StoredWindow]) -> Vec<&str> {
        windows.iter().map(|w| w.label.as_str()).collect()
    }

    #[test]
    fn a_merge_replaces_the_windows_it_names_and_keeps_the_rest_with_their_own_instants() {
        let t0 = 1_790_000_000_000;
        let mut reading = SharedReading::default();
        reading.merge(
            vec![
                QuotaWindow::new("5h".into(), 300, 10.0, None),
                QuotaWindow::new("weekly".into(), 10080, 40.0, None),
                QuotaWindow::new("weekly (Fable)".into(), 10080, 80.0, None),
            ],
            t0,
            QuotaReadingSource::Probe,
        );
        // A session event names two of the three.
        reading.merge(
            vec![QuotaWindow::new("5h".into(), 300, 19.0, None), QuotaWindow::new("weekly".into(), 10080, 46.0, None)],
            t0 + 20 * MINUTE,
            QuotaReadingSource::Session,
        );

        assert_eq!(labels(&reading.windows), ["5h", "weekly", "weekly (Fable)"]);
        let by = |label: &str| reading.windows.iter().find(|w| w.label == label).expect(label).clone();
        assert_eq!(by("5h").used_percent, 19.0);
        assert_eq!(by("5h").read_at_ms, t0 + 20 * MINUTE);
        assert_eq!(by("5h").source, QuotaReadingSource::Session);
        assert_eq!(by("weekly").read_at_ms, t0 + 20 * MINUTE);
        assert_eq!(by("weekly (Fable)").used_percent, 80.0, "a window the event does not name is kept");
        assert_eq!(by("weekly (Fable)").read_at_ms, t0, "with its own, older, instant");
        assert_eq!(by("weekly (Fable)").source, QuotaReadingSource::Probe);

        let newest = reading.newest().expect("a newest window");
        assert_eq!(newest.read_at_ms, t0 + 20 * MINUTE, "the login's instant is its newest window's");
        assert_eq!(newest.source, QuotaReadingSource::Session);

        // A reading older than what is held cannot wind a window back.
        reading.merge(vec![QuotaWindow::new("5h".into(), 300, 99.0, None)], t0 + MINUTE, QuotaReadingSource::Probe);
        assert_eq!(by_label(&reading, "5h").used_percent, 19.0);

        // Stamped on the way out.
        let shown = by_label(&reading, "weekly (Fable)").to_window();
        assert_eq!(shown.updated_at.0, Some(iso_ms(t0)));
    }

    fn by_label(reading: &SharedReading, label: &str) -> StoredWindow {
        reading.windows.iter().find(|w| w.label == label).expect(label).clone()
    }

    #[test]
    fn a_failed_probe_keeps_the_windows_and_records_its_verdict() {
        let t0 = 1_790_000_000_000;
        let mut reading = SharedReading::default();
        reading.record_probe(
            UsageProbe {
                windows: vec![QuotaWindow::new("5h".into(), 300, 10.0, None)],
                error: None,
                rate_limited: false,
            },
            t0,
        );
        assert_eq!(reading.windows.len(), 1);
        assert_eq!(reading.probe_error, None);

        reading.record_probe(
            UsageProbe {
                windows: vec![],
                error: Some(QuotaProbeError::NotLoggedIn),
                rate_limited: false,
            },
            t0 + MINUTE,
        );
        assert_eq!(reading.windows.len(), 1, "a failure must not blank the panel");
        assert_eq!(reading.windows[0].read_at_ms, t0, "and must not claim to be fresh");
        assert_eq!(reading.probe_error, Some(QuotaProbeError::NotLoggedIn));
        assert_eq!(reading.probe_error_at_ms, Some(t0 + MINUTE));
        assert_eq!(reading.probed_at_ms, Some(t0 + MINUTE));

        // A clean probe clears the verdict.
        reading.record_probe(
            UsageProbe {
                windows: vec![QuotaWindow::new("5h".into(), 300, 12.0, None)],
                error: None,
                rate_limited: false,
            },
            t0 + 40 * MINUTE,
        );
        assert_eq!(reading.probe_error, None);
        assert_eq!(reading.probe_error_at_ms, None);
    }

    #[test]
    fn the_fallback_probes_only_a_stale_login_with_no_recent_failure() {
        let after = DEFAULT_FALLBACK_AFTER;
        let t0 = 1_790_000_000_000;

        // Never read at all: probe it.
        assert_eq!(SharedReading::default().fallback(t0, after), Fallback::Due);

        let mut reading = SharedReading::default();
        reading.merge(vec![QuotaWindow::new("5h".into(), 300, 10.0, None)], t0, QuotaReadingSource::Session);
        assert_eq!(reading.fallback(t0 + 14 * MINUTE, after), Fallback::Fresh, "a session read it lately");
        assert_eq!(reading.fallback(t0 + 15 * MINUTE, after), Fallback::Due, "nothing has run for 15 minutes");

        // A transient probe failure holds off for half an hour and then retries.
        let mut failed = reading.clone();
        failed.record_probe(
            UsageProbe {
                windows: vec![],
                error: Some(QuotaProbeError::ProbeFailed),
                rate_limited: false,
            },
            t0 + 20 * MINUTE,
        );
        assert_eq!(
            failed.fallback(t0 + 49 * MINUTE, after),
            Fallback::BackingOff { until_ms: t0 + 50 * MINUTE },
            "ProbeFailed backs off for 30 minutes"
        );
        assert_eq!(
            failed.fallback(t0 + 50 * MINUTE, after),
            Fallback::Due,
            "ProbeFailed is forgiven after 30 minutes"
        );

        // NotLoggedIn backs off for 12 hours instead of hammering every 30
        // minutes, while still allowing a future probe to self-heal if a parser
        // or format change caused a false verdict.
        let mut dead = reading.clone();
        let dead_at = t0 + 20 * MINUTE;
        dead.record_probe(
            UsageProbe {
                windows: vec![],
                error: Some(QuotaProbeError::NotLoggedIn),
                rate_limited: false,
            },
            dead_at,
        );
        let dead_until = dead_at + NOT_LOGGED_IN_BACKOFF.as_millis() as i64;
        assert_eq!(dead.fallback(t0 + 49 * MINUTE, after), Fallback::BackingOff { until_ms: dead_until });
        assert_eq!(
            dead.fallback(t0 + 50 * MINUTE, after),
            Fallback::BackingOff { until_ms: dead_until },
            "must not retry after 30 minutes"
        );
        assert_eq!(
            dead.fallback(dead_until - 1, after),
            Fallback::BackingOff { until_ms: dead_until },
            "stays backed off for the full 12 hours"
        );
        assert_eq!(
            dead.fallback(dead_until, after),
            Fallback::Due,
            "eventually probes again so a parser fix can self-heal without re-login"
        );
        dead.clear_probe_error();
        assert_eq!(dead.probe_error, None);
        assert_eq!(dead.probe_error_at_ms, None);
        assert!(!dead.probe_rate_limited);
        assert_eq!(dead.fallback(t0 + 50 * MINUTE, after), Fallback::Due, "clearing the error re-enables probing immediately");

        // A 429 keeps its own backoff.
        let mut limited = reading.clone();
        limited.record_probe(
            UsageProbe {
                windows: vec![],
                error: Some(QuotaProbeError::ProbeFailed),
                rate_limited: true,
            },
            t0 + 20 * MINUTE,
        );
        assert!(limited.probe_rate_limited);
        let until_ms = t0 + 20 * MINUTE + RATE_LIMIT_BACKOFF.as_millis() as i64;
        assert_eq!(limited.fallback(t0 + 21 * MINUTE, after), Fallback::BackingOff { until_ms });

        // A fresh session reading beats a stale failure: nothing to probe for.
        let mut revived = limited.clone();
        revived.merge(vec![QuotaWindow::new("5h".into(), 300, 30.0, None)], t0 + 60 * MINUTE, QuotaReadingSource::Session);
        assert_eq!(revived.fallback(t0 + 61 * MINUTE, after), Fallback::Fresh);
    }

    #[test]
    fn a_held_probe_lock_turns_the_second_prober_away() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("claude").join(PROBE_LOCK_NAME);

        // Two handles, opened separately, stand in for two instances.
        let first = ProbeLock::try_acquire(&path).expect("lockable").expect("the first prober gets it");
        assert!(path.exists(), "the lock creates its own directory");
        assert!(
            ProbeLock::try_acquire(&path).expect("lockable").is_none(),
            "a second prober skips rather than waits"
        );
        drop(first);
        assert!(
            ProbeLock::try_acquire(&path).expect("lockable").is_some(),
            "and gets it once the first is done"
        );
    }

    #[test]
    fn the_shared_file_round_trips_and_is_replaced_whole() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("accounts").join("x").join("usage.json");
        assert_eq!(load(&path), SharedReading::default(), "no file is an empty reading");

        let t0 = 1_790_000_000_000;
        let written = update(&path, |r| {
            r.merge(
                vec![QuotaWindow::new("5h".into(), 300, 19.0, Some("2026-09-26T15:20:00.000Z".into()))],
                t0,
                QuotaReadingSource::Session,
            );
            r.record_probe(
                UsageProbe {
                    windows: vec![],
                    error: Some(QuotaProbeError::NotLoggedIn),
                    rate_limited: false,
                },
                t0 + MINUTE,
            );
        })
        .expect("written");
        assert_eq!(load(&path), written, "what is read back is what was written");

        let raw: Value = serde_json::from_slice(&std::fs::read(&path).expect("file")).expect("json");
        assert_eq!(raw["windows"][0]["source"], "session");
        assert_eq!(raw["windows"][0]["readAtMs"], t0);
        assert_eq!(raw["probeError"], "not_logged_in");
        assert_eq!(raw["probeErrorAtMs"], t0 + MINUTE);

        // Nothing is left beside it but the lock.
        let mut names: Vec<String> = std::fs::read_dir(path.parent().expect("dir"))
            .expect("dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["usage.json", "usage.json.lock"]);

        // Garbage on disk is a fresh start, not a failure.
        std::fs::write(&path, b"{ not json").expect("garbage");
        assert_eq!(load(&path), SharedReading::default());
        update(&path, |r| {
            r.merge(vec![QuotaWindow::new("weekly".into(), 10080, 1.0, None)], t0, QuotaReadingSource::Probe)
        })
        .expect("rewritten");
        assert_eq!(labels(&load(&path).windows), ["weekly"]);
    }

    /// Writers that race lose nothing: each one's read-modify-write happens
    /// under the lock, so every label lands.
    #[test]
    fn concurrent_writers_serialize_on_the_file_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("usage.json");
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let path = path.clone();
                std::thread::spawn(move || {
                    update(&path, |r| {
                        r.merge(vec![QuotaWindow::new(format!("w{n}"), 60, n as f64, None)], 1, QuotaReadingSource::Session)
                    })
                    .expect("written");
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("writer");
        }
        assert_eq!(load(&path).windows.len(), 8);
    }

    #[test]
    fn session_readings_are_written_at_most_once_per_interval() {
        let start = Instant::now();
        let reading = |used: f64, at: i64| vec![stored("5h", 300, used, at, QuotaReadingSource::Session)];
        let mut throttle = Throttle::default();

        // The first goes straight through.
        assert_eq!(throttle.offer(start, reading(1.0, 1)), Offer::Write(reading(1.0, 1)));
        assert!(throttle.pending().is_empty());

        // Inside the interval: held, and a flush is asked for when it is up.
        let five = Duration::from_secs(5);
        assert_eq!(
            throttle.offer(start + five, reading(2.0, 2)),
            Offer::Hold(Some(SESSION_FLUSH_EVERY - five))
        );
        // Another: held too, newest kept, no second flush asked for.
        assert_eq!(throttle.offer(start + five * 2, reading(3.0, 3)), Offer::Hold(None));
        assert_eq!(throttle.pending(), reading(3.0, 3).as_slice(), "the newest reading is what is held");

        // The interval is not up yet, so a periodic sweep leaves it...
        assert_eq!(throttle.due(start + five * 2), None);
        // ...and once it is, the held reading goes out.
        assert_eq!(throttle.due(start + SESSION_FLUSH_EVERY), Some(reading(3.0, 3)));
        assert_eq!(throttle.due(start + SESSION_FLUSH_EVERY * 3), None, "nothing held, nothing to write");

        // The next offer after a flush is measured from that flush.
        assert_eq!(
            throttle.offer(start + SESSION_FLUSH_EVERY + five, reading(4.0, 4)),
            Offer::Hold(Some(SESSION_FLUSH_EVERY - five))
        );
        assert_eq!(
            throttle.take(start + SESSION_FLUSH_EVERY + five),
            Some(reading(4.0, 4)),
            "a scheduled flush takes it whatever the clock says"
        );
        assert_eq!(throttle.take(start + SESSION_FLUSH_EVERY + five), None);
    }

    #[test]
    fn the_files_sit_where_both_instances_look() {
        let paths = Paths::for_instance(PathBuf::from("/home/me"), "bob");
        let id = "0b6f7a7e-2f7a-4d8e-9d0c-1a2b3c4d5e6f";
        let account = UsageLogin::Account(id.into());
        assert_eq!(
            account.reading_file(&paths),
            Some(PathBuf::from(format!("/home/me/.local/share/remote-hand/accounts/{id}/usage.json"))),
            "machine-level, beside the usage login rather than in an instance"
        );
        let target = account.probe_target(&paths).expect("a target");
        assert_eq!(
            target.config_dir,
            Some(PathBuf::from(format!("/home/me/.local/share/remote-hand/accounts/{id}/claude")))
        );
        assert_eq!(
            target.lock,
            PathBuf::from(format!("/home/me/.local/share/remote-hand/accounts/{id}/claude/.rh-probe.lock"))
        );

        let local = UsageLogin::Local.probe_target(&paths).expect("a target");
        assert_eq!(local.reading_file, PathBuf::from("/home/me/.local/share/remote-hand/local-usage.json"));
        assert_eq!(local.config_dir, None);
        assert!(!local.lock.starts_with("/home/me/.claude"), "nothing is written into the user's own root");

        assert_eq!(
            UsageLogin::Account("../../etc".into()).reading_file(&paths),
            None,
            "only a uuid names a directory"
        );
    }

    /// A clean `/usage` probe is a complete snapshot stamped with its **start**
    /// instant: obsolete windows from before the probe started are dropped,
    /// while any session window recorded at or after the probe start (during
    /// the 1.5–20 s probe run) survives and wins over the probe's older values.
    #[test]
    fn a_full_probe_snapshot_replaces_stored_windows_keeping_mid_probe_session_windows() {
        let t0 = 1_790_000_000_000;
        let probe_started = t0 + 20 * MINUTE;
        let mut reading = SharedReading::default();
        reading.merge(
            vec![
                QuotaWindow::new("5h".into(), 300, 28.0, Some(iso_ms(t0 + 180 * MINUTE))),
                QuotaWindow::new("weekly".into(), 10080, 40.0, Some(iso_ms(t0 + 7 * 24 * 60 * MINUTE))),
                QuotaWindow::new("weekly (Fable)".into(), 10080, 100.0, Some(iso_ms(t0 + 7 * 24 * 60 * MINUTE))),
            ],
            t0,
            QuotaReadingSource::Probe,
        );
        // While the probe (started at `probe_started`) is still running, a live
        // session reports an extra family window (at `probe_started + 2 s`) and
        // an updated `weekly` (at `probe_started`), flushed before the probe
        // completes at `probe_started + 5 s`.
        reading.merge(
            vec![
                QuotaWindow::new("weekly".into(), 10080, 45.0, Some(iso_ms(t0 + 7 * 24 * 60 * MINUTE))),
            ],
            probe_started,
            QuotaReadingSource::Session,
        );
        reading.merge(
            vec![QuotaWindow::new("weekly (Opus)".into(), 10080, 97.0, Some(iso_ms(t0 + 7 * 24 * 60 * MINUTE)))],
            probe_started + 2_000,
            QuotaReadingSource::Session,
        );

        // The probe completes later and records its snapshot against `probe_started`,
        // reporting only `weekly` (33%) without `5h`, `weekly (Fable)`, or `weekly (Opus)`.
        reading.record_probe(
            UsageProbe {
                windows: vec![QuotaWindow::new("weekly".into(), 10080, 33.0, Some(iso_ms(t0 + 7 * 24 * 60 * MINUTE)))],
                error: None,
                rate_limited: false,
            },
            probe_started,
        );

        assert_eq!(
            labels(&reading.windows),
            ["weekly", "weekly (Opus)"],
            "obsolete pre-probe 5h and weekly (Fable) are dropped; mid-probe session windows survive"
        );
        assert_eq!(
            by_label(&reading, "weekly").used_percent,
            45.0,
            "session reading at >= probe_started wins over the probe's older value"
        );
        assert_eq!(by_label(&reading, "weekly").source, QuotaReadingSource::Session);
        assert_eq!(by_label(&reading, "weekly (Opus)").used_percent, 97.0);
        assert_eq!(by_label(&reading, "weekly (Opus)").source, QuotaReadingSource::Session);
    }

    /// Session ingest prunes windows whose reset has already passed and that
    /// are absent from the new reading, while retaining unexpired windows.
    #[test]
    fn session_ingest_prunes_past_reset_absent_windows_and_keeps_unexpired_ones() {
        let t0 = 1_790_000_000_000;
        let t1 = t0 + 5 * 24 * 60 * MINUTE;
        let mut reading = SharedReading::default();
        reading.merge(
            vec![
                // Reset already passed before t1.
                QuotaWindow::new("5h".into(), 300, 28.0, Some(iso_ms(t0 + 300 * MINUTE))),
                // Reset still in the future at t1.
                QuotaWindow::new("weekly (Fable)".into(), 10080, 60.0, Some(iso_ms(t1 + 2 * 24 * 60 * MINUTE))),
                QuotaWindow::new("weekly".into(), 10080, 40.0, Some(iso_ms(t1 + 2 * 24 * 60 * MINUTE))),
            ],
            t0,
            QuotaReadingSource::Probe,
        );

        // New session reading reports only `weekly` (five_hour is null on this plan).
        reading.merge(
            vec![QuotaWindow::new("weekly".into(), 10080, 52.0, Some(iso_ms(t1 + 2 * 24 * 60 * MINUTE)))],
            t1,
            QuotaReadingSource::Session,
        );

        assert_eq!(
            labels(&reading.windows),
            ["weekly", "weekly (Fable)"],
            "past-reset 5h is pruned; active weekly (Fable) is kept"
        );
        assert_eq!(by_label(&reading, "weekly").used_percent, 52.0);
    }

    /// Past-reset windows are excluded from `active_windows`: a session-only
    /// login whose windows have all reset becomes due, while a clean probe
    /// whose returned windows have already reset still stays `Fresh` for
    /// `fallback_after` (15 m) so the 60 s sweep respects the ≤4 probes/h cap.
    #[test]
    fn past_reset_windows_are_never_active_and_clean_probe_respects_fallback_budget() {
        let t0 = 1_790_000_000_000;
        let mut reading = SharedReading::default();
        reading.merge(
            vec![
                QuotaWindow::new("5h".into(), 300, 70.0, Some(iso_ms(t0 + 2 * MINUTE))),
                QuotaWindow::new("weekly".into(), 10080, 40.0, Some(iso_ms(t0 + 60 * MINUTE))),
            ],
            t0,
            QuotaReadingSource::Session,
        );

        // At t0 + 3m: 5h has reset, weekly is still active.
        let active: Vec<&str> = reading.active_windows(t0 + 3 * MINUTE).iter().map(|w| w.label.as_str()).collect();
        assert_eq!(active, ["weekly"]);
        assert_eq!(reading.fallback(t0 + 3 * MINUTE, DEFAULT_FALLBACK_AFTER), Fallback::Fresh);

        // Session-only login whose windows all reset becomes Due once.
        let mut all_expired = SharedReading::default();
        all_expired.merge(
            vec![QuotaWindow::new("5h".into(), 300, 70.0, Some(iso_ms(t0 + 2 * MINUTE)))],
            t0,
            QuotaReadingSource::Session,
        );
        assert!(all_expired.active_windows(t0 + 3 * MINUTE).is_empty());
        assert_eq!(all_expired.fallback(t0 + 3 * MINUTE, DEFAULT_FALLBACK_AFTER), Fallback::Due);

        // Once a clean probe runs and returns only already-reset windows,
        // `probed_at_ms` keeps the login Fresh for `DEFAULT_FALLBACK_AFTER`
        // (15 min) instead of re-probing on every 60 s sweep.
        let probed_at = t0 + 3 * MINUTE;
        all_expired.record_probe(
            UsageProbe {
                windows: vec![QuotaWindow::new("5h".into(), 300, 0.0, Some(iso_ms(probed_at - 1_000)))],
                error: None,
                rate_limited: false,
            },
            probed_at,
        );
        assert!(all_expired.active_windows(probed_at + 1_000).is_empty());
        assert_eq!(
            all_expired.fallback(probed_at + 1_000, DEFAULT_FALLBACK_AFTER),
            Fallback::Fresh,
            "1 s after clean probe must stay Fresh"
        );
        assert_eq!(
            all_expired.fallback(probed_at + MINUTE, DEFAULT_FALLBACK_AFTER),
            Fallback::Fresh,
            "60 s sweep after clean probe must stay Fresh"
        );
        assert_eq!(
            all_expired.fallback(probed_at + 14 * MINUTE, DEFAULT_FALLBACK_AFTER),
            Fallback::Fresh,
            "still inside 15-minute fallback budget"
        );
        assert_eq!(
            all_expired.fallback(probed_at + 15 * MINUTE, DEFAULT_FALLBACK_AFTER),
            Fallback::Due,
            "becomes Due once 15-minute fallback budget elapses"
        );
    }
}
