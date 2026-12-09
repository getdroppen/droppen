//! Moving a claude session off an account that hit a limit.
//!
//! Phase 2 of automatic account rotation. Phase 1 ([`super::limits`],
//! [`super::rest`]) reads what the CLI said and writes down who is resting
//! until when. This module is what acts on it: when a session's own turn ends
//! in a limit, which account it goes to next, what it is told when it gets
//! there, and what the person who owns it is told.
//!
//! Everything that decides is pure — accounts, rests and readings in, an order
//! or a sentence out — so the rules can be pinned without a CLI running out of
//! quota. [`RotationLog`] is the one piece with a database behind it: the latest
//! decisions per session, which `SessionDetail.rotation` reports.
//!
//! # The pool
//!
//! [`super::store::Account::rotation`]. A Claude OAuth account is in it unless
//! somebody takes it out; an env account and every codex account are out unless
//! somebody puts them in. A session only ever moves *from* an account in the
//! pool *to* another one in it: an env block is usually a different vendor
//! behind a gateway, with model names of its own, and moving a conversation
//! across that line is not something to do on a person's behalf. Codex
//! sessions and sessions on the machine's own login never move in this phase at
//! all.
//!
//! # The switch itself
//!
//! Not here: `provider` owns the process. What this module hands it is a
//! [`Plan`] and the words — the continuation prompt the new account's process is
//! given ([`continuation_prompt`]) and the notification ([`notice`]).
//!
//! # Ahead of the limit
//!
//! Waiting for the refusal costs the turn it lands in, and a whole-account limit
//! takes claude's background subagents with it. The live readings say when an
//! account is about to run out, so a session can also be moved *before* that,
//! at a quiet point — a turn just ended, nothing running in the background —
//! where a `--resume` under another account loses nothing. [`plan_ahead`] is
//! that decision: a relevant window of the session's own account at or past
//! `DROPPEN_ROTATE_AHEAD_PERCENT` ([`ahead_threshold`]) on a fresh reading, and an
//! account to go to whose every relevant window is known to be well under it.
//! No continuation prompt: nothing failed, so there is nothing to carry on.

use std::cmp::Ordering;
use std::sync::Arc;

use chrono::{DateTime, Datelike, TimeZone};
use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use super::limits::SCOPE_ALL;
use super::quota::readings::UsageLogin;
use super::quota::{QuotaCache, QuotaWindow};
use super::rest::iso_ms;
use super::login::{Login, Logins};
use super::store::{Account, AccountProvider, AccountsStore};
use droppen_instance::db::Db;
use droppen_http::openapi_ext::Nullable;
use droppen_sessions::account::{AccountRef, LimitClass, RotationOutcome, RotationTrigger, SessionRotation};

/// At most this many automatic switches for one message and the continuations
/// that follow it. Three accounts refusing in a row is not bad luck.
pub const ROTATION_CAP: u8 = 3;
/// How recent a quota reading must be to rank an account by it.
pub const FRESH_READING_MS: i64 = 30 * 60 * 1000;
/// A window this full is spent, whatever the rounding says.
pub const EXHAUSTED_PERCENT: f64 = 98.0;
/// How many decisions the log keeps per session; the oldest go first.
pub const LOG_PER_SESSION: i64 = 20;
/// `DROPPEN_ROTATE_AHEAD_PERCENT` when nobody set it.
pub const AHEAD_DEFAULT_PERCENT: f64 = 95.0;
/// How far under the threshold every relevant window of an account must be for
/// a session to be moved onto it ahead of a limit. Without the gap, an account
/// a hair under the line would take the session and hand it straight on.
pub const AHEAD_HYSTERESIS: f64 = 10.0;
/// How recent the reading of a session's own window must be to act ahead of it.
pub const AHEAD_FRESH_MS: i64 = 15 * 60 * 1000;
/// At most one move ahead of a limit per session in this long.
pub const AHEAD_EVERY_MS: i64 = 30 * 60 * 1000;
/// A binding somebody changed by hand this recently is theirs: nothing moves
/// the session ahead of a limit until it has stood this long.
pub const HAND_BINDING_GRACE_MS: i64 = 30 * 60 * 1000;

/// The model families a limit can be scoped to, as [`super::limits`] names them.
/// Which family a model is, is its CLI's to say ([`Login::model_family`]).
pub const FAMILIES: [&str; 6] = ["fable", "opus", "sonnet", "haiku", "gemini", "3p"];

// ------------------------------------------------------------ the rules

/// Whether a limit of this class moves a session at all.
///
/// The five-hour window, a weekly one, credit and a refused credential all
/// last long enough that waiting on the same account is waiting for nothing.
/// A request-rate limit lifts in about a minute, and an unclassified one may
/// not be a limit at all, so neither is worth a respawn.
pub fn rotates_on(class: LimitClass) -> bool {
    matches!(class, LimitClass::Session | LimitClass::Weekly | LimitClass::Credit | LimitClass::Auth)
}

/// Whether a limit that ended a session's own turn moves the session.
///
/// `from` is the account the process was billing, when it names one this store
/// still holds: a session on the machine's own login is `None`, and never
/// moves. It has to be in the pool — unless `rebound`: somebody has already
/// bound the session to another account by hand, and the move is theirs —
/// and its CLI's sessions have to move at all ([`Login::rotates`]).
pub fn triggers(logins: &Logins, class: LimitClass, from: Option<&Account>, rebound: bool) -> bool {
    rotates_on(class) && from.is_some_and(|account| logins.of(account.provider).rotates() && (account.rotation || rebound))
}

/// Whether a rest of `scope` stops an account taking a session whose model is
/// of `family`: a whole-account rest always does, a family's only its own.
///
/// A session whose family is unknown — a model this module cannot place, or
/// none named at all — is kept off every family's rest as well: the model it
/// ends up running may well be the one that is resting, and a wasted respawn
/// onto a spent account costs more than passing over one that was fine.
pub fn rest_covers(scope: &str, family: Option<&str>) -> bool {
    scope == SCOPE_ALL || family.is_none_or(|family| family == scope)
}

