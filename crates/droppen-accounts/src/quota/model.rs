//! Wire types, probe and reading models, and CLI output status helpers for
//! subscription quota.

use std::path::{Path, PathBuf};

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use super::{readings, QuotaReadingSource};
use crate::store::{AccountKind, AccountProvider};
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_instance::paths::Paths;

/// One rolling window of a subscription.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    /// Human label for the window: `5h`, `weekly`, `daily`…
    pub label: String,
    /// How much of it is gone, 0–100.
    pub used_percent: f64,
    /// How much is left, 0–100.
    pub remaining_percent: f64,
    /// The window's length in minutes; 0 when unknown.
    pub window_minutes: i64,
    /// When it resets, ISO-8601.
    pub resets_at: Nullable<String>,
    /// ISO-8601 of when this window was read. Windows of one reading can differ in age.
    // A session event names only some of a login's windows, so each carries its
    // own instant. Absent on Codex windows.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub updated_at: Optional<String>,
}

/// Why an account has no windows.
///
/// `not_logged_in` is a verdict — the CLI ran and said that nobody is signed in —
/// while `probe_failed` only says there is no reading, so the UI must not send
/// the user back through `claude auth login` for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum QuotaProbeError {
    /// The CLI ran and said that nobody is signed in.
    NotLoggedIn,
    /// There is no reading: the CLI did not answer, or answered without one for
    /// a login that has none to give, such as a gateway's or an API key's.
    ProbeFailed,
}

/// The user's own Claude login.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeQuota {
    /// Subscription plan label, e.g. `Max 20x`.
    pub plan: Nullable<String>,
    /// Raw `rateLimitTier`.
    pub tier: Nullable<String>,
    /// ISO-8601 of the reading.
    // The newest window's instant.
    pub updated_at: Nullable<String>,
    /// Where the newest window was read; absent when there are no windows.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub source: Optional<QuotaReadingSource>,
    /// The rolling windows.
    pub windows: Vec<QuotaWindow>,
}

/// One stored account's live window usage, read off its sessions or probed with its own usage login.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AccountQuota {
    /// The account's uuid.
    pub id: String,
    /// Its display name.
    pub label: String,
    /// How it authenticates.
    pub kind: AccountKind,
    /// Which CLI this account authenticates.
    #[serde(default)]
    pub provider: AccountProvider,
    /// Address of the login, when one is known.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub email: Optional<String>,
    /// Whether the quota panel probes it.
    // The fallback probe, that is: session readings are shown either way.
    pub usage_enabled: bool,
    /// The rolling windows.
    // Whatever read them — present for any account a session has run under,
    // probed or not.
    pub windows: Vec<QuotaWindow>,
    /// ISO-8601 of the last reading that produced windows.
    // The newest window's instant.
    pub updated_at: Nullable<String>,
    /// Where the newest window was read; absent when there are no windows.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub source: Optional<QuotaReadingSource>,
    /// Absent when fine or still probing.
    // The fallback probe's last verdict, and only for an account it probes.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub error: Optional<QuotaProbeError>,
    /// Subscription plan label, when known (e.g. Claude local `Max 20x` or Codex `pro`).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub plan: Optional<String>,
    /// Raw subscription rate-limit tier, when known (Claude local).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub tier: Optional<String>,
    /// Whether ordinary usage is currently blocked (Codex local).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub blocked: Optional<bool>,
}

/// Where a Codex reading came from.
///
/// On the wire, for the same reason `models::ModelListSource` is: the
/// app server answers with the account's live numbers, while the session logs
/// only say what some past turn was told. One shown as the other is how a panel
/// tells a user they have 30% left of a week they have already spent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum CodexQuotaSource {
    /// `codex app-server` answered `account/rateLimits/read` just now.
    AppServer,
    /// The app server could not be asked; these numbers come out of a rollout
    /// file and are only as current as `updatedAt` says.
    SessionLog,
}

