//! Pure rotation rules, pool candidate ranking, ahead-of-limit planning, and continuation/notification copy.

use std::cmp::Ordering;

use chrono::{DateTime, Datelike, TimeZone};

use super::{
    AHEAD_DEFAULT_PERCENT, AHEAD_EVERY_MS, AHEAD_FRESH_MS, AHEAD_HYSTERESIS, EXHAUSTED_PERCENT, FAMILIES, FRESH_READING_MS, HAND_BINDING_GRACE_MS,
    ROTATION_CAP,
};
use crate::limits::SCOPE_ALL;
use crate::login::Logins;
use crate::quota::QuotaWindow;
use crate::store::{Account, AccountKind};
use droppen_sessions::account::{LimitClass, RotationOutcome};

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
/// and its CLI's sessions have to move at all ([`crate::login::Login::rotates`]).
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
    /// How it authenticates.
    pub kind: AccountKind,
    /// Whether it is in the rotation pool.
    pub in_pool: bool,
    /// The scopes of its active rests.
    pub resting: Vec<String>,
    /// Its latest quota reading, window by window.
    pub windows: Vec<Window>,
    /// Whether this account is known to be signed out (unhealed
    /// `NotLoggedIn` probe verdict) and therefore unavailable for placement or
    /// rotation.
    pub unavailable: bool,
}

impl PoolAccount {
    /// How this account stands for a session of `family`, at `now_ms`.
    ///
    /// Purely data-driven over the relevant windows actually reported for this
    /// account (`5h`, `weekly`, and the family's own weekly window when present).
    /// Accounts whose plan omits a 5-hour window (weekly-only) rank and participate
    /// in rotate-ahead over the windows they actually report. A window whose reset
    /// has passed counts as empty, however full it was when it was read — the
    /// reading is of a window that no longer exists.
    pub(super) fn standing(&self, family: Option<&str>, now_ms: i64) -> Standing {
        let relevant: Vec<&Window> = self.windows.iter().filter(|window| relevant(&window.label, family)).collect();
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

    /// Whether a session of `family` may be moved onto this account ahead of a limit:
    /// a reading recent enough to rank by ([`FRESH_READING_MS`]) in which every
    /// relevant window is under `threshold − `[`AHEAD_HYSTERESIS`]. No reading, or
    /// a stale one, is not known to be good, however good it once was.
    pub fn known_good(&self, family: Option<&str>, threshold: f64, now_ms: i64) -> bool {
        match self.standing(family, now_ms) {
            // The tightest window's remaining percent, so every window is under the
            // line exactly when that one is.
            Standing::Ready(remaining) => 100.0 - remaining < threshold - AHEAD_HYSTERESIS,
            Standing::Unknown | Standing::Spent => false,
        }
    }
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

/// The weekly window of one family, as [`crate::quota::readings`] labels it.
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
        || (family.is_none() && matches!(label, "5h (Gemini)" | "weekly (Gemini)" | "5h (Claude & GPT)" | "weekly (Claude & GPT)"))
}

/// Where an account stands, by its reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Standing {
    /// Read recently, every relevant window below [`EXHAUSTED_PERCENT`]; the
    /// number is the tightest relevant window's remaining percent.
    Ready(f64),
    /// No reading, or one too old to rank by.
    Unknown,
    /// A relevant window at or past [`EXHAUSTED_PERCENT`].
    Spent,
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

/// Read-only view of an account pool for one model family at a given instant.
#[derive(Debug, Clone, Copy)]
pub struct PoolView<'a> {
    pool: &'a [PoolAccount],
    family: Option<&'a str>,
    now_ms: i64,
}

impl<'a> PoolView<'a> {
    /// Build a read-only selection view over `pool` for `family` at `now_ms`.
    ///
    /// `family` is `None` when the caller does not know which model family the
    /// session will run; in that case the view conservatively avoids *every*
    /// family-scoped rest rather than ignoring family rests (see [`rest_covers`]
    /// and [`relevant`]).
    ///
    /// `now_ms` is the caller-supplied evaluation instant in epoch milliseconds;
    /// every freshness, reset, and grace check on this view uses it directly
    /// without reading a wall clock.
    pub fn new(pool: &'a [PoolAccount], family: Option<&'a str>, now_ms: i64) -> Self {
        Self { pool, family, now_ms }
    }

    /// Where a session on `from` goes, all rules at once.
    ///
    /// The cap first. Then a binding somebody set by hand while the process was
    /// still running on `from`: that account, unless it is resting under a scope
    /// that covers `self.family` too — then the ordinary choice, as if nobody
    /// had. Then [`Self::candidates`].
    pub fn choose(&self, from: &str, bound: Option<&str>, switches_so_far: u8) -> Plan {
        if switches_so_far >= ROTATION_CAP {
            return Plan::CapReached;
        }
        if let Some(bound) = bound.filter(|bound| *bound != from) {
            let free = self
                .pool
                .iter()
                .find(|account| account.id == bound)
                .is_some_and(|account| !account.unavailable && !account.resting.iter().any(|scope| rest_covers(scope, self.family)));
            if free {
                return Plan::Switch(bound.to_string());
            }
        }
        plan(switches_so_far, &self.candidates(from))
    }