/// When a switch may happen, relative to claude's background work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// At once. The limit covers every model, so the background work is
    /// billing the same exhausted credential and has nothing to finish.
    Now,
    /// Once claude's background tasks are done, within the ceiling every
    /// parked restart has. The limit is one model family's, and a subagent on
    /// another family can still finish what it is doing.
    ForBackground,
}

/// The wait a limit of `scope` allows.
pub fn wait_policy(scope: &str) -> Wait {
    if scope == SCOPE_ALL {
        Wait::Now
    } else {
        Wait::ForBackground
    }
}

/// What to do about a limit that triggers a rotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Move to this account.
    Switch(String),
    /// Nothing in the pool can take the session.
    NoCandidate,
    /// This message has already been moved [`ROTATION_CAP`] times.
    CapReached,
}

/// Where a session on `from` goes, all rules at once.
///
/// The cap first. Then a binding somebody set by hand while the process was
/// still running on `from`: that account, unless it is resting under a scope
/// that covers `family` too — then the ordinary choice, as if nobody had. Then
/// [`candidates`].
pub fn choose(pool: &[PoolAccount], from: &str, bound: Option<&str>, family: Option<&str>, switches_so_far: u8, now_ms: i64) -> Plan {
    if switches_so_far >= ROTATION_CAP {
        return Plan::CapReached;
    }
    if let Some(bound) = bound.filter(|bound| *bound != from) {
        let free = pool
            .iter()
            .find(|account| account.id == bound)
            .is_some_and(|account| !account.resting.iter().any(|scope| rest_covers(scope, family)));
        if free {
            return Plan::Switch(bound.to_string());
        }
    }
    plan(switches_so_far, &candidates(pool, from, family, now_ms))
}

/// The plan for a limit, given how many switches the failed message's chain has
/// already had and the candidates in order.
pub fn plan(switches_so_far: u8, candidates: &[String]) -> Plan {
    if switches_so_far >= ROTATION_CAP {
        return Plan::CapReached;
    }
    match candidates.first() {
        Some(id) => Plan::Switch(id.clone()),
        None => Plan::NoCandidate,
    }
}

// ------------------------------------------------------------ choosing

/// One account as the choice sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct PoolAccount {
    /// The account's uuid.
    pub id: String,
    /// Its display name.
    pub label: String,
    /// Whether it is in the rotation pool.
    pub in_pool: bool,
    /// The scopes of its active rests.
    pub resting: Vec<String>,
    /// Its latest quota reading, window by window.
    pub windows: Vec<Window>,
}

/// One quota window, with the two instants the choice needs as numbers.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    /// `5h`, `weekly`, `weekly (Fable)`…
    pub label: String,
    /// 0–100.
    pub used_percent: f64,
    /// When the window resets, epoch milliseconds.
    pub resets_at_ms: Option<i64>,
    /// When it was read, epoch milliseconds.
    pub read_at_ms: Option<i64>,
}

impl Window {
    /// A panel window, its ISO-8601 instants read back into numbers.
    pub fn from_quota(window: &QuotaWindow) -> Window {
        let millis = |iso: Option<&String>| {
            iso.and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                .map(|at| at.timestamp_millis())
        };
        Window {
            label: window.label.clone(),
            used_percent: window.used_percent,
            resets_at_ms: millis(window.resets_at.0.as_ref()),
            read_at_ms: millis(window.updated_at.0.as_ref()),
        }
    }
}

/// The weekly window of one family, as [`super::quota::readings`] labels it.
fn family_window(family: &str) -> Option<&'static str> {
    match family {
        "fable" => Some("weekly (Fable)"),
        "opus" => Some("weekly (Opus)"),
        "sonnet" => Some("weekly (Sonnet only)"),
        "haiku" => Some("weekly (Haiku)"),
        "gemini" => Some("weekly (Gemini)"),
        "3p" => Some("weekly (Claude & GPT)"),
        _ => None,
    }
}

/// The 5-hour window of one family, when a CLI groups 5-hour limits by family
/// (Antigravity's Gemini vs Claude/GPT quota pools).
fn family_5h_window(family: &str) -> Option<&'static str> {
    match family {
        "gemini" => Some("5h (Gemini)"),
        "3p" => Some("5h (Claude & GPT)"),
        _ => None,
    }
}

/// Whether a window of this label speaks for a session of `family`: `5h` and
/// `weekly` always, a family's own windows for that family's sessions (and
/// AGY's grouped windows when `family` is unknown, so a model-less start checks
/// all reported AGY pools conservatively).
pub fn relevant(label: &str, family: Option<&str>) -> bool {
    label == "5h"
        || label == "weekly"
        || family.and_then(family_window) == Some(label)
        || family.and_then(family_5h_window) == Some(label)
        || (family.is_none()
            && matches!(
                label,
                "5h (Gemini)" | "weekly (Gemini)" | "5h (Claude & GPT)" | "weekly (Claude & GPT)"
            ))
}

/// Where an account stands, by its reading.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Standing {
    /// Read recently, every relevant window below [`EXHAUSTED_PERCENT`]; the
    /// number is the tightest relevant window's remaining percent.
    Ready(f64),
    /// No reading, or one too old to rank by.
    Unknown,
    /// A relevant window at or past [`EXHAUSTED_PERCENT`].
    Spent,
}

