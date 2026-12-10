//! Subscription quota: the Claude plan and live window usage, plus Codex's own
//! rolling windows.
//!
//! ## Claude: sessions first, the probe as a fallback
//!
//! A Claude login's windows come from two places, described in full in
//! [`readings`]:
//!
//! * **the sessions themselves** — every `rate_limit_event` claude writes carries
//!   `unifiedWindows`, and the session's driver files it under the login it runs
//!   on ([`QuotaCache::ingest_session`]);
//! * **`claude -p /usage`**, only when a login's newest window is older than
//!   [`readings::DEFAULT_FALLBACK_AFTER`] (`DROPPEN_USAGE_FALLBACK_MS`) and no probe of
//!   it failed in the last half hour — from a background ticker
//!   ([`spawn_fallback_ticker`]) and from `GET /api/stats/quota`.
//!
//! Readings live in one file per login that every instance on the machine reads,
//! and only one process machine-wide may probe a login at a time. Both rules
//! exist because an account's usage login has a rotating refresh token: two
//! instances probing on their own schedules could refresh it twice, and the
//! second refresh revokes the login.
//!
//! Three rules hold:
//!
//! * a failed probe is remembered, **failures included** — a broken or hanging
//!   CLI costs one probe per backoff, not one per request;
//! * probes are serialized, so N accounts never fire N CLI startups at once;
//! * a request waits at most [`COLLECT_BUDGET`] for cold probes and then answers
//!   with whatever is on file. The probes carry on; the next poll picks them up.
//!
//! ## The poll budget
//!
//! Rate limiting is keyed by *account*, not by client, so a panel that polls
//! eagerly spends the same 429 the user's real work needs. A login is probed at
//! most once per fallback threshold — four times an hour at the default, machine
//! wide — and not at all while a session is reading it for free. A 429 takes it
//! down to two probes an hour ([`RATE_LIMIT_BACKOFF`]), as does any other failure
//! ([`readings::PROBE_FAILURE_BACKOFF`]).
//!
//! Codex's windows are read of a different CLI over a different protocol, so
//! they live in `droppen_provider_codex::quota`, with a reading reused for [`USAGE_TTL`], probes
//! serialized and requests bounded by [`COLLECT_BUDGET`]. Scraping a session
//! file on every request instead would report a three-day-old percentage as the
//! current one.

mod codex;
pub mod readings;
pub mod routes;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::{BoxFuture, FutureExt, Shared};
use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use crate::login::{LocalPlan, Logins};
use crate::store::{Account, AccountKind, AccountProvider};
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_instance::paths::Paths;
use droppen_base::time::now_ms;

pub use codex::CodexQuotaCache;
pub use readings::{QuotaReadingSource, UsageLogin};
pub use routes::QuotaState;

/// How long a Codex reading — successful or not — is reused. Claude readings
/// follow [`readings`] instead.
pub const USAGE_TTL: Duration = Duration::from_secs(180);
/// How long a single `/api/stats/quota` call may wait for cold probes.
pub const COLLECT_BUDGET: Duration = Duration::from_secs(3);
/// How long an account that answered a probe with a 429 is left alone.
///
/// The floor of a deliberately crude AIMD: back off hard on the one signal that
/// says the account is over its limit, and return to the ordinary cadence the
/// moment a probe comes back clean. There is no ramp in between because there is nothing
/// to ramp — the panel has exactly one request to make, and making it less often
/// is the only lever. Half an hour is long enough to outlast a typical window
/// reset and short enough that a user who fixes the problem is not left staring
/// at a stale panel.
pub const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(30 * 60);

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
/// `not_logged_in` is a verdict — the CLI ran and reported nothing — while
/// `probe_failed` only says the reading did not happen, so the UI must not send
/// the user back through `claude auth login` for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum QuotaProbeError {
    /// The CLI ran and reported no windows.
    NotLoggedIn,
    /// The reading did not happen.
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