    /// The accounts a session on `current` may move to, best first.
    ///
    /// Only pool accounts other than `current`, and none resting under a scope that
    /// covers `self.family`. Then three groups, in this order:
    ///
    /// 1. read in the last [`FRESH_READING_MS`] with every relevant window under
    ///    [`EXHAUSTED_PERCENT`], the most headroom in its tightest window first;
    /// 2. no reading, or a stale one, in the order the accounts are listed;
    /// 3. anything with a relevant window at [`EXHAUSTED_PERCENT`] or more, last —
    ///    a reading can be wrong, and a nearly-spent account beats none.
    pub fn candidates(&self, current: &str) -> Vec<String> {
        let mut ready: Vec<(f64, usize, &PoolAccount)> = Vec::new();
        let mut unknown: Vec<&PoolAccount> = Vec::new();
        let mut spent: Vec<&PoolAccount> = Vec::new();
        for (index, account) in self.pool.iter().enumerate() {
            if !account.in_pool || account.id == current || account.unavailable {
                continue;
            }
            if account.resting.iter().any(|scope| rest_covers(scope, self.family)) {
                continue;
            }
            match account.standing(self.family, self.now_ms) {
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

    /// The best account a session on `from` can be moved to ahead of a limit:
    /// [`Self::candidates`]' first that is [`PoolAccount::known_good`]. The ordering puts the most
    /// headroom first, so when that one is not good enough none of the read ones
    /// is, and an unread one is never enough for a move nothing forced.
    pub fn ahead_candidate(&self, from: &str, threshold: f64) -> Option<String> {
        self.candidates(from).into_iter().find(|id| {
            self.pool
                .iter()
                .find(|account| &account.id == id)
                .is_some_and(|account| account.known_good(self.family, threshold, self.now_ms))
        })
    }

    /// Whether a session on `from` moves ahead of a limit, and where.
    ///
    /// In order: the account must be in the pool, a relevant window near
    /// ([`near_window`]); then background work, a move in the last
    /// [`AHEAD_EVERY_MS`] and a binding set by hand in the last
    /// [`HAND_BINDING_GRACE_MS`] each put it off; then [`Self::ahead_candidate`].
    pub fn plan_ahead(&self, from: &str, threshold: f64, guards: AheadGuards) -> AheadPlan {
        let Some(account) = self.pool.iter().find(|account| account.id == from && account.in_pool) else {
            return AheadPlan::Stay;
        };
        let Some(near) = near_window(&account.windows, self.family, threshold, self.now_ms) else {
            return AheadPlan::Stay;
        };
        let within = |at: Option<i64>, span: i64| at.is_some_and(|at| self.now_ms.saturating_sub(at) < span);
        if guards.background {
            return AheadPlan::Defer(near, Deferral::Background);
        }
        if within(guards.last_ahead_ms, AHEAD_EVERY_MS) {
            return AheadPlan::Defer(near, Deferral::RecentlyMoved);
        }
        if within(guards.bound_by_hand_ms, HAND_BINDING_GRACE_MS) {
            return AheadPlan::Defer(near, Deferral::BoundByHand);
        }
        match self.ahead_candidate(from, threshold) {
            Some(to) => AheadPlan::Switch(to, near),
            None => AheadPlan::NoCandidate(near),
        }
    }

    /// The account a new session should start on, given the default.
    ///
    /// The default, unless it is in the pool and resting under a scope that covers
    /// the model asked for — then the first candidate [`Self::candidates`] names, or the
    /// default after all when there is none. Or, with `ahead` set, unless one of its
    /// relevant windows is about to run out ([`near_window`]) — then the first
    /// [`PoolAccount::known_good`] candidate, or the default when nothing is known to be better.
    /// A default outside the pool is never replaced, for the reason the module note
    /// gives.
    pub fn default_for_new_session(&self, default_id: &str, ahead: Option<f64>) -> String {
        let Some(default) = self.pool.iter().find(|account| account.id == default_id) else {
            return default_id.to_string();
        };
        if !default.in_pool {
            return default_id.to_string();
        }
        if default.unavailable || default.resting.iter().any(|scope| rest_covers(scope, self.family)) {
            return self.candidates(default_id).into_iter().next().unwrap_or_else(|| default_id.to_string());
        }
        ahead
            .filter(|threshold| near_window(&default.windows, self.family, *threshold, self.now_ms).is_some())
            .and_then(|threshold| self.ahead_candidate(default_id, threshold))
            .unwrap_or_else(|| default_id.to_string())
    }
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

/// The line a session is shown when a window of its account is about to run
/// out and no account in the pool is known to have room to move it to:
/// `A 的 5 小时额度已用 96%，没有余量足够的账号可以提前切换，继续使用 A（23:10 重置）`.
pub fn ahead_stuck_notice(from: &str, near: &Near, until: Option<&str>) -> String {
    let used = format!(
        "{}已用 {}%",
        spaced(&format!("{from} 的"), &window_words(near.class, &near.scope)),
        percent_text(near.used_percent)
    );
    let stays = format!("{used}，没有余量足够的账号可以提前切换，继续使用 {from}");
    match until {
        Some(until) => format!("{stays}（{until} 重置）"),
        None => stays,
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