/// How one account stands for a session of `family`, at `now_ms`.
///
/// Purely data-driven over the relevant windows actually reported for this
/// account (`5h`, `weekly`, and the family's own weekly window when present).
/// Accounts whose plan omits a 5-hour window (weekly-only) rank and participate
/// in rotate-ahead over the windows they actually report. A window whose reset
/// has passed counts as empty, however full it was when it was read — the
/// reading is of a window that no longer exists.
fn standing(account: &PoolAccount, family: Option<&str>, now_ms: i64) -> Standing {
    let relevant: Vec<&Window> = account.windows.iter().filter(|window| relevant(&window.label, family)).collect();
    if relevant.is_empty() {
        return Standing::Unknown;
    }
    let used = |window: &Window| {
        if window.resets_at_ms.is_some_and(|at| at <= now_ms) {
            0.0
        } else {
            window.used_percent
        }
    };
    if relevant.iter().any(|window| used(window) >= EXHAUSTED_PERCENT) {
        return Standing::Spent;
    }
    let fresh = relevant
        .iter()
        .all(|window| window.read_at_ms.is_some_and(|at| now_ms.saturating_sub(at) < FRESH_READING_MS));
    if !fresh {
        return Standing::Unknown;
    }
    Standing::Ready(relevant.iter().map(|window| 100.0 - used(window)).fold(f64::INFINITY, f64::min))
}

/// The accounts a session on `current` may move to, best first.
///
/// Only pool accounts other than `current`, and none resting under a scope that
/// covers `family`. Then three groups, in this order:
///
/// 1. read in the last [`FRESH_READING_MS`] with every relevant window under
///    [`EXHAUSTED_PERCENT`], the most headroom in its tightest window first;
/// 2. no reading, or a stale one, in the order the accounts are listed;
/// 3. anything with a relevant window at [`EXHAUSTED_PERCENT`] or more, last —
///    a reading can be wrong, and a nearly-spent account beats none.
pub fn candidates(pool: &[PoolAccount], current: &str, family: Option<&str>, now_ms: i64) -> Vec<String> {
    let mut ready: Vec<(f64, usize, &PoolAccount)> = Vec::new();
    let mut unknown: Vec<&PoolAccount> = Vec::new();
    let mut spent: Vec<&PoolAccount> = Vec::new();
    for (index, account) in pool.iter().enumerate() {
        if !account.in_pool || account.id == current {
            continue;
        }
        if account.resting.iter().any(|scope| rest_covers(scope, family)) {
            continue;
        }
        match standing(account, family, now_ms) {
            Standing::Ready(remaining) => ready.push((remaining, index, account)),
            Standing::Unknown => unknown.push(account),
            Standing::Spent => spent.push(account),
        }
    }
    ready.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal).then(a.1.cmp(&b.1)));
    ready
        .into_iter()
        .map(|(_, _, account)| account)
        .chain(unknown)
        .chain(spent)
        .map(|account| account.id.clone())
        .collect()
}

// ------------------------------------------------------------ ahead of a limit

/// `DROPPEN_ROTATE_AHEAD_PERCENT`, read: the used percent at which a session is
/// moved off its account before the limit, or `None` when that is switched off.
///
/// Unset, empty or unreadable is the default, [`AHEAD_DEFAULT_PERCENT`]; `0`
/// (or anything at or below it) switches the whole behaviour off.
pub fn ahead_threshold(raw: Option<&str>) -> Option<f64> {
    match raw
        .map(str::trim)
        .and_then(|raw| raw.parse::<f64>().ok())
        .filter(|percent| percent.is_finite())
    {
        Some(percent) if percent <= 0.0 => None,
        Some(percent) => Some(percent),
        None => Some(AHEAD_DEFAULT_PERCENT),
    }
}

/// [`ahead_threshold`] of this process' environment.
pub fn ahead_threshold_from_env() -> Option<f64> {
    ahead_threshold(droppen_base::env::var("DROPPEN_ROTATE_AHEAD_PERCENT").as_deref())
}

/// A window that is about to run out, as the decision and its record name it.
#[derive(Debug, Clone, PartialEq)]
pub struct Near {
    /// `5h`, `weekly`, `weekly (Fable)`…
    pub label: String,
    /// [`LimitClass::Session`] for the five-hour window, [`LimitClass::Weekly`]
    /// for a weekly one.
    pub class: LimitClass,
    /// `all`, or the family whose own weekly window it is.
    pub scope: String,
    /// How much of it is gone, 0–100.
    pub used_percent: f64,
    /// When it resets, epoch milliseconds.
    pub resets_at_ms: Option<i64>,
}

/// The class and scope a window of this label would be refused under.
fn window_limit(label: &str) -> (LimitClass, String) {
    if label == "5h" {
        return (LimitClass::Session, SCOPE_ALL.to_string());
    }
    if let Some(family) = FAMILIES.into_iter().find(|family| family_5h_window(family) == Some(label)) {
        return (LimitClass::Session, family.to_string());
    }
    let scope = FAMILIES
        .into_iter()
        .find(|family| family_window(family) == Some(label))
        .unwrap_or(SCOPE_ALL);
    (LimitClass::Weekly, scope.to_string())
}

/// The window of an account's reading a session of `family` is about to run
/// out of, if there is one: relevant ([`relevant`]), at or past `threshold`,
/// read in the last [`AHEAD_FRESH_MS`], and with its reset still to come — a
/// window that has reset is not the one that was read. The fullest when more
/// than one is; the shorter on a tie.
pub fn near_window(windows: &[Window], family: Option<&str>, threshold: f64, now_ms: i64) -> Option<Near> {
    windows
        .iter()
        .filter(|window| relevant(&window.label, family))
        .filter(|window| window.used_percent >= threshold)
        .filter(|window| window.read_at_ms.is_some_and(|at| now_ms.saturating_sub(at) < AHEAD_FRESH_MS))
        .filter(|window| window.resets_at_ms.is_some_and(|at| at > now_ms))
        .fold(None::<&Window>, |best, window| match best {
            Some(best) if best.used_percent >= window.used_percent => Some(best),
            _ => Some(window),
        })
        .map(|window| {
            let (class, scope) = window_limit(&window.label);
            Near {
                label: window.label.clone(),
                class,
                scope,
                used_percent: window.used_percent,
                resets_at_ms: window.resets_at_ms,
            }
        })
}

