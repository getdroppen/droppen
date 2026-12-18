//! Which CLI failures are limits, and how long an account should rest after one.
//!
//! Phase 1 of automatic account rotation: **detect.** Nothing in this module
//! retries a turn, switches an account or holds a queue. What it does is read
//! what the CLI said and answer three questions: is this a limit, which kind,
//! and when does it lift. [`super::rest`] writes the answer down, and
//! [`super::rotation`] decides what a session does about it.
//!
//! Everything here is pure — text or payload in, [`Verdict`] out — so the
//! wordings it was built from are pinned by tests rather than by an account
//! running out of quota on somebody's phone.
//!
//! # Where the wordings come from
//!
//! Real `result` lines from claude 2.1.266, read out of this server's own flight
//! recordings:
//!
//! ```text
//! is_error: true, subtype: success, api_error_status: 429
//!   You've hit your session limit · resets 2:30am (Asia/Tokyo)
//!   You've hit your weekly limit · resets Sep 20 at 7am (Asia/Tokyo)
//! is_error: true, subtype: success, api_error_status: 404
//!   There's an issue with the selected model (claude-fable-5-1).   <- not a limit
//! is_error: true, subtype: success, api_error_status: 400
//!   Prompt is too long · automatic compaction failed: …            <- not a limit
//! ```
//!
//! and the `rate_limit_event` line claude writes before every turn, which says
//! `status: allowed` almost always and `status: rejected` — with the window and
//! its epoch reset — when the turn is about to be refused. The signal list is
//! adapted from magpie's router, with its known mistake corrected: context-length
//! errors mention a "limit" too, so **exclusions are checked first**.
//!
//! # Scope
//!
//! Every limit covers the whole account (`all`) unless the CLI names a model
//! family. A weekly limit is `all` too: in the recordings, the plain "You've
//! hit your weekly limit" arrives beside a `rate_limit_event` whose
//! `rateLimitType` is `seven_day` — the window every model shares. Only a
//! weekly limit that names its family — "Opus weekly limit", "You've reached
//! your Fable limit", `rateLimitType: seven_day_opus` — is scoped to `opus`,
//! `sonnet`, `fable` or `haiku`. The session's model is recorded beside the
//! event, but it never decides the scope: a family nobody named is a guess.
//!
//! # A weekly window that does not say whose it is
//!
//! A `rate_limit_event` names its window, and two of the names say what they
//! cover: `seven_day` is every model's, `seven_day_<family>` is one family's.
//! Any other `seven_day_*` does not — and the first real one proved it matters.
//! A Fable weekly hit arrived as `rateLimitType: seven_day_overage_included`
//! with the general `seven_day` window at 82 % and still usable for Opus; read
//! as `all`, it rested the whole account for three days over one exhausted
//! model. The `result` a moment later said which: "You've reached your Fable
//! limit", with no reset time in it.
//!
//! So such an event is a [`WindowHint`], not a rest: recorded with scope
//! [`SCOPE_UNKNOWN`], and held by the session's driver for the `result` that
//! follows within [`HINT_WINDOW`]. The result supplies the scope and the hint
//! the time — [`with_hint`]: a reset in the result's own words, then the hint's
//! `resetsAt`, then the class default. A result that names no family either
//! takes the whole account with the hint's time, which is what a plain weekly
//! limit always did. An event nobody follows rests nothing.
//!
//! # Time zones
//!
//! The CLI prints the reset as the *server's* local wall-clock time with the
//! IANA name in parentheses. There is deliberately no `chrono-tz` in this crate,
//! so the time is read against [`chrono::Local`] and trusted only when the name
//! in parentheses is the zone this process runs in; anything else leaves the
//! reset unparsed and the class default applies.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, TimeZone};
use regex::Regex;
use serde_json::Value;

use droppen_sessions::account::LimitClass;
use droppen_base::text::clip;

/// The scope of every limit that is not a per-model weekly window.
pub const SCOPE_ALL: &str = "all";
/// The scope an event is logged under when its window does not say which
/// models it covers; such an event never rests an account on its own.
pub const SCOPE_UNKNOWN: &str = "unknown";
/// How long a [`WindowHint`] waits for the `result` it explains — the same
/// window the log uses to call two sightings one hit.
pub const HINT_WINDOW: Duration = Duration::from_secs(10);