/// Codex's rolling-window usage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct CodexQuota {
    /// Plan name, e.g. `pro`.
    pub plan: Nullable<String>,
    /// ISO-8601 of the reading. For [`CodexQuotaSource::AppServer`] this is the
    /// moment the app server answered; for the log fallback it is the timestamp
    /// the rollout entry carried, which may be hours old.
    pub updated_at: Nullable<String>,
    /// The rolling windows.
    pub windows: Vec<QuotaWindow>,
    /// Which of the two readings above this is.
    pub source: CodexQuotaSource,
    /// Whether ordinary usage is blocked right now — the account is out, and
    /// the next message will be refused rather than merely expensive.
    ///
    /// `null` is *unknown*, not "fine": only the app server is asked this, so
    /// the log fallback always leaves it null rather than implying an account
    /// with 0% left is still able to run.
    pub blocked: Nullable<bool>,
}

/// The user's own Antigravity (`agy`) login quota windows.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AgyQuota {
    /// ISO-8601 of the reading.
    pub updated_at: Nullable<String>,
    /// Where the newest window was read; absent when there are no windows.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub source: Optional<QuotaReadingSource>,
    /// The rolling windows.
    pub windows: Vec<QuotaWindow>,
}

/// `GET /api/stats/quota`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct Quota {
    /// The user's own login, or `null` when there is nothing to report.
    pub claude: Nullable<ClaudeQuota>,
    /// Codex, or `null`.
    pub codex: Nullable<CodexQuota>,
    /// Antigravity local login, or `null`.
    #[serde(default)]
    pub agy: Nullable<AgyQuota>,
    /// One entry per stored account.
    pub accounts: Vec<AccountQuota>,
}

/// What one CLI usage probe produced.
#[derive(Debug, Clone, Default)]
pub struct UsageProbe {
    /// The windows it reported.
    pub windows: Vec<QuotaWindow>,
    /// Why there are none.
    pub error: Option<QuotaProbeError>,
    /// The account is over its request limit; back it off rather than retry.
    pub rate_limited: bool,
}

impl UsageProbe {
    /// A successful probe that returned one or more windows.
    pub fn ok(windows: Vec<QuotaWindow>) -> Self {
        Self {
            windows,
            error: None,
            rate_limited: false,
        }
    }

    /// A probe that failed to obtain windows (timeout, non-zero exit, missing CLI).
    pub fn failed(rate_limited: bool) -> Self {
        Self {
            windows: Vec::new(),
            error: Some(QuotaProbeError::ProbeFailed),
            rate_limited,
        }
    }

    /// The CLI ran and reported that no account is logged in.
    pub fn not_logged_in() -> Self {
        Self {
            windows: Vec::new(),
            error: Some(QuotaProbeError::NotLoggedIn),
            rate_limited: false,
        }
    }
}

// ------------------------------------------------------------ claude: parsing

impl QuotaWindow {
    /// One window as the quota panel shows it, its use clamped to 0–100 % and
    /// the remainder beside it; not yet stamped with when it was read.
    pub fn new(label: String, minutes: i64, used: f64, resets_at: Option<String>) -> Self {
        let used = used.clamp(0.0, 100.0);
        QuotaWindow {
            label,
            used_percent: used,
            remaining_percent: (100.0 - used).max(0.0),
            window_minutes: minutes,
            resets_at: Nullable(resets_at),
            updated_at: Optional(None),
        }
    }
}

// ------------------------------------------------------------------ probing

/// What the quota probes run against: the user's home directory, which the
/// `claude` and `codex` CLIs are started in, and Codex's session logs, read
/// when its app server cannot be reached.
///
/// Its own type rather than methods on [`Paths`], so that starting a probe
/// goes through this module.
#[derive(Debug, Clone)]
pub struct ProbeRoots {
    home: PathBuf,
    codex_sessions: PathBuf,
}

impl ProbeRoots {
    /// The probes of the instance `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self {
            home: paths.home.clone(),
            codex_sessions: paths.codex_sessions(),
        }
    }

    /// The user's home, where a probe of the user's own login runs.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Codex's date-partitioned sessions tree.
    pub fn codex_sessions(&self) -> &Path {
        &self.codex_sessions
    }
}

/// Markers that make a bare `429` an HTTP status code rather than an incidental
/// run of digits (a pid, a path segment, a token count). Kept narrow: the risk
/// this guards against is a *healthy* `/usage` reading being read as a 429.
const STATUS_MARKERS: [&str; 2] = ["http", "rate limit"];
/// How far on either side of a `429` a status marker still counts as its context.
const STATUS_WINDOW: usize = 32;