/// Whether a session of `family` may be moved onto `account` ahead of a limit:
/// a reading recent enough to rank by ([`FRESH_READING_MS`]) in which every
/// relevant window is under `threshold − `[`AHEAD_HYSTERESIS`]. No reading, or
/// a stale one, is not known to be good, however good it once was.
pub fn known_good(account: &PoolAccount, family: Option<&str>, threshold: f64, now_ms: i64) -> bool {
    match standing(account, family, now_ms) {
        // The tightest window's remaining percent, so every window is under the
        // line exactly when that one is.
        Standing::Ready(remaining) => 100.0 - remaining < threshold - AHEAD_HYSTERESIS,
        Standing::Unknown | Standing::Spent => false,
    }
}

/// The best account a session on `from` can be moved to ahead of a limit:
/// [`candidates`]' first that is [`known_good`]. The ordering puts the most
/// headroom first, so when that one is not good enough none of the read ones
/// is, and an unread one is never enough for a move nothing forced.
pub fn ahead_candidate(pool: &[PoolAccount], from: &str, family: Option<&str>, threshold: f64, now_ms: i64) -> Option<String> {
    candidates(pool, from, family, now_ms).into_iter().find(|id| {
        pool.iter()
            .find(|account| &account.id == id)
            .is_some_and(|account| known_good(account, family, threshold, now_ms))
    })
}

/// What the session's own circumstances say about a move ahead of a limit,
/// gathered by its driver.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AheadGuards {
    /// Claude is minding background work: a respawn now would cut it off.
    pub background: bool,
    /// When this session last moved ahead of a limit, epoch milliseconds.
    pub last_ahead_ms: Option<i64>,
    /// When somebody last bound this session to an account by hand.
    pub bound_by_hand_ms: Option<i64>,
}

/// Why a move ahead of a limit that is due does not happen now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deferral {
    /// Background work is running; the next quiet point asks again.
    Background,
    /// The session already moved ahead of a limit in the last [`AHEAD_EVERY_MS`].
    RecentlyMoved,
    /// Somebody bound it by hand in the last [`HAND_BINDING_GRACE_MS`].
    BoundByHand,
}

/// A move ahead of a limit, decided.
#[derive(Debug, Clone, PartialEq)]
pub enum AheadPlan {
    /// Nothing to do: switched off, outside the pool, or nothing near.
    Stay,
    /// A window is near, and something says not now.
    Defer(Near, Deferral),
    /// A window is near and no account is known to be good enough.
    NoCandidate(Near),
    /// Move to this account.
    Switch(String, Near),
}

/// Whether a session of `family` on `from` moves ahead of a limit, and where.
///
/// In order: the account must be in the pool, a relevant window near
/// ([`near_window`]); then background work, a move in the last
/// [`AHEAD_EVERY_MS`] and a binding set by hand in the last
/// [`HAND_BINDING_GRACE_MS`] each put it off; then [`ahead_candidate`].
pub fn plan_ahead(pool: &[PoolAccount], from: &str, family: Option<&str>, threshold: f64, guards: AheadGuards, now_ms: i64) -> AheadPlan {
    let Some(account) = pool.iter().find(|account| account.id == from && account.in_pool) else {
        return AheadPlan::Stay;
    };
    let Some(near) = near_window(&account.windows, family, threshold, now_ms) else {
        return AheadPlan::Stay;
    };
    let within = |at: Option<i64>, span: i64| at.is_some_and(|at| now_ms.saturating_sub(at) < span);
    if guards.background {
        return AheadPlan::Defer(near, Deferral::Background);
    }
    if within(guards.last_ahead_ms, AHEAD_EVERY_MS) {
        return AheadPlan::Defer(near, Deferral::RecentlyMoved);
    }
    if within(guards.bound_by_hand_ms, HAND_BINDING_GRACE_MS) {
        return AheadPlan::Defer(near, Deferral::BoundByHand);
    }
    match ahead_candidate(pool, from, family, threshold, now_ms) {
        Some(to) => AheadPlan::Switch(to, near),
        None => AheadPlan::NoCandidate(near),
    }
}

/// The account a new session should start on, given the default.
///
/// The default, unless it is in the pool and resting under a scope that covers
/// the model asked for — then the first candidate [`candidates`] names, or the
/// default after all when there is none. Or, with `ahead` set, unless one of its
/// relevant windows is about to run out ([`near_window`]) — then the first
/// [`known_good`] candidate, or the default when nothing is known to be better.
/// A default outside the pool is never replaced, for the reason the module note
/// gives.
pub fn default_for_new_session(default_id: &str, pool: &[PoolAccount], family: Option<&str>, ahead: Option<f64>, now_ms: i64) -> String {
    let Some(default) = pool.iter().find(|account| account.id == default_id) else {
        return default_id.to_string();
    };
    if !default.in_pool {
        return default_id.to_string();
    }
    if default.resting.iter().any(|scope| rest_covers(scope, family)) {
        return candidates(pool, default_id, family, now_ms)
            .into_iter()
            .next()
            .unwrap_or_else(|| default_id.to_string());
    }
    ahead
        .filter(|threshold| near_window(&default.windows, family, *threshold, now_ms).is_some())
        .and_then(|threshold| ahead_candidate(pool, default_id, family, threshold, now_ms))
        .unwrap_or_else(|| default_id.to_string())
}

// ------------------------------------------------------------ a start nobody pointed