/// How long an account rests when nothing said when the limit lifts.
pub const SESSION_REST: Duration = Duration::from_secs(30 * 60);
/// See [`SESSION_REST`].
pub const WEEKLY_REST: Duration = Duration::from_secs(60 * 60);
/// See [`SESSION_REST`].
pub const RATE_REST: Duration = Duration::from_secs(60);
/// See [`SESSION_REST`].
pub const CREDIT_REST: Duration = Duration::from_secs(30 * 60);
/// The first rest an unclassified limit earns, once it has repeated.
pub const OTHER_REST_FLOOR: Duration = Duration::from_secs(60);
/// The longest rest an unclassified limit earns, however often it repeats.
pub const OTHER_REST_CAP: Duration = Duration::from_secs(10 * 60);

/// How long a class of limit rests an account when nothing said for how long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rest {
    /// No rest at all: a one-off `other` is recorded and nothing more.
    Skip,
    /// Rest for this long from now.
    For(Duration),
    /// Rest until somebody clears it or the credential changes.
    Indefinite,
}

/// The default rest for `class`.
///
/// `streak` is how many `other` events for the same account came *immediately
/// before* this one, and only matters to `other`: the first is recorded without
/// a rest (one odd failure is not a pattern), and each repeat after it doubles
/// the rest from [`OTHER_REST_FLOOR`] up to [`OTHER_REST_CAP`].
pub fn default_rest(class: LimitClass, streak: u32) -> Rest {
    match class {
        LimitClass::Session => Rest::For(SESSION_REST),
        LimitClass::Weekly => Rest::For(WEEKLY_REST),
        LimitClass::Rate => Rest::For(RATE_REST),
        LimitClass::Credit => Rest::For(CREDIT_REST),
        LimitClass::Auth => Rest::Indefinite,
        LimitClass::Other if streak == 0 => Rest::Skip,
        LimitClass::Other => {
            // 1, 2, 4, 8 minutes, then the cap. The shift is bounded so a long
            // streak cannot overflow on its way to being capped.
            let factor = 1u32 << (streak - 1).min(8);
            Rest::For((OTHER_REST_FLOOR * factor).min(OTHER_REST_CAP))
        }
    }
}

/// What a failure says about the account it happened under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// Which kind of limit.
    pub class: LimitClass,
    /// `all`, or the model family a weekly window belongs to.
    pub scope: String,
    /// When the limit lifts, epoch milliseconds, if the text or payload said.
    pub until_ms: Option<i64>,
}

// ------------------------------------------------------------ the patterns

/// Every regex this module matches with, compiled once. All of them run over
/// lower-cased text.
struct Patterns {
    /// Context-length failures mention a "limit" too, and are nobody's quota.
    excluded: Regex,
    /// `Claude AI usage limit reached|1790157600` — the older CLI's marker.
    epoch: Regex,
    weekly: Regex,
    /// A weekly limit that names its model family, which is captured.
    named_weekly: Regex,
    session: Regex,
    auth: Regex,
    credit: Regex,
    rate: Regex,
    /// A bare word "limit", for the reset-time and catch-all rules below.
    limit: Regex,
    resets: Regex,
    /// `resets in 115h46m36s`: a reset as a time from now, whose duration is captured.
    resets_in: Regex,
    /// One part of that duration: an amount and its unit.
    duration_part: Regex,
    /// The shape a success-labelled result must have to be read as a limit.
    definitive: Regex,
}

