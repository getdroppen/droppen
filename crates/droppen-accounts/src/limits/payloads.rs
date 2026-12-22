//! Limits read out of structured JSON: a claude `rate_limit_event`, a codex
//! turn error, and codex's rate-limit updates; and [`WindowHint`], which some
//! events leave for the `result` that follows. Why they do is in the note of
//! [`super`], under "A weekly window that does not say whose it is".

use std::time::Instant;

use chrono::{DateTime, TimeZone};
use droppen_sessions::account::LimitClass;
use serde_json::Value;

use super::{local_zone_name, read_text_at, scope_of, until_in, Verdict, HINT_WINDOW, SCOPE_ALL, SCOPE_UNKNOWN};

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