/// Why a start that names no account runs where it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum StartReason {
    /// The configured default.
    Default,
    /// Another account in the pool: the configured default is resting, or
    /// about to run out, on what the start asks for.
    Rotated,
    /// The machine's own login: no default, and nothing says it is signed out.
    Local,
    /// The machine's own login, because somebody made it the default.
    LocalChosen,
    /// An account in the pool, standing in for the machine's own login: no
    /// default, and the local login is signed out.
    Fallback,
    /// The machine's own login although it is signed out: no default, and no
    /// account in the pool free to stand in for it. The start fails on its
    /// credential and says how to sign in again.
    LocalSignedOut,
}

/// `GET /api/accounts/start`: the login a start that names no account runs on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AccountStart {
    /// The stored account; `null` is the machine's own login.
    pub account_id: Nullable<String>,
    /// Why that one.
    pub reason: StartReason,
    /// The model to send, when the start lets this answer choose it
    /// (`chooseModel`) and the choice decides where it runs: one of this
    /// login's own models that the rule places on this login. `null` when the
    /// start names its model, or when any model lands on the same login — a
    /// composer then takes the head of the login's list, as it always has.
    pub model: Nullable<String>,
    /// Whether a start that names no account, sent with `model` (or with the
    /// model the query named), lands on `accountId` by this same rule. `false`
    /// only when no login's own models land on it: a start that wants this pair
    /// then has to name the account.
    pub placed: bool,
}

/// The families a start's model can name, and none, as [`StartInputs::model_matters`] asks about them.
const START_FAMILIES: [Option<&str>; 7] = [None, Some("fable"), Some("opus"), Some("sonnet"), Some("haiku"), Some("gemini"), Some("3p")];

/// What [`start_choice`] reads, gathered once — everything but the model — so
/// one answer can ask it about several models.
#[derive(Clone)]
pub struct StartInputs {
    /// The CLI's login, which says whether its sessions move and which family
    /// a model is.
    pub login: Arc<dyn Login>,
    /// Its configured default account.
    pub default: Option<String>,
    /// Its local login.
    pub local: super::local_login::LocalLogin,
    /// Its accounts, as the choice sees them.
    pub pool: Vec<PoolAccount>,
    /// `DROPPEN_ROTATE_AHEAD_PERCENT`.
    pub ahead: Option<f64>,
    /// Now, epoch milliseconds.
    pub now_ms: i64,
}

impl StartInputs {
    /// Everything the rule reads for `provider`, from the store and the readings.
    pub async fn gather(accounts: &AccountsStore, quota: &QuotaCache, provider: AccountProvider) -> StartInputs {
        StartInputs {
            login: accounts.logins().of(provider).clone(),
            default: accounts.default_account_id(provider).await,
            local: accounts.local_logins().of(provider),
            pool: pool_of(accounts, quota, provider).await,
            ahead: ahead_threshold_from_env(),
            now_ms: super::rest::now_ms(),
        }
    }

    /// Where a start asking for `model` (none: the CLI's own default) runs.
    pub fn place(&self, model: Option<&str>) -> AccountStart {
        // A model that names no family meets every rest.
        self.place_family(self.login.model_family(model))
    }

    fn place_family(&self, family: Option<&str>) -> AccountStart {
        start_choice(self.login.as_ref(), self.default.as_deref(), &self.local, &self.pool, family, self.ahead, self.now_ms)
    }

    /// Whether the model a start asks for can change the login it runs on:
    /// a default resting (or about to run out) on one family and not another, a
    /// signed-out local login whose stand-in depends on the family. The
    /// families asked about are Claude Code's ([`START_FAMILIES`]) whichever
    /// CLI starts, so for codex, whose models name no family, it is `true`
    /// when a stand-in for its signed-out local login rests under one of them,
    /// and the start then reads model lists it has no use for.
    pub fn model_matters(&self) -> bool {
        let first = self.place_family(None).account_id;
        START_FAMILIES[1..]
            .iter()
            .any(|family| self.place_family(*family).account_id != first)
    }

    /// The logins to try, in the order a start reaches them, for a start that
    /// will ask for a model of the login it lands on: the configured default,
    /// or a local login nothing condemns (or somebody chose); then the pool,
    /// ranked as a start naming no model would rank it, then the rest of the
    /// pool; then the local login.
    pub fn start_order(&self) -> Vec<Option<String>> {
        let mut order: Vec<Option<String>> = Vec::new();
        let mut push = |login: Option<String>| {
            if !order.contains(&login) {
                order.push(login);
            }
        };
        match &self.default {
            Some(default) => push(Some(default.clone())),
            None if self.local.is_default || self.local.state != super::local_login::LocalLoginState::SignedOut => push(None),
            None => {}
        }
        for id in candidates(&self.pool, self.default.as_deref().unwrap_or(""), None, self.now_ms) {
            push(Some(id));
        }
        for account in self.pool.iter().filter(|account| account.in_pool) {
            push(Some(account.id.clone()));
        }
        push(None);
        order
    }

    /// The first of `login`'s own models, in its list's order, that this rule
    /// places on `login` itself — the list's head unless that head is resting
    /// there (or about to run out), then the next model it can still run.
    pub fn own_model<'m>(&self, login: Option<&str>, models: &'m [String]) -> Option<&'m str> {
        models
            .iter()
            .map(String::as_str)
            .find(|model| self.place(Some(model)).account_id.0.as_deref() == login)
    }

    /// The answer for a start that lets the answer choose its model, given
    /// each login's own list in [`Self::start_order`] (`lists`): the first
    /// login with a model of its own the rule places on it, and that model.
    /// When the model does not matter, no model ([`Self::model_matters`]).
    /// When no login has one, the login a start naming no model gets, with the
    /// head of its list and `placed: false` — a pair only naming the account
    /// reaches, which a start then sends with `accountFrom: "start"`.
    pub fn choose(&self, lists: &[(Option<String>, Vec<String>)]) -> AccountStart {
        if !self.model_matters() {
            return self.place(None);
        }
        for (login, models) in lists {
            if let Some(model) = self.own_model(login.as_deref(), models) {
                let mut start = self.place(Some(model));
                start.model = Nullable(Some(model.to_string()));
                return start;
            }
        }
        let mut start = self.place(None);
        start.model = Nullable(
            lists
                .iter()
                .find(|(login, _)| *login == start.account_id.0)
                .and_then(|(_, models)| models.first().cloned()),
        );
        start.placed = false;
        start
    }

    /// Whether `account`, named by a start with `accountFrom: "start"`, is
    /// still the rule's choice for a pair no model-less start reaches: the
    /// login a start naming no model gets ([`Self::choose`]'s last answer).
    pub fn still_names(&self, account: &str) -> bool {
        self.place(None).account_id.0.as_deref() == Some(account)
    }
}