/// A duration's unit as [`Patterns::resets_in`] reads it: Go's `115h46m36s`,
/// and the words too. Longer spellings first, and `ms` before `m`.
const DURATION_UNIT: &str = r"(?:days?|d|hours?|hrs?|h|minutes?|mins?|ms|m|seconds?|secs?|s)";

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let re = |pattern: &str| Regex::new(pattern).expect("a valid limit pattern");
        Patterns {
            excluded: re(r"context|prompt is too long|max_tokens|token limit|input length"),
            epoch: re(r"limit reached\|(\d{10})\b"),
            weekly: re(
                r"weekly (?:usage )?limit|hit your weekly|\b(?:fable|opus|sonnet|haiku) (?:weekly )?limit|weekly (?:fable|opus|sonnet|haiku) limit",
            ),
            named_weekly: re(r"\b(fable|opus|sonnet|haiku) (?:weekly )?limit|\bweekly (fable|opus|sonnet|haiku) limit"),
            session: re(r"session limit|hit your [^\n·.]{0,40}?\blimit\b|usage limit"),
            auth: re(
                r"\b401\b|invalid bearer|oauth access token is invalid|oauth session expired|oauth token has expired|not logged in|authentication|invalid api key|invalid x-api-key|please run /login|\bunauthori[sz]ed\b",
            ),
            credit: re(r"insufficient|balance|credit|billing|payment required|\b402\b|欠费|余额"),
            rate: re(r"rate.?limit|too many requests|\b429\b|overloaded"),
            limit: re(r"\blimits?\b|quota"),
            resets: re(concat!(
                r"\bresets?\s+(?:at\s+|on\s+)?",
                r"(?:(?P<mon>jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?\s+(?P<day>\d{1,2})(?:st|nd|rd|th)?,?\s+(?:at\s+)?)?",
                r"(?P<h>\d{1,2})(?::(?P<m>\d{2}))?\s*(?P<ap>am|pm)?",
                r"(?:\s*\((?P<tz>[^)]+)\))?",
            )),
            resets_in: re(&format!(
                r"\bresets?\s+in\s+(?P<dur>\d+(?:\.\d+)?\s*{DURATION_UNIT}(?:[\s,]*(?:and\s+)?\d+(?:\.\d+)?\s*{DURATION_UNIT})*)\b"
            )),
            duration_part: re(&format!(r"(?P<n>\d+(?:\.\d+)?)\s*(?P<unit>{DURATION_UNIT})")),
            definitive: re(
                r"^(?:api error:\s*|error:\s*)?(?:you(?:'|’)?ve|you have) (?:hit|reached) your [^\n]{0,40}?\blimit\b|limit reached\|\d{10}\b",
            ),
        }
    })
}

// ------------------------------------------------------------ text

/// Which class of limit `text` describes, or `None` for a failure that is not
/// one — including every context-length failure, whatever else it says.
///
/// `status` is the HTTP status the CLI reported beside the text
/// (`api_error_status` on a claude `result`), and only breaks a tie the words
/// could not: a 429 whose wording is new to this module is still a rate limit.
pub fn classify(text: &str, status: Option<u16>) -> Option<LimitClass> {
    let lower = text.to_lowercase();
    let p = patterns();
    if p.excluded.is_match(&lower) {
        return None;
    }
    if p.epoch.is_match(&lower) {
        return Some(if lower.contains("weekly") {
            LimitClass::Weekly
        } else {
            LimitClass::Session
        });
    }
    if p.weekly.is_match(&lower) {
        return Some(LimitClass::Weekly);
    }
    if p.session.is_match(&lower) {
        return Some(LimitClass::Session);
    }
    if p.auth.is_match(&lower) {
        return Some(LimitClass::Auth);
    }
    if p.credit.is_match(&lower) {
        return Some(LimitClass::Credit);
    }
    if p.rate.is_match(&lower) {
        return Some(LimitClass::Rate);
    }
    let limitish = p.limit.is_match(&lower);
    // "Limit reached · resets 5pm" names no window, but a limit with a reset
    // time is a usage window, and the five-hour one is by far the likeliest.
    if limitish && (p.resets.is_match(&lower) || p.resets_in.is_match(&lower)) {
        return Some(LimitClass::Session);
    }
    match status {
        Some(429) => Some(LimitClass::Rate),
        Some(401) => Some(LimitClass::Auth),
        Some(402) => Some(LimitClass::Credit),
        _ if limitish => Some(LimitClass::Other),
        _ => None,
    }
}

/// The scope a limit of `class` covers.
///
/// The whole account, unless this is a weekly limit whose words name a model
/// family (`Opus weekly limit`), in which case that family's window.
fn scope_of(class: LimitClass, lower: &str) -> String {
    if class != LimitClass::Weekly {
        return SCOPE_ALL.to_string();
    }
    patterns()
        .named_weekly
        .captures(lower)
        .and_then(|caps| caps.get(1).or_else(|| caps.get(2)))
        .map(|family| family.as_str().to_string())
        .unwrap_or_else(|| SCOPE_ALL.to_string())
}