// --------------------------------------------------------------------- caching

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
    fn from_shared(shared: &readings::SharedReading, now_ms: i64) -> Self {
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

/// A probe that is already running; awaiting it is free.
type Pending = Shared<BoxFuture<'static, ()>>;

impl Account {
    /// Whether the fallback probe may run for this account at all: Claude OAuth
    /// / local accounts and Antigravity native-login / local accounts that opted
    /// in. Codex never uses file-backed per-account probes (its local quota
    /// lives strictly in memory in [`CodexQuotaCache`]).
    fn probeable(&self) -> bool {
        if !self.usage_enabled {
            return false;
        }
        match self.provider {
            AccountProvider::Claude => matches!(self.kind, AccountKind::OauthToken | AccountKind::Local),
            AccountProvider::Agy => matches!(self.kind, AccountKind::NativeLogin | AccountKind::Local),
            AccountProvider::Codex => false,
        }
    }
}

/// Every login the fallback probe looks after: each probeable stored account
/// (including `kind == Local` rows for Claude and Antigravity).
fn probe_logins(accounts: &[Account]) -> Vec<(UsageLogin, AccountProvider, AccountKind)> {
    accounts
        .iter()
        .filter(|a| a.probeable())
        .map(|a| (UsageLogin::Account(a.id.clone()), a.provider, a.kind))
        .collect()
}

/// `DROPPEN_USAGE_FALLBACK_MS`, or [`readings::DEFAULT_FALLBACK_AFTER`].
fn fallback_after_from_env() -> Duration {
    droppen_base::env::var("DROPPEN_USAGE_FALLBACK_MS")
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(readings::DEFAULT_FALLBACK_AFTER)
}

/// Claude readings per login — a view over the shared files, plus the session
/// readings not yet written to them — and the fallback probe.
pub struct QuotaCache {
    paths: Arc<Paths>,
    /// The CLIs' logins. Claude's probes the readings per login and reads the
    /// local plan; Codex's reading has a cache of its own (`codex`), which is
    /// handed Codex's login when this one is made.
    logins: Logins,
    /// The fallback probe running for each login, if any.
    in_flight: Mutex<HashMap<UsageLogin, Pending>>,
    /// Codex's own reading, which is asked of a different CLI over a different
    /// protocol but obeys the same three rules and shares this module's budget.
    codex: Arc<CodexQuotaCache>,
    /// Each probe costs seconds of CLI startup, so N accounts must not fire N of
    /// them at once: every probe queues behind the previous one.
    queue: Arc<tokio::sync::Mutex<()>>,
    /// Session readings held between writes of each login's file.
    ///
    /// Also the lock every write of a session reading is made under, so a view
    /// never sees a reading that has left memory and not yet reached the file.
    throttles: Mutex<HashMap<UsageLogin, readings::Throttle>>,
    /// How old a login's newest window may get before it is probed.
    fallback_after: Duration,
}

impl QuotaCache {
    /// An empty cache for one server instance: Claude's login probes the
    /// readings per login, and Codex's fills Codex's own cache.
    pub fn new(paths: Arc<Paths>, logins: Logins) -> Self {
        Self {
            codex: Arc::new(CodexQuotaCache::new(ProbeRoots::of(&paths), logins.codex.clone())),
            paths,
            logins,
            in_flight: Mutex::new(HashMap::new()),
            queue: Arc::new(tokio::sync::Mutex::new(())),
            throttles: Mutex::new(HashMap::new()),
            fallback_after: fallback_after_from_env(),
        }
    }

    /// The shared file with this instance's unwritten session readings on top.
    fn shared(&self, login: &UsageLogin) -> readings::SharedReading {
        let Some(path) = login.reading_file(&self.paths) else {
            return readings::SharedReading::default();
        };
        let mut shared = readings::load(&path);
        let throttles = self.throttles.lock().expect("quota throttles poisoned");
        if let Some(throttle) = throttles.get(login) {
            let pending = throttle.pending();
            shared.merge_session_stored(pending);
            if throttle.heals_not_logged_in() || matches!(*login, UsageLogin::Local | UsageLogin::AgyLocal) {
                shared.heal_not_logged_in_if_newer(pending);
            }
        }
        shared
    }

    /// What is known of a login right now; never spawns anything, never waits.
    pub fn cached(&self, login: &UsageLogin) -> UsageReading {
        UsageReading::from_shared(&self.shared(login), now_ms())
    }

    /// Whether `login` has an unhealed [`QuotaProbeError::NotLoggedIn`] verdict
    /// (no newer session or probe window supersedes it).
    pub fn is_unhealed_not_logged_in(&self, login: &UsageLogin) -> bool {
        self.shared(login).is_unhealed_not_logged_in()
    }

    /// Forget any remembered fallback-probe failure for `login` (for instance
    /// after `verify_usage_login` confirms a live login), keeping any stored
    /// windows intact.
    pub fn clear_probe_error(&self, login: &UsageLogin) {
        let Some(path) = login.reading_file(&self.paths) else { return };
        if !path.exists() {
            return;
        }
        if let Err(error) = readings::update(&path, |shared| shared.clear_probe_error()) {
            tracing::warn!(login = ?login, %error, "quota: cannot clear a probe error");
        }
    }

    // ------------------------------------------------------ session readings

    /// File the windows of one session's `rate_limit_event` under the login the
    /// session runs on.
    ///
    /// Visible to [`QuotaCache::cached`] at once; written to the shared file at
    /// most once per [`readings::SESSION_FLUSH_EVERY`] per login, the newest
    /// reading winning. Called from a session's driver, so it never waits on
    /// anything but a short file write.
    pub fn ingest_session(self: &Arc<Self>, login: UsageLogin, windows: Vec<QuotaWindow>) {
        let heal = matches!(login, UsageLogin::Local | UsageLogin::AgyLocal);
        self.ingest_session_at(login, heal, windows, now_ms(), Instant::now());
    }

    /// [`Self::ingest_session`] with the account's [`AccountKind`]: a
    /// [`AccountKind::Local`] account heals a remembered
    /// [`QuotaProbeError::NotLoggedIn`] verdict when a newer session reading
    /// proves the machine's own login works again.
    pub fn ingest_session_for_kind(self: &Arc<Self>, login: UsageLogin, kind: AccountKind, windows: Vec<QuotaWindow>) {
        let heal = kind == AccountKind::Local || matches!(login, UsageLogin::Local | UsageLogin::AgyLocal);
        self.ingest_session_at(login, heal, windows, now_ms(), Instant::now());
    }

    fn ingest_session_at(self: &Arc<Self>, login: UsageLogin, heal: bool, windows: Vec<QuotaWindow>, at_ms: i64, now: Instant) {
        if windows.is_empty() {
            return;
        }
        let Some(path) = login.reading_file(&self.paths) else { return };
        let stored = windows
            .into_iter()
            .map(|w| readings::StoredWindow::new(w, at_ms, QuotaReadingSource::Session))
            .collect();
        let (offer, heal_flag) = {
            let mut throttles = self.throttles.lock().expect("quota throttles poisoned");
            let throttle = throttles.entry(login.clone()).or_default();
            throttle.note_heal(heal);
            let heal_flag = throttle.heals_not_logged_in();
            (throttle.offer(now, stored), heal_flag)
        };
        match offer {
            readings::Offer::Write(windows) => Self::write_session(&path, &login, heal_flag, &windows),
            readings::Offer::Hold(Some(after)) => self.schedule_flush(login, after),
            readings::Offer::Hold(None) => {}
        }
    }

    /// Merge session windows into a login's file. A failure is logged and the
    /// windows are gone: the next event, seconds away, carries newer ones.
    fn write_session(path: &Path, login: &UsageLogin, heal: bool, windows: &[readings::StoredWindow]) {
        if let Err(error) = readings::update(path, |shared| {
            shared.merge_session_stored(windows);
            if heal || matches!(*login, UsageLogin::Local | UsageLogin::AgyLocal) {
                shared.heal_not_logged_in_if_newer(windows);
            }
        }) {
            tracing::warn!(login = ?login, %error, "quota: cannot write a session reading");
        }
    }

    /// Write what is held for a login once its interval is up.
    ///
    /// Without a runtime — a synchronous test — nothing is scheduled, and the
    /// reading waits for the next write or the ticker's sweep.
    fn schedule_flush(self: &Arc<Self>, login: UsageLogin, after: Duration) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let cache = self.clone();
        runtime.spawn(async move {
            tokio::time::sleep(after).await;
            if let Err(error) = tokio::task::spawn_blocking(move || cache.flush(&login, true)).await {
                tracing::warn!(%error, "quota: scheduled cache flush task failed");
            }
        });
    }

    /// Write what is held for one login: always when `force`, otherwise only
    /// once its interval is up.
    fn flush(&self, login: &UsageLogin, force: bool) {
        let Some(path) = login.reading_file(&self.paths) else { return };
        let (held, heal) = {
            let mut throttles = self.throttles.lock().expect("quota throttles poisoned");
            let Some(throttle) = throttles.get_mut(login) else { return };
            let now = Instant::now();
            let held = if force { throttle.take(now) } else { throttle.due(now) };
            (held, throttle.heals_not_logged_in())
        };
        if let Some(windows) = held {
            Self::write_session(&path, login, heal, &windows);
        }
    }

    /// Write every login's held readings whose interval is up — the ticker's
    /// safety net under the scheduled flushes.
    fn flush_due(&self) {
        let logins: Vec<UsageLogin> = self.throttles.lock().expect("quota throttles poisoned").keys().cloned().collect();
        for login in logins {
            self.flush(&login, false);
        }
    }

    // --------------------------------------------------------- the fallback

    /// Whether this login's newest reading is old enough, and its last probe
    /// long enough ago, for the fallback probe to run.
    fn fallback_due(&self, login: &UsageLogin) -> bool {
        self.shared(login).fallback(now_ms(), self.fallback_after) == readings::Fallback::Due
    }

    /// Start the fallback probe for one login when it is due, and return the run
    /// in flight so a caller can wait for it — or not.
    pub fn fallback(self: &Arc<Self>, login: &UsageLogin) -> Option<Pending> {
        let provider = match login {
            UsageLogin::AgyLocal => AccountProvider::Agy,
            _ => AccountProvider::Claude,
        };
        self.fallback_for(login, provider)
    }

    /// Start the fallback probe for one login of `provider` when it is due.
    pub fn fallback_for(self: &Arc<Self>, login: &UsageLogin, provider: AccountProvider) -> Option<Pending> {
        let default_kind = match (login, provider) {
            (UsageLogin::Local | UsageLogin::AgyLocal, _) => AccountKind::Local,
            (UsageLogin::Account(_), AccountProvider::Agy) => AccountKind::NativeLogin,
            (UsageLogin::Account(_), AccountProvider::Claude) => AccountKind::OauthToken,
            (UsageLogin::Account(_), AccountProvider::Codex) => AccountKind::Env,
        };
        self.fallback_for_kind(login, provider, default_kind)
    }

    /// Start the fallback probe for one login of `provider` and `kind` when it
    /// is due.
    pub fn fallback_for_kind(self: &Arc<Self>, login: &UsageLogin, provider: AccountProvider, kind: AccountKind) -> Option<Pending> {
        let target = login.probe_target_for_kind(&self.paths, provider, kind)?;
        let mut in_flight = self.in_flight.lock().expect("quota in-flight poisoned");
        if let Some(running) = in_flight.get(login) {
            return Some(running.clone());
        }
        if !self.fallback_due(login) {
            return None;
        }

        let cache = self.clone();
        let key = login.clone();
        let pending: Pending = async move {
            struct InFlightGuard {
                cache: Arc<QuotaCache>,
                key: UsageLogin,
            }
            impl Drop for InFlightGuard {
                fn drop(&mut self) {
                    self.cache
                        .in_flight
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&self.key);
                }
            }
            let _guard = InFlightGuard {
                cache: cache.clone(),
                key: key.clone(),
            };
            // Serialized: one CLI startup at a time across every login.
            let _turn = cache.queue.clone().lock_owned().await;
            cache.probe(&key, &target).await;
        }
        .boxed()
        .shared();

        // Drive it even if nobody awaits: a caller that gave up on the budget
        // still wants the reading ready for the next poll.
        tokio::spawn(pending.clone());
        in_flight.insert(login.clone(), pending.clone());
        Some(pending)
    }

    /// Record a freshly probed reading immediately (e.g. right after verifying
    /// an AGY login) so the quota panel and rotation ranking see it without
    /// waiting for the next background sweep.
    pub fn record_probe(&self, login: &UsageLogin, probe: UsageProbe) {
        let Some(path) = login.reading_file(&self.paths) else { return };
        if let Err(error) = readings::update(&path, |shared| shared.record_probe(probe, now_ms())) {
            tracing::warn!(login = ?login, %error, "quota: cannot record a probe");
        }
    }

    /// Probe one login, if no other process on this machine is probing it.
    async fn probe(&self, login: &UsageLogin, target: &readings::ProbeTarget) {
        // Held for the whole probe: this is what stops two processes refreshing
        // one usage login's token.
        let lock_path = target.lock.clone();
        let _lock = match tokio::task::spawn_blocking(move || readings::ProbeLock::try_acquire(&lock_path)).await {
            Ok(Ok(Some(lock))) => lock,
            Ok(Ok(None)) => {
                tracing::debug!(login = ?login, "quota: another process is probing this login; its reading lands in the shared file");
                return;
            }
            Ok(Err(error)) => {
                tracing::warn!(login = ?login, lock = %target.lock.display(), %error, "quota: cannot take the probe lock; not probing");
                return;
            }
            Err(_) => return,
        };
        // Asked again under the lock: another instance may have finished a probe
        // between this one being decided and the lock being free.
        if !self.fallback_due(login) {
            return;
        }
        let roots = ProbeRoots::of(&self.paths);
        let Some(run) = self.logins.of(target.provider).probe(&roots, target.config_dir.as_deref()) else {
            tracing::debug!(login = ?login, provider = target.provider.label(), "login offers no usage probe, so this login's readings are not refreshed");
            return;
        };
        // Stamp the probe with its start instant so any session window that
        // lands while the 1.5–20 s probe is in flight (`read_at_ms >= started_at`)
        // survives the snapshot replacement and wins over the probe's older
        // values.
        let started_at = now_ms();
        let probe = run.await;
        if probe.rate_limited {
            tracing::warn!(
                login = ?login,
                minutes = RATE_LIMIT_BACKOFF.as_secs() / 60,
                "a /usage probe came back rate-limited; backing this login off"
            );
        }
        let reading_file = target.reading_file.clone();
        let login_copy = login.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || {
            if let Err(error) = readings::update(&reading_file, |shared| shared.record_probe(probe, started_at)) {
                tracing::warn!(login = ?login_copy, %error, "quota: cannot record a probe");
            }
        })
        .await
        {
            tracing::warn!(%error, "quota: record_probe blocking task failed");
        }
    }

    /// Give every login the fallback probe is due for its probe, without
    /// waiting for any of them.
    pub async fn sweep(self: &Arc<Self>, store: &crate::store::AccountsStore) {
        let cache = self.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || cache.flush_due()).await {
            tracing::warn!(%error, "quota: sweep cache flush task failed");
        }
        for (login, provider, kind) in probe_logins(&store.list().await) {
            let _ = self.fallback_for_kind(&login, provider, kind);
        }
    }

    /// Wait for cold probes, but never longer than [`COLLECT_BUDGET`].
    ///
    /// A cold panel must not hold the request open for as long as the probes
    /// take: wait briefly, then answer with whatever is cached.
    async fn within_budget(pending: Vec<Pending>) {
        if pending.is_empty() {
            return;
        }
        let all = futures_util::future::join_all(pending);
        let _ = tokio::time::timeout(COLLECT_BUDGET, all).await;
    }

    // ------------------------------------------------------------ the panel

    /// Every account's reading, probed or not; reads only.
    ///
    /// Windows are shown for any account a session has run under — a reading a
    /// session made is as true of an account whose probe is off as of one whose
    /// probe is on. Only the probe's verdict is confined to the accounts it runs
    /// for: an account it does not look after has no verdict to report, even one
    /// left on file from before its probe was switched off.
    fn account_quotas(&self, accounts: &[Account], codex_quota: Option<&CodexQuota>, claude_local_plan: &LocalPlan) -> Vec<AccountQuota> {
        accounts
            .iter()
            .map(|account| {
                // Codex local quota stays strictly in memory (`CodexQuotaCache`)
                // and never touches `<data>/accounts/<id>/usage.json`.
                if account.provider == AccountProvider::Codex && account.kind == AccountKind::Local {
                    return AccountQuota {
                        id: account.id.clone(),
                        label: account.label.clone(),
                        kind: account.kind,
                        provider: account.provider,
                        email: account.email.clone(),
                        usage_enabled: account.usage_enabled,
                        windows: codex_quota.map(|q| q.windows.clone()).unwrap_or_default(),
                        updated_at: Nullable(codex_quota.and_then(|q| q.updated_at.0.clone())),
                        source: Optional(None),
                        error: Optional(None),
                        plan: Optional(codex_quota.and_then(|q| q.plan.0.clone())),
                        tier: Optional(None),
                        blocked: Optional(codex_quota.and_then(|q| q.blocked.0)),
                    };
                }
                let reading = self.cached(&UsageLogin::Account(account.id.clone()));
                let is_claude_local = account.provider == AccountProvider::Claude && account.kind == AccountKind::Local;
                AccountQuota {
                    id: account.id.clone(),
                    label: account.label.clone(),
                    kind: account.kind,
                    provider: account.provider,
                    email: account.email.clone(),
                    usage_enabled: account.usage_enabled,
                    windows: reading.windows,
                    updated_at: Nullable(reading.updated_at),
                    source: Optional(reading.source),
                    error: Optional(reading.error.filter(|_| account.probeable())),
                    plan: Optional(is_claude_local.then(|| claude_local_plan.plan.clone()).flatten()),
                    tier: Optional(is_claude_local.then(|| claude_local_plan.tier.clone()).flatten()),
                    blocked: Optional(None),
                }
            })
            .collect()
    }

    /// Transitional mirror for `Quota.agy`: derived from the stored AGY `Local`
    /// account when present, falling back to any legacy `local-agy-usage.json`.
    fn agy_quota(&self, accounts: &[Account]) -> Option<AgyQuota> {
        let login = accounts
            .iter()
            .find(|a| a.provider == AccountProvider::Agy && a.kind == AccountKind::Local)
            .map(|a| UsageLogin::Account(a.id.clone()))
            .unwrap_or(UsageLogin::AgyLocal);
        let reading = self.cached(&login);
        if reading.windows.is_empty() {
            return None;
        }
        Some(AgyQuota {
            updated_at: Nullable(reading.updated_at),
            source: Optional(reading.source),
            windows: reading.windows,
        })
    }

    /// The whole panel: every stored account plus transitional top-level
    /// mirrors (`claude`, `codex`, `agy`).
    pub async fn collect(self: &Arc<Self>, store: &crate::store::AccountsStore) -> Quota {
        let accounts = store.list().await;
        let mut pending: Vec<Pending> = probe_logins(&accounts)
            .iter()
            .filter_map(|(login, provider, kind)| self.fallback_for_kind(login, *provider, *kind))
            .collect();
        pending.extend(self.codex.refresh());
        Self::within_budget(pending).await;

        let has_claude_local = accounts
            .iter()
            .any(|a| a.provider == AccountProvider::Claude && a.kind == AccountKind::Local);
        let local_plan = if has_claude_local {
            match self.logins.claude.local_plan(&self.paths) {
                Some(read) => read.await,
                None => LocalPlan::default(),
            }
        } else {
            LocalPlan::default()
        };
        let codex_cached = self.codex.cached();
        let codex_for_accounts = codex_cached.clone();
        let cache = self.clone();
        let (claude, agy, account_quotas) = tokio::task::spawn_blocking(move || {
            let claude_local = accounts
                .iter()
                .find(|a| a.provider == AccountProvider::Claude && a.kind == AccountKind::Local);
            let claude = claude_local.and_then(|acc| {
                let reading = cache.cached(&UsageLogin::Account(acc.id.clone()));
                if local_plan.plan.is_none() && reading.windows.is_empty() {
                    None
                } else {
                    Some(ClaudeQuota {
                        plan: Nullable(local_plan.plan.clone()),
                        tier: Nullable(local_plan.tier.clone()),
                        updated_at: Nullable(reading.updated_at),
                        source: Optional(reading.source),
                        windows: reading.windows,
                    })
                }
            });
            let agy = cache.agy_quota(&accounts);
            let account_quotas = cache.account_quotas(&accounts, codex_for_accounts.as_ref(), &local_plan);
            (claude, agy, account_quotas)
        })
        .await
        .unwrap_or_default();

        Quota {
            claude: Nullable(claude),
            codex: Nullable(codex_cached),
            agy: Nullable(agy),
            accounts: account_quotas,
        }
    }
}

/// How often the fallback ticker looks for logins nothing has read lately.
pub const FALLBACK_TICK: Duration = Duration::from_secs(60);

/// Probe, every [`FALLBACK_TICK`], the logins no session has read lately.
///
/// Only the instance that owns its lock may start this — it spawns CLIs — which
/// is why `app` calls it from inside the lock-gated block. The first
/// sweep waits one tick, so a boot is not also a burst of probes.
pub fn spawn_fallback_ticker(quota: Arc<QuotaCache>, store: Arc<crate::store::AccountsStore>, cancel: tokio_util::sync::CancellationToken) {
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + FALLBACK_TICK, FALLBACK_TICK);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticks.tick() => quota.sweep(&store).await,
            }
        }
        tracing::debug!("quota fallback ticker stopped");
    });
}

#[cfg(test)]
mod tests;