/// The login a new session that names no account starts on, all rules at once.
///
/// 1. A configured default — moved, for claude, off a rest or a window about to
///    run out by [`default_for_new_session`] (codex sessions never move).
/// 2. The machine's own login when somebody chose it as the default.
/// 3. The machine's own login when nothing says it is signed out.
/// 4. Signed out, and nobody chose it: the first of [`candidates`] — an account
///    *in the pool*, not resting under a scope that covers `family`. Never an
///    account out of the pool: an env block or an API key behind a gateway is
///    out of it by default for the module note's reason, and a start billed to
///    one because the user's own login lapsed is not something to do on their
///    behalf.
/// 5. Nothing free in the pool: the local login after all, whose refusal says
///    what to do, rather than an account that would only refuse as well.
pub fn start_choice(
    login: &dyn Login,
    default: Option<&str>,
    local: &super::local_login::LocalLogin,
    pool: &[PoolAccount],
    family: Option<&str>,
    ahead: Option<f64>,
    now_ms: i64,
) -> AccountStart {
    let on = |account_id: Option<String>, reason: StartReason| AccountStart {
        account_id: Nullable(account_id),
        reason,
        model: Nullable(None),
        placed: true,
    };
    if let Some(default) = default {
        let chosen = if login.rotates() {
            default_for_new_session(default, pool, family, ahead, now_ms)
        } else {
            default.to_string()
        };
        let reason = if chosen == default { StartReason::Default } else { StartReason::Rotated };
        return on(Some(chosen), reason);
    }
    if local.is_default {
        return on(None, StartReason::LocalChosen);
    }
    if local.state != super::local_login::LocalLoginState::SignedOut {
        return on(None, StartReason::Local);
    }
    match candidates(pool, "", family, now_ms).into_iter().next() {
        Some(stand_in) => on(Some(stand_in), StartReason::Fallback),
        None => on(None, StartReason::LocalSignedOut),
    }
}

/// [`start_choice`] against the store: where a `provider` session asking for
/// `model` starts when nobody named an account — what a chat, a scheduled task
/// and `POST /api/sessions/new` without `accountId` do, and what
/// `GET /api/accounts/start` tells a picker beforehand.
pub async fn start_for(accounts: &AccountsStore, quota: &QuotaCache, provider: AccountProvider, model: Option<&str>) -> AccountStart {
    StartInputs::gather(accounts, quota, provider).await.place(model)
}

/// Every account of the CLI `provider` names, as the choice sees it: pool
/// membership, active rests, and the latest reading of each. An account of a
/// CLI that keeps no reading per login carries no windows
/// ([`Login::reads_per_login`]), so it ranks by the order the accounts are listed.
/// Look up an account's [`AccountRef`] in `pool`, falling back to `id` as the label.
pub fn account_ref(pool: &[PoolAccount], id: &str) -> AccountRef {
    pool.iter()
        .find(|account| account.id == id)
        .map(|account| AccountRef {
            id: account.id.clone(),
            label: account.label.clone(),
        })
        .unwrap_or_else(|| AccountRef {
            id: id.to_owned(),
            label: id.to_owned(),
        })
}

/// Build the rotation pool for `provider` from stored accounts and cached quota readings.
pub async fn pool_of(accounts: &AccountsStore, quota: &QuotaCache, provider: AccountProvider) -> Vec<PoolAccount> {
    let reads = accounts.logins().of(provider).reads_per_login();
    accounts
        .list()
        .await
        .into_iter()
        .filter(|account| account.provider == provider)
        .map(|account| PoolAccount {
            windows: if reads {
                quota
                    .cached(&UsageLogin::Account(account.id.clone()))
                    .windows
                    .iter()
                    .map(Window::from_quota)
                    .collect()
            } else {
                Vec::new()
            },
            resting: account.rest.iter().map(|rest| rest.scope.clone()).collect(),
            in_pool: account.rotation,
            label: account.label,
            id: account.id,
        })
        .collect()
}

// ------------------------------------------------------------ the words

/// What a limit of this class and scope means, in the words the prompt and the
/// notification use.
pub fn reason(class: LimitClass, scope: &str) -> String {
    match class {
        LimitClass::Session => "5 小时额度用完".to_string(),
        LimitClass::Weekly if scope == SCOPE_ALL => "每周额度用完".to_string(),
        LimitClass::Weekly => format!("{} 每周额度用完", family_title(scope)),
        LimitClass::Credit => "余额不足".to_string(),
        LimitClass::Auth => "登录凭据失效".to_string(),
        LimitClass::Rate => "请求过于频繁".to_string(),
        LimitClass::Other => "触发了用量限制".to_string(),
    }
}