/// Read a failure's text: class, scope and — if it says — when it lifts.
///
/// `None` when the text is not a limit. The reset is read against this
/// process' own clock and zone; see [`read_text_at`] for the testable half.
pub fn read_text(text: &str, status: Option<u16>) -> Option<Verdict> {
    read_text_at(text, status, &chrono::Local::now(), local_zone_name())
}

/// [`read_text`] against a given "now" and zone name.
pub fn read_text_at<Tz: TimeZone>(text: &str, status: Option<u16>, now: &DateTime<Tz>, zone: Option<&str>) -> Option<Verdict> {
    let class = classify(text, status)?;
    let lower = text.to_lowercase();
    Some(Verdict {
        class,
        scope: scope_of(class, &lower),
        until_ms: until_in(&lower, now, zone),
    })
}

/// When a limit lifts, by the precedence the contract fixes: the epoch marker,
/// then a `resets <local time>`, then a `resets in <duration>` counted from
/// `now`, then nothing (the caller's default).
fn until_in<Tz: TimeZone>(lower: &str, now: &DateTime<Tz>, zone: Option<&str>) -> Option<i64> {
    let p = patterns();
    if let Some(epoch) = p.epoch.captures(lower).and_then(|caps| caps[1].parse::<i64>().ok()) {
        return Some(epoch * 1000);
    }
    reset_time(lower, now, zone)
        .map(|at| at.timestamp_millis())
        .or_else(|| reset_after(lower).map(|after| now.timestamp_millis().saturating_add(after)))
}

/// How long from now the text's `resets in …` says, in milliseconds.
///
/// Antigravity's own `Resets in 115h46m36s` (Go's duration, so `45m12s`,
/// `2h5m0s`, `30s` and `500ms` too), and the same in words: `resets in 2
/// hours 5 minutes`. A unit it cannot read, `resets in 3 months`, reads as
/// nothing rather than as some other duration.
fn reset_after(lower: &str) -> Option<i64> {
    let p = patterns();
    let duration = p.resets_in.captures(lower)?.name("dur")?.as_str();
    let mut total = 0f64;
    for part in p.duration_part.captures_iter(duration) {
        let amount: f64 = part["n"].parse().ok()?;
        let unit = &part["unit"];
        let millis = match unit.as_bytes()[0] {
            b'd' => 24.0 * 3_600_000.0,
            b'h' => 3_600_000.0,
            b'm' if unit == "ms" => 1.0,
            b'm' => 60_000.0,
            _ => 1_000.0,
        };
        total += amount * millis;
    }
    // A float cast saturates: a duration past `i64` is the far future, not a wrap.
    Some(total as i64)
}

/// The next time the text's `resets …` names, in `now`'s zone.
///
/// `resets 2:30am (Asia/Tokyo)`, `resets 9pm (Asia/Tokyo)`, `resets Sep 20 at
/// 7am (Asia/Tokyo)`, and a 24-hour `resets 14:30`. A bare hour with no am/pm
/// is refused — `resets 5` could as easily be the start of "5 hours". A zone in
/// parentheses that is not `zone` refuses the whole reading: the time would be
/// right in somebody else's clock and wrong in this one's.
fn reset_time<Tz: TimeZone>(lower: &str, now: &DateTime<Tz>, zone: Option<&str>) -> Option<DateTime<Tz>> {
    let caps = patterns().resets.captures(lower)?;
    if let (Some(named), Some(zone)) = (caps.name("tz"), zone) {
        if !named.as_str().trim().eq_ignore_ascii_case(zone.trim()) {
            return None;
        }
    }
    let hour: u32 = caps.name("h")?.as_str().parse().ok()?;
    let minute: u32 = match caps.name("m") {
        Some(m) => m.as_str().parse().ok()?,
        None => 0,
    };
    let hour24 = match caps.name("ap").map(|ap| ap.as_str()) {
        Some("am") if (1..=12).contains(&hour) => hour % 12,
        Some("pm") if (1..=12).contains(&hour) => hour % 12 + 12,
        Some(_) => return None,
        None if caps.name("m").is_some() && hour < 24 => hour,
        None => return None,
    };
    let time = NaiveTime::from_hms_opt(hour24, minute, 0)?;
    let month_day = match (caps.name("mon"), caps.name("day")) {
        (Some(mon), Some(day)) => Some((month_number(mon.as_str())?, day.as_str().parse::<u32>().ok()?)),
        _ => None,
    };
    next_occurrence(now, month_day, time)
}