/// What the quota probes and each CLI's credential check read in the text a
/// CLI printed.
pub trait CliTextExt {
    /// Whether a probe's output says the account is over its request limit.
    ///
    /// Deliberately narrow. `/usage` legitimately talks about rate limits — the
    /// credentials it reads carry a `rateLimitTier`, and the reply is about nothing
    /// but windows — so matching the bare digits `429` anywhere would back an account
    /// off on a path, a pid or a token count that happened to contain them. A `429`
    /// counts only as a bounded token sitting beside a status marker; the RFC 6585
    /// reason phrase "too many requests" counts on its own, since `/usage` never
    /// prints it.
    ///
    /// Public because each CLI's credential check (`accounts::login`) asks the
    /// same question of its own probe's output, and for the same reason: an account
    /// that is over its limit is a *working* account.
    fn is_rate_limited(&self) -> bool;

    /// Whether this text contains `code` as a standalone HTTP status code:
    /// bounded by non-digits, so a longer number cannot match. With `near`, the
    /// code also has to sit within that many bytes of one of the given markers —
    /// the narrow rule for `429`, where a coincidental number in prose must not
    /// back an account off, and the plain rule for `401`/`403`, where the status
    /// is evidence by itself.
    ///
    /// Call it on text that is already lowercased: it lowercases nothing, and
    /// the markers are matched as they are written, case-sensitively.
    fn mentions_status(&self, code: &str, near: Option<(&[&str], usize)>) -> bool;
}

impl CliTextExt for str {
    fn is_rate_limited(&self) -> bool {
        let text = self;
        let lower = text.to_ascii_lowercase();
        lower.contains("too many requests") || lower.mentions_status("429", Some((&STATUS_MARKERS, STATUS_WINDOW)))
    }

    fn mentions_status(&self, code: &str, near: Option<(&[&str], usize)>) -> bool {
        let lower = self;
        let bytes = lower.as_bytes();
        let mut from = 0;
        while let Some(rel) = lower[from..].find(code) {
            let start = from + rel;
            let end = start + code.len();
            let bounded = (start == 0 || !bytes[start - 1].is_ascii_digit()) && (end == bytes.len() || !bytes[end].is_ascii_digit());
            if bounded {
                match near {
                    None => return true,
                    Some((markers, window)) => {
                        let ctx_start = start.saturating_sub(window);
                        let ctx_end = (end + window).min(bytes.len());
                        // Slicing on bytes may cut a multi-byte char at the window edge;
                        // `from_utf8_lossy` tolerates it and the markers are all ASCII.
                        let context = String::from_utf8_lossy(&bytes[ctx_start..ctx_end]);
                        if markers.iter().any(|marker| context.contains(marker)) {
                            return true;
                        }
                    }
                }
            }
            from = end;
        }
        false
    }
}

/// What is known of one login right now.
#[derive(Debug, Clone, Default)]
pub struct UsageReading {
    /// The windows, each stamped with when it was read.
    pub windows: Vec<QuotaWindow>,
    /// When the newest of them was read.
    pub updated_at: Option<String>,
    /// Where the newest of them came from.
    pub source: Option<QuotaReadingSource>,
    /// The fallback probe's last verdict, when it failed.
    pub error: Option<QuotaProbeError>,
}

impl UsageReading {
    pub(super) fn from_shared(shared: &readings::SharedReading, now_ms: i64) -> Self {
        let active = shared.active_windows(now_ms);
        // Prefer the newest active window's instant/source; when all stored
        // windows have passed their reset instant, keep the last reading's
        // timestamp so the UI knows this login is idle (rather than warming up)
        // while presenting zero active windows.
        let newest = active.iter().copied().max_by_key(|w| w.read_at_ms).or_else(|| shared.newest());
        UsageReading {
            windows: active.into_iter().map(readings::StoredWindow::to_window).collect(),
            updated_at: newest.map(|w| crate::rest::iso_ms(w.read_at_ms)),
            source: newest.map(|w| w.source),
            error: shared.probe_error,
        }
    }
}