/// `fable` → `Fable`.
fn family_title(family: &str) -> String {
    let mut chars = family.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// When a limit lifts, as the person reading about it on their phone would say
/// it in `now`'s zone: `23:10` today, `明天 07:00`, `9月30日 07:00` further out.
pub fn until_text<Tz: TimeZone>(until_ms: Option<i64>, now: &DateTime<Tz>) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    let at = now.timezone().timestamp_millis_opt(until_ms?).single()?;
    let clock = at.format("%H:%M").to_string();
    let today = now.date_naive();
    let day = at.date_naive();
    Some(if day == today {
        clock
    } else if today.succ_opt() == Some(day) {
        format!("明天 {clock}")
    } else {
        format!("{}月{}日 {clock}", day.month(), day.day())
    })
}

/// [`until_text`] in this server's own zone.
pub fn until_text_local(until_ms: Option<i64>) -> Option<String> {
    until_text(until_ms, &chrono::Local::now())
}

/// `a` followed by `b`, with the space Chinese typesetting puts between a CJK
/// character and the Latin letter or digit after it: `的 5 小时`, `的 Fable`.
fn spaced(a: &str, b: &str) -> String {
    let latin = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    if !a.ends_with(' ') && !latin(a.chars().last()) && latin(b.chars().next()) {
        format!("{a} {b}")
    } else {
        format!("{a}{b}")
    }
}

/// A background task a switch cut short, as the continuation lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interrupted {
    /// What the task was asked to do, or its id when claude gave no description.
    pub description: String,
    /// Where its output went, when there is a file to read.
    pub output: Option<String>,
}

/// The message the new account's process is handed instead of the one that
/// failed.
///
/// Not the original prompt: that is already in the transcript, possibly with
/// half of its answer after it, and sending it again would run the half that
/// happened twice. This tells the model what changed and asks it to carry on.
pub fn continuation_prompt(from: &str, to: &str, reason: &str, until: Option<&str>, interrupted: &[Interrupted]) -> String {
    let mut text = format!(
        "[Droppen] 这个会话已从账号 {from} 自动切换到 {to}：{}",
        spaced(&format!("{from} 的"), reason)
    );
    if let Some(until) = until {
        text.push_str(&format!("，{until} 恢复"));
    }
    text.push_str("。上一条消息因此没有完成，请从中断处继续。");
    if !interrupted.is_empty() {
        text.push_str("\n\n以下后台子任务被中断，请检查它们的输出后按需重新派发：");
        for task in interrupted {
            text.push_str("\n- ");
            text.push_str(&task.description);
            if let Some(output) = &task.output {
                text.push_str(&format!("（输出：{output}）"));
            }
        }
    }
    text
}

/// What a near window is called in the notification: `5 小时额度`,
/// `每周额度`, `Fable 每周额度`.
fn window_words(class: LimitClass, scope: &str) -> String {
    match class {
        LimitClass::Session => "5 小时额度".to_string(),
        _ if scope == SCOPE_ALL => "每周额度".to_string(),
        _ => format!("{} 每周额度", family_title(scope)),
    }
}

/// A used percent as the notification says it: whole, and never past 100.
pub fn percent_text(used: f64) -> String {
    format!("{:.0}", used.clamp(0.0, 100.0))
}

/// The one line a phone is sent about a move ahead of a limit:
/// `已提前从 A 切换到 B（A 的 5 小时额度已用 96%，23:10 重置）`.
pub fn ahead_notice(from: &str, to: &str, near: &Near, until: Option<&str>) -> String {
    let used = format!(
        "{}已用 {}%",
        spaced(&format!("{from} 的"), &window_words(near.class, &near.scope)),
        percent_text(near.used_percent)
    );
    match until {
        Some(until) => format!("已提前从 {from} 切换到 {to}（{used}，{until} 重置）"),
        None => format!("已提前从 {from} 切换到 {to}（{used}）"),
    }
}

/// The message a held session is handed when its own account's limit lifts
/// and nothing else took it over: the same account, carrying on.
pub fn resumed_prompt(account: &str) -> String {
    format!("[Droppen] 账号 {account} 的额度已恢复。上一条消息因额度用完没有完成，请从中断处继续。")
}

/// The one line a phone is sent about a decision.
pub fn notice(outcome: RotationOutcome, from: &str, to: &str, reason: &str, until: Option<&str>) -> String {
    let lifts = |text: &str| match until {
        Some(until) => format!("{text}（{until} 恢复）"),
        None => text.to_string(),
    };
    match outcome {
        RotationOutcome::Switched => match until {
            Some(until) => format!("已从 {from} 切到 {to}（{reason}，{until} 恢复）"),
            None => format!("已从 {from} 切到 {to}（{reason}）"),
        },
        RotationOutcome::NoCandidate => lifts(&format!("{}，没有可切换的账号", spaced(&format!("{from} 的"), reason))),
        RotationOutcome::CapReached => lifts(&format!(
            "{}，已连续自动切换 {ROTATION_CAP} 次，不再切换",
            spaced(&format!("{from} 的"), reason)
        )),
    }
}

// ------------------------------------------------------------ the record

/// A decision, ready to be written down.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// The session it was about.
    pub session_id: String,
    /// When, epoch milliseconds.
    pub at_ms: i64,
    /// The account that hit the limit.
    pub from: AccountRef,
    /// Where the session went; `from` again when it went nowhere.
    pub to: AccountRef,
    /// Which kind of limit.
    pub class: LimitClass,
    /// `all`, or a model family.
    pub scope: String,
    /// When the limit lifts, epoch milliseconds, when known.
    pub until_ms: Option<i64>,
    /// How many background tasks the switch cut short.
    pub interrupted_tasks: u32,
    /// How it came out.
    pub outcome: RotationOutcome,
    /// What set it off.
    pub trigger: RotationTrigger,
    /// For a move ahead of a limit, the near window's used percent.
    pub used_percent: Option<f64>,
}

/// Where [`RotationLog::note_hand_binding`] keeps its marks, in `kv`.
const HAND_BINDING_SCOPE: &str = "rotation.hand_binding";