/// `jan` → 1 … `dec` → 12.
fn month_number(abbrev: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    MONTHS.iter().position(|m| *m == abbrev).map(|index| index as u32 + 1)
}

/// The wall-clock `time` (on `month_day`, when given) nearest after `now`.
///
/// With no date: today's, or tomorrow's once today's has passed — with a
/// minute's grace, so a message read in the very minute it names is not pushed
/// a whole day out. With a date: whichever year puts it closest to now, which
/// is what makes `resets Jan 2` read on the 30th of December land next week
/// rather than eleven months ago.
fn next_occurrence<Tz: TimeZone>(now: &DateTime<Tz>, month_day: Option<(u32, u32)>, time: NaiveTime) -> Option<DateTime<Tz>> {
    let tz = now.timezone();
    let local = now.naive_local();
    let at = |date: NaiveDate| tz.from_local_datetime(&date.and_time(time)).earliest();
    match month_day {
        None => {
            let grace = now.clone() - chrono::Duration::minutes(1);
            (0..=2u64)
                .filter_map(|days| local.date().checked_add_days(chrono::Days::new(days)))
                .filter_map(at)
                .find(|candidate| *candidate > grace)
        }
        Some((month, day)) => [local.year() - 1, local.year(), local.year() + 1]
            .into_iter()
            .filter_map(|year| NaiveDate::from_ymd_opt(year, month, day))
            .filter_map(at)
            .min_by_key(|candidate| (candidate.timestamp_millis() - now.timestamp_millis()).abs()),
    }
}

/// This process' IANA zone name, when it can be known without a zone database.
///
/// `TZ` first — which is what [`chrono::Local`] reads first too — and otherwise
/// the target of `/etc/localtime`, which on macOS and every mainstream Linux is
/// a symlink into a `zoneinfo/` tree named by the zone. Read once.
pub fn local_zone_name() -> Option<&'static str> {
    static ZONE: OnceLock<Option<String>> = OnceLock::new();
    ZONE.get_or_init(|| {
        let after_zoneinfo = |path: &str| path.rsplit_once("zoneinfo/").map(|(_, name)| name.to_string());
        if let Ok(tz) = std::env::var("TZ") {
            let tz = tz.trim().trim_start_matches(':');
            if !tz.is_empty() {
                return Some(after_zoneinfo(tz).unwrap_or_else(|| tz.to_string()));
            }
        }
        let link = std::fs::read_link("/etc/localtime").ok()?;
        after_zoneinfo(&link.to_string_lossy())
    })
    .as_deref()
}

/// Whether a result the CLI labelled a *success* is nevertheless a limit.
///
/// Deliberately far narrower than [`classify`]: a successful turn's text is the
/// model's own answer, and an answer that *discusses* rate limits is not one.
/// So only the CLI's own sentence counts — short, and at the start — and a 429
/// mentioned in prose never does.
pub fn is_definitive(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.chars().count() <= 300 && patterns().definitive.is_match(&trimmed.to_lowercase())
}

/// The line of `text` that best says why, for a rest's `reason`.
///
/// The first line that is itself a limit of `class`, since a stderr tail puts
/// the exit status first and the 401 somewhere below it; else the first line
/// with anything on it.
pub fn reason_line(text: &str, class: LimitClass) -> String {
    let lines = || text.lines().map(str::trim).filter(|line| !line.is_empty());
    let line = lines()
        .find(|line| classify(line, None) == Some(class))
        .or_else(|| lines().next())
        .unwrap_or_default();
    clip(line, 200)
}

/// An epoch in seconds or milliseconds, as milliseconds.
fn epoch_ms(value: &Value) -> Option<i64> {
    let raw = value.as_i64().or_else(|| value.as_f64().map(|f| f as i64))?;
    if raw <= 0 {
        None
    } else if raw > 1_000_000_000_000 {
        Some(raw)
    } else {
        Some(raw * 1000)
    }
}

// ------------------------------------------------------------ payloads

/// A claude `rate_limit_event`'s `rate_limit_info`, when it is a refusal.
///
/// claude writes one of these before nearly every turn, and almost all of them
/// say `status: allowed` — or `allowed_warning` as a window fills up. Neither
/// is a limit, and recording them would bury the one that is. A refusal names
/// its window and when it resets:
///
/// ```text
/// {"status":"rejected","resetsAt":1789534200,"rateLimitType":"five_hour",…}
/// ```
///
/// `five_hour` is the session window and `seven_day*` a weekly one: `seven_day`
/// itself is every model's and scoped to the whole account, and a
/// `seven_day_<family>` window is scoped to that family. A window type this
/// module has never seen is a plain rate limit.
///
/// Any *other* `seven_day_*` window — `seven_day_overage_included` is the one
/// seen so far — covers models its name does not give, so it comes back with a
/// [`WindowHint`] and scope [`SCOPE_UNKNOWN`]: log it, rest nothing, and let the
/// `result` that follows decide (see the module note).
pub fn read_rate_limit_event(info: &Value) -> Option<RateLimitReading> {
    let status = info.get("status").and_then(Value::as_str)?;
    if status.starts_with("allowed") {
        return None;
    }
    let kind = info.get("rateLimitType").and_then(Value::as_str).unwrap_or_default();
    let until_ms = info.get("resetsAt").and_then(epoch_ms);
    let reading = |class: LimitClass, scope: &str, hint: Option<WindowHint>| RateLimitReading {
        verdict: Verdict {
            class,
            scope: scope.to_string(),
            until_ms,
        },
        hint,
    };
    Some(if kind == "five_hour" {
        reading(LimitClass::Session, SCOPE_ALL, None)
    } else if kind == "seven_day" {
        reading(LimitClass::Weekly, SCOPE_ALL, None)
    } else if let Some(suffix) = kind.strip_prefix("seven_day_") {
        match ["fable", "opus", "sonnet", "haiku"].into_iter().find(|family| *family == suffix) {
            Some(family) => reading(LimitClass::Weekly, family, None),
            None => reading(
                LimitClass::Weekly,
                SCOPE_UNKNOWN,
                Some(WindowHint {
                    window: kind.to_string(),
                    resets_at_ms: until_ms,
                }),
            ),
        }
    } else {
        reading(LimitClass::Rate, SCOPE_ALL, None)
    })
}

/// What a refused `rate_limit_event` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitReading {
    /// What to log. Scope [`SCOPE_UNKNOWN`] exactly when `hint` is set.
    pub verdict: Verdict,
    /// Set for a weekly window whose name does not say which models it
    /// covers: the event must not rest the account, and this is what the
    /// session's next `result` borrows its reset time from.
    pub hint: Option<WindowHint>,
}

/// A refused weekly window of unknown scope, held for the `result` after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowHint {
    /// The window's own name, e.g. `seven_day_overage_included`.
    pub window: String,
    /// When it resets, epoch milliseconds, if the event said.
    pub resets_at_ms: Option<i64>,
}

/// Where a session's driver keeps a [`WindowHint`] until its `result` arrives.
///
/// In memory and nowhere else: it lives for ten seconds, and a restart in
/// between loses a reset time, not a fact — the event itself is in the log.
#[derive(Debug, Default)]
pub struct HintSlot(Option<(Instant, WindowHint)>);

impl HintSlot {
    /// Hold `hint`, replacing whatever was held.
    pub fn hold(&mut self, hint: WindowHint, at: Instant) {
        self.0 = Some((at, hint));
    }

    /// The held hint if it is at most [`HINT_WINDOW`] old at `at`; the slot is
    /// emptied either way, because a hint explains one result and no other.
    pub fn take(&mut self, at: Instant) -> Option<WindowHint> {
        let (held, hint) = self.0.take()?;
        (at.saturating_duration_since(held) <= HINT_WINDOW).then_some(hint)
    }
}

/// A `result`'s verdict, with the reset time a [`WindowHint`] held for it.
///
/// Only a weekly result takes it — the hint is a weekly window, and lending
/// three days to a rate limit or an auth failure would be inventing a fact.
/// The result's own scope stands (a family it names, or `all`), and so does a
/// reset time in its own words; the hint only fills a gap the words left.
pub fn with_hint(verdict: Verdict, hint: Option<&WindowHint>) -> Verdict {
    match hint {
        Some(hint) if verdict.class == LimitClass::Weekly && verdict.until_ms.is_none() => Verdict {
            until_ms: hint.resets_at_ms,
            ..verdict
        },
        _ => verdict,
    }
}