/// The rotation decisions, in this instance's database.
///
/// Per instance for the reason the rests are: the process that was moved is
/// this instance's, and so is the session's view of it.
pub struct RotationLog {
    db: Arc<Db>,
}

impl RotationLog {
    /// The log over an open instance database.
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Write one decision down, keeping the newest [`LOG_PER_SESSION`] for its
    /// session. Its id, for [`RotationLog::set_interrupted`].
    pub fn record(&self, decision: &Decision) -> rusqlite::Result<i64> {
        self.db.write(|tx| {
            tx.execute(
                "INSERT INTO session_rotations
                     (session_id, at_ms, from_account, from_label, to_account, to_label,
                      class, scope, until_ms, interrupted_tasks, outcome, trigger_kind, used_percent)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                rusqlite::params![
                    decision.session_id,
                    decision.at_ms,
                    decision.from.id,
                    decision.from.label,
                    decision.to.id,
                    decision.to.label,
                    decision.class.as_str(),
                    decision.scope,
                    decision.until_ms,
                    decision.interrupted_tasks,
                    decision.outcome.as_str(),
                    decision.trigger.as_str(),
                    decision.used_percent,
                ],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "DELETE FROM session_rotations WHERE session_id = ?1 AND id <= (
                     SELECT id FROM session_rotations WHERE session_id = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2
                 )",
                rusqlite::params![decision.session_id, LOG_PER_SESSION],
            )?;
            Ok(id)
        })
    }

    /// Correct how many tasks a switch cut short, once it has actually happened:
    /// a switch that waits for background work only knows at the respawn.
    pub fn set_interrupted(&self, id: i64, interrupted: u32) -> rusqlite::Result<()> {
        self.db.write(|tx| {
            tx.execute("UPDATE session_rotations SET interrupted_tasks = ?2 WHERE id = ?1", (id, interrupted))?;
            Ok(())
        })
    }

    /// A session's newest decision, as the API reports it.
    pub fn latest(&self, session_id: &str) -> Option<SessionRotation> {
        self.history(session_id, 1).pop()
    }

    /// A session's newest `limit` decisions, newest first.
    pub fn history(&self, session_id: &str, limit: usize) -> Vec<SessionRotation> {
        let read = self.db.read(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT at_ms, from_account, from_label, to_account, to_label, class, scope, until_ms, interrupted_tasks, outcome,
                        trigger_kind, used_percent
                   FROM session_rotations
                  WHERE session_id = ?1
                  ORDER BY id DESC
                  LIMIT ?2",
            )?;
            let rows = stmt.query_map((session_id, limit as i64), |row| {
                Ok(SessionRotation {
                    at: iso_ms(row.get(0)?),
                    from: AccountRef {
                        id: row.get(1)?,
                        label: row.get(2)?,
                    },
                    to: AccountRef {
                        id: row.get(3)?,
                        label: row.get(4)?,
                    },
                    class: LimitClass::parse(&row.get::<_, String>(5)?),
                    scope: row.get(6)?,
                    until_at: Nullable(row.get::<_, Option<i64>>(7)?.map(iso_ms)),
                    interrupted_tasks: row.get::<_, i64>(8)?.clamp(0, u32::MAX as i64) as u32,
                    outcome: RotationOutcome::parse(&row.get::<_, String>(9)?),
                    trigger: RotationTrigger::parse(row.get::<_, Option<String>>(10)?.as_deref()),
                    used_percent: row.get::<_, Option<f64>>(11)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        });
        read.unwrap_or_else(|error| {
            tracing::warn!(database = %self.db.path().display(), %error, "cannot read the rotation log");
            Vec::new()
        })
    }

    /// When this session last moved ahead of a limit, epoch milliseconds: the
    /// newest `ahead` decision that switched it, while the log still holds it.
    pub fn last_ahead_ms(&self, session_id: &str) -> Option<i64> {
        let read = self.db.read(|conn| {
            conn.query_row(
                "SELECT max(at_ms) FROM session_rotations
                  WHERE session_id = ?1 AND trigger_kind = 'ahead' AND outcome = 'switched'",
                (session_id,),
                |row| row.get::<_, Option<i64>>(0),
            )
        });
        read.unwrap_or_else(|error| {
            tracing::warn!(database = %self.db.path().display(), %error, "cannot read the rotation log");
            None
        })
    }

    /// Write down that somebody bound `session_id` to an account by hand at
    /// `at_ms` — the binding route, or a message naming an account other than
    /// the bound one. A rotation's own rebinding is not one of these.
    ///
    /// A `kv` row in this instance's database rather than a column on the
    /// binding: the binding table lives in the configuration database, and
    /// this is only ever asked by this instance's drivers, beside its log.
    pub fn note_hand_binding(&self, session_id: &str, at_ms: i64) {
        let written = self.db.write(|tx| droppen_instance::db::kv_set_in(tx, HAND_BINDING_SCOPE, session_id, &at_ms.to_string()));
        if let Err(error) = written {
            tracing::warn!(session = %session_id, %error, "cannot record a binding made by hand");
        }
    }

    /// When somebody last bound `session_id` to an account by hand, epoch
    /// milliseconds; see [`RotationLog::note_hand_binding`].
    pub fn bound_by_hand_ms(&self, session_id: &str) -> Option<i64> {
        self.db.kv_get(HAND_BINDING_SCOPE, session_id).and_then(|raw| raw.parse::<i64>().ok())
    }

    /// Whether a decision with this id is still in the log. Tests only.
    #[cfg(test)]
    fn contains(&self, id: i64) -> bool {
        use rusqlite::OptionalExtension;
        self.db
            .read(|conn| {
                conn.query_row("SELECT id FROM session_rotations WHERE id = ?1", (id,), |row| row.get::<_, i64>(0))
                    .optional()
            })
            .ok()
            .flatten()
            .is_some()
    }
}

#[cfg(test)]
mod tests;