/// A codex `turn/completed` with `status: failed`, from its `turn.error`.
///
/// `codexErrorInfo` is read before the words: it is codex's own name for what
/// went wrong, and it names the context-window case outright so the exclusion
/// cannot be missed. The words still decide the rest — a usage limit that says
/// "weekly", a reset time — and anything the code does not settle.
pub fn read_codex_turn_error(error: &Value) -> Option<Verdict> {
    read_codex_turn_error_at(error, &chrono::Local::now(), local_zone_name())
}

/// [`read_codex_turn_error`] against a given "now" and zone name.
pub fn read_codex_turn_error_at<Tz: TimeZone>(error: &Value, now: &DateTime<Tz>, zone: Option<&str>) -> Option<Verdict> {
    let text = codex_error_text(error);
    let (code, status) = codex_error_code(error.get("codexErrorInfo"));
    let structured = match code.as_deref() {
        Some("contextWindowExceeded") | Some("sessionBudgetExceeded") => return None,
        Some("usageLimitExceeded") => Some(LimitClass::Session),
        Some("rateLimitExceeded") | Some("serverOverloaded") => Some(LimitClass::Rate),
        Some("unauthorized") => Some(LimitClass::Auth),
        _ => None,
    };
    let textual = read_text_at(&text, status, now, zone);
    let Some(class) = structured else { return textual };
    let lower = text.to_lowercase();
    // A usage limit the words call weekly is a weekly one; otherwise the code
    // is the class and the words only contribute the reset.
    let class = match (class, textual.as_ref().map(|v| v.class)) {
        (LimitClass::Session, Some(LimitClass::Weekly)) => LimitClass::Weekly,
        _ => class,
    };
    Some(Verdict {
        class,
        scope: scope_of(class, &lower),
        until_ms: until_in(&lower, now, zone),
    })
}

/// The words of a codex turn error: its message and any detail beside it.
fn codex_error_text(error: &Value) -> String {
    if let Some(text) = error.as_str() {
        return text.to_string();
    }
    ["message", "additionalDetails"]
        .iter()
        .filter_map(|key| error.get(*key).and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `codexErrorInfo` as a code and, for its HTTP variants, the upstream status.
fn codex_error_code(info: Option<&Value>) -> (Option<String>, Option<u16>) {
    match info {
        Some(Value::String(code)) => (Some(code.clone()), None),
        Some(Value::Object(map)) => {
            let status = map
                .values()
                .find_map(|inner| inner.get("httpStatusCode").and_then(Value::as_u64))
                .and_then(|status| u16::try_from(status).ok());
            (map.keys().next().cloned(), status)
        }
        _ => (None, None),
    }
}

/// A codex `account/rateLimits/updated`, when it says a limit has been reached.
///
/// codex sends one of these after every model response — a sparse rolling
/// update of the account's windows — so an update that is merely a reading is
/// not an event. One is worth recording when a window stands at 100 %, or
/// codex says outright that a limit or a spend control was reached. The rest
/// lasts until the earliest reset among the full windows; with none given the
/// event is still recorded, and the caller leaves the account unrested.
pub fn read_codex_rate_limits(params: &Value) -> Option<Verdict> {
    let limits = params.get("rateLimits")?;
    let full: Vec<&Value> = ["primary", "secondary"]
        .iter()
        .filter_map(|key| limits.get(*key))
        .filter(|window| window.get("usedPercent").and_then(Value::as_f64).is_some_and(|used| used >= 100.0))
        .collect();
    let reached = limits.get("rateLimitReachedType").and_then(Value::as_str);
    let spend = limits.get("spendControlReached").and_then(Value::as_bool) == Some(true);
    if full.is_empty() && reached.is_none() && !spend {
        return None;
    }
    let class = if spend || reached.is_some_and(|kind| kind.contains("credits")) {
        LimitClass::Credit
    } else {
        LimitClass::Rate
    };
    Some(Verdict {
        class,
        scope: SCOPE_ALL.to_string(),
        until_ms: full.iter().filter_map(|window| window.get("resetsAt").and_then(epoch_ms)).min(),
    })
}

#[cfg(test)]
mod resets_in_tests;
#[cfg(test)]
mod tests;
