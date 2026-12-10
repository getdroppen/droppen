//! Tracking session-only scheduled tasks (`CronCreate`, `/loop`, `CronDelete`,
//! `ScheduleWakeup`) from Claude Code's `stream-json` tool calls and results.
//!
//! Claude Code keeps `CronCreate` / `/loop` jobs and `ScheduleWakeup` timers
//! purely in-memory inside the CLI process and emits no
//! `system:background_tasks_changed` or `system:task_started` events for them.
//! Retiring a resident while any of these are active silently destroys the
//! scheduled work, so the driver tracks them from the main thread's `assistant`
//! `tool_use` and `user` `tool_result` lines (both live and during restart
//! replay).

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime};

use chrono::{Datelike, Local, TimeZone, Timelike};
use serde_json::Value;

/// Safety margin added past `ScheduleWakeup`'s requested `delaySeconds` so
/// timer jitter never retires the resident right before the wakeup fires.
const WAKEUP_SLACK: Duration = Duration::from_secs(30);

/// Claude Code clamps `ScheduleWakeup`'s `delaySeconds` into `[60, 3600]`.
const MIN_WAKEUP_DELAY_SECS: u64 = 60;
const MAX_WAKEUP_DELAY_SECS: u64 = 3600;

/// Safety margin added past a one-shot `CronCreate` job's next scheduled minute
/// so clock/scheduler jitter never retires the resident before the job fires.
const ONE_SHOT_CRON_SLACK: Duration = Duration::from_secs(60);

/// Maximum lifetime of a recurring session-only `CronCreate` job: Claude Code's
/// 7-day auto-expiry plus up to 30 minutes of final-firing jitter (50% of up to
/// an hour / documented 30 min max) and 1 minute slack so the documented
/// "fire one final time" at day 7 is never cut off.
const MAX_RECURRING_CRON_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60 + 31 * 60);

/// Maximum scan horizon when computing the next firing time of a one-shot
/// `CronCreate` job (covers schedules months in the future, up to a leap year).
const ONE_SHOT_SCAN_LIMIT: Duration = Duration::from_secs(366 * 24 * 60 * 60);

/// Upper bound on any single timer wake returned by [`ScheduledTasks::next_expiry`].
const MAX_SLEEP_STEP: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone)]
enum PendingCall {
    CronCreate {
        recurring: bool,
        cron: Option<String>,
    },
    CronDelete {
        id: String,
    },
    CronList,
    ScheduleWakeup {
        delay: Duration,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CronJob {
    /// True when no job id could be extracted from the CLI's `CronCreate`
    /// result and we fell back to keying by `tool_use_id`.
    synthetic: bool,
    /// Human-readable schedule from `tool_use_result.humanSchedule` (or the
    /// raw cron expression if the CLI did not report one), shown alongside the
    /// job id when cancelled on archive.
    schedule: Option<String>,
    /// Monotonic deadline after which this cron job no longer blocks idle
    /// retirement:
    /// * `Some(at)` — next fire + slack for one-shot; 7d + 31m cap for
    ///   recurring jobs.
    /// * `None` — fail-safe when a one-shot schedule's exact firing time could
    ///   not be determined (unparseable expression or no match within 366d);
    ///   kept alive until `CronDelete`, empty `CronList`, or process replacement.
    expires_at: Option<Instant>,
}

/// Active in-process cron jobs and scheduled wakeups observed on one Claude
/// resident's main stream.
#[derive(Debug, Default)]
pub(super) struct ScheduledTasks {
    /// `tool_use` calls awaiting their matching `tool_result`.
    pending: HashMap<String, PendingCall>,
    /// Active session-only cron / `/loop` jobs keyed by job id (falling back
    /// to `tool_use_id` if the CLI output format changes and no id can be
    /// extracted).
    crons: HashMap<String, CronJob>,
    /// Active `ScheduleWakeup` deadline, if any. Cleared ONLY by expiry (never
    /// by unrelated spontaneous turns or replayed user turns).
    wakeup_until: Option<Instant>,
}

impl ScheduledTasks {
    /// Observe one main-thread `assistant` or `user` `stream-json` event.
    ///
    /// Safe to call both on live stdout lines and during cursor-zero restart
    /// replay.
    pub(super) fn observe(&mut self, value: &Value) {
        self.observe_at(value, Instant::now(), SystemTime::now());
    }

    fn observe_at(&mut self, value: &Value, now: Instant, wall_now: SystemTime) {
        match value.get("type").and_then(Value::as_str) {
            Some("assistant") => self.observe_assistant(value),
            Some("user") => self.observe_user(value, now, wall_now),
            _ => {}
        }
    }

    fn observe_assistant(&mut self, value: &Value) {
        let Some(blocks) = value.pointer("/message/content").and_then(Value::as_array) else {
            return;
        };
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let Some(id) = block.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(name) = block.get("name").and_then(Value::as_str) else {
                continue;
            };
            let input = block.get("input");
            match name {
                "CronCreate" => {
                    let recurring = input
                        .and_then(|i| i.get("recurring"))
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let cron = input
                        .and_then(|i| i.get("cron"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    self.pending.insert(id.to_string(), PendingCall::CronCreate { recurring, cron });
                }
                "CronDelete" => {
                    if let Some(job_id) = input
                        .and_then(|i| i.get("id").or_else(|| i.get("jobId")).or_else(|| i.get("job_id")))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        self.pending.insert(
                            id.to_string(),
                            PendingCall::CronDelete { id: job_id.to_string() },
                        );
                    }
                }
                "CronList" => {
                    self.pending.insert(id.to_string(), PendingCall::CronList);
                }
                "ScheduleWakeup" => {
                    let secs = input
                        .and_then(|i| i.get("delaySeconds").or_else(|| i.get("delay_seconds")))
                        .and_then(|v| v.as_u64().or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f.ceil() as u64)));
                    if let Some(secs) = secs {
                        // Match Claude Code's `[60, 3600]` second clamping so a
                        // small `delaySeconds` never expires early under short
                        // idle grace periods, and residency stays bounded.
                        let clamped = secs.clamp(MIN_WAKEUP_DELAY_SECS, MAX_WAKEUP_DELAY_SECS);
                        self.pending.insert(
                            id.to_string(),
                            PendingCall::ScheduleWakeup {
                                delay: Duration::from_secs(clamped),
                            },
                        );
                    }
                }
                _ => {}
            }
        }
    }

    fn observe_user(&mut self, value: &Value, now: Instant, wall_now: SystemTime) {
        let Some(blocks) = value.pointer("/message/content").and_then(Value::as_array) else {
            return;
        };
        let line_ts = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_system_time);
        let structured = value.get("tool_use_result");

        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(tool_use_id) = block.get("tool_use_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(call) = self.pending.remove(tool_use_id) else {
                continue;
            };
            if block.get("is_error").and_then(Value::as_bool).unwrap_or(false) {
                continue;
            }
            let text = tool_result_text(block.get("content"));
            match call {
                PendingCall::CronCreate { recurring, cron } => {
                    let base_wall = line_ts.unwrap_or(wall_now);
                    let target_wall: Option<SystemTime> = if recurring {
                        Some(base_wall + MAX_RECURRING_CRON_LIFETIME)
                    } else {
                        let explicit = extract_next_run_time(structured, &text);
                        let base_local: chrono::DateTime<Local> = base_wall.into();
                        let computed: Option<SystemTime> = cron
                            .as_deref()
                            .and_then(|expr| next_cron_fire(expr, base_local))
                            .map(Into::into);
                        // L-1: take the later of CLI-reported `nextFireAt` and
                        // our cron computation so neither a stale/earlier text
                        // timestamp nor a timezone quirk can expire early.
                        match (explicit, computed) {
                            (Some(a), Some(b)) => Some(a.max(b) + ONE_SHOT_CRON_SLACK),
                            (Some(t), None) | (None, Some(t)) => Some(t + ONE_SHOT_CRON_SLACK),
                            (None, None) => {
                                tracing::warn!(
                                    cron_bytes = cron.as_deref().map(str::len),
                                    "cannot compute one-shot CronCreate firing time; failing safe by keeping resident alive until CronDelete or empty CronList"
                                );
                                None
                            }
                        }
                    };
                    let (job_id, synthetic) = match extract_cron_id(structured, &text) {
                        Some(id) => (id, false),
                        None => (tool_use_id.to_string(), true),
                    };
                    let schedule = extract_human_schedule(structured)
                        .or_else(|| cron.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string));
                    match target_wall {
                        Some(target) => {
                            if let Ok(remaining) = target.duration_since(wall_now) {
                                if !remaining.is_zero() {
                                    self.crons.insert(
                                        job_id,
                                        CronJob {
                                            synthetic,
                                            schedule,
                                            expires_at: Some(now + remaining),
                                        },
                                    );
                                }
                            }
                        }
                        None => {
                            self.crons.insert(
                                job_id,
                                CronJob {
                                    synthetic,
                                    schedule,
                                    expires_at: None,
                                },
                            );
                        }
                    }
                }
                PendingCall::CronDelete { id } => {
                    if self.crons.remove(&id).is_none() && self.crons.len() == 1 {
                        // If `CronCreate` fell back to a synthetic key because
                        // the CLI output wording changed, clear that single
                        // synthetic entry when `CronDelete` succeeds.
                        let synthetic_key = self
                            .crons
                            .iter()
                            .next()
                            .filter(|(_, job)| job.synthetic)
                            .map(|(k, _)| k.clone());
                        if let Some(key) = synthetic_key {
                            self.crons.remove(&key);
                        }
                    }
                }
                PendingCall::CronList => {
                    if is_empty_cron_list(structured, &text) {
                        self.crons.clear();
                    }
                }
                PendingCall::ScheduleWakeup { delay } => {
                    let remaining = match line_ts {
                        Some(ts) => {
                            let target = ts + delay + WAKEUP_SLACK;
                            // None when already elapsed before replay.
                            target.duration_since(wall_now).ok()
                        }
                        None => Some(delay + WAKEUP_SLACK),
                    };
                    if let Some(rem) = remaining {
                        let candidate = now + rem;
                        self.wakeup_until = Some(match self.wakeup_until {
                            Some(existing) => existing.max(candidate),
                            None => candidate,
                        });
                    }
                }
            }
        }
    }

    /// Remove crons and wakeups whose deadlines have already elapsed at `now`.
    pub(super) fn prune_expired(&mut self, now: Instant) {
        self.crons.retain(|_, job| job.expires_at.is_none_or(|until| now < until));
        if self.wakeup_until.is_some_and(|until| now >= until) {
            self.wakeup_until = None;
        }
    }

    /// Clear all tracked scheduled work (called when the process is replaced
    /// via `relink` or retired on archive, since session-only crons and wakeups
    /// live only in the old process's memory).
    pub(super) fn clear(&mut self) {
        self.pending.clear();
        self.crons.clear();
        self.wakeup_until = None;
    }

    /// Human-readable descriptions of active in-session scheduled tasks at
    /// `now` (sorted cron entries formatted as `"<id> (<humanSchedule>)"` when
    /// available, plus `"scheduled wakeup"` when active).
    pub(super) fn active_descriptions(&self, now: Instant) -> Vec<String> {
        let mut entries: Vec<(&String, &CronJob)> = self
            .crons
            .iter()
            .filter(|(_, job)| job.expires_at.is_none_or(|until| now < until))
            .collect();
        entries.sort_by(|(a, _), (b, _)| a.cmp(b));
        let mut out: Vec<String> = entries
            .into_iter()
            .map(|(id, job)| match &job.schedule {
                Some(sched) => format!("{id} ({sched})"),
                None => id.clone(),
            })
            .collect();
        if self.wakeup_until.is_some_and(|until| now < until) {
            out.push("scheduled wakeup".to_string());
        }
        out
    }

    /// Whether any active cron job or unexpired `ScheduleWakeup` must keep the
    /// resident process alive at `now`.
    pub(super) fn has_active(&self, now: Instant) -> bool {
        self.crons.values().any(|job| job.expires_at.is_none_or(|until| now < until))
            || self.wakeup_until.is_some_and(|until| now < until)
    }

    /// Next instant when all currently tracked scheduled work will have expired
    /// (clamped per step to [`MAX_SLEEP_STEP`]), so the driver's event loop
    /// wakes promptly to start the full idle grace period once the last active
    /// cron or wakeup finishes. Returns `None` if any active cron is fail-safe
    /// (no finite expiry).
    pub(super) fn next_expiry(&self, now: Instant) -> Option<Instant> {
        if self.crons.values().any(|job| job.expires_at.is_none()) {
            return None;
        }
        let latest = self
            .crons
            .values()
            .filter_map(|job| job.expires_at)
            .chain(self.wakeup_until)
            .filter(|&until| now < until)
            .max()?;
        Some(latest.min(now + MAX_SLEEP_STEP))
    }

    #[cfg(test)]
    pub(super) fn cron_count(&self, now: Instant) -> usize {
        self.crons
            .values()
            .filter(|job| job.expires_at.is_none_or(|until| now < until))
            .count()
    }
}

/// Compute the next local wall-clock firing time strictly after `after` for a
/// standard 5-field cron expression (`minute hour dom month dow`) or standard
/// macro (`@hourly`, `@daily`, `@midnight`, `@weekly`, `@monthly`, `@yearly`,
/// `@annually`), scanning up to [`ONE_SHOT_SCAN_LIMIT`] (366 days).
fn next_cron_fire(expr: &str, after: chrono::DateTime<Local>) -> Option<chrono::DateTime<Local>> {
    let expanded = match expr.trim().to_ascii_lowercase().as_str() {
        "@hourly" => "0 * * * *",
        "@daily" | "@midnight" => "0 0 * * *",
        "@weekly" => "0 0 * * 0",
        "@monthly" => "0 0 1 * *",
        "@yearly" | "@annually" => "0 0 1 1 *",
        _ => expr.trim(),
    };
    let fields: Vec<&str> = expanded.split_whitespace().collect();
    if fields.len() != 5 {
        return None;
    }
    let minutes = parse_cron_field(fields[0], 0, 59, CronFieldKind::Numeric)?;
    let hours = parse_cron_field(fields[1], 0, 23, CronFieldKind::Numeric)?;
    let dom_wild = fields[2] == "*";
    let doms = parse_cron_field(fields[2], 1, 31, CronFieldKind::Numeric)?;
    let months = parse_cron_field(fields[3], 1, 12, CronFieldKind::Month)?;
    let dow_wild = fields[4] == "*";
    let dows = parse_cron_field(fields[4], 0, 6, CronFieldKind::Dow)?;

    // Start on the next whole minute strictly after `after`.
    let base_secs = after.timestamp();
    let start_secs = base_secs - base_secs.rem_euclid(60) + 60;
    let limit_secs = base_secs.saturating_add(ONE_SHOT_SCAN_LIMIT.as_secs() as i64);

    let mut ts = start_secs;
    while ts <= limit_secs {
        let Some(dt) = Local.timestamp_opt(ts, 0).single() else {
            ts += 60;
            continue;
        };
        let month = dt.month() as u8;
        if !months[month as usize] {
            let mins_left = (23 - dt.hour()) * 60 + (60 - dt.minute());
            ts += (mins_left.max(1) as i64) * 60;
            continue;
        }
        let dom = dt.day() as u8;
        let dow = dt.weekday().num_days_from_sunday() as u8;
        let day_match = if dom_wild && dow_wild {
            true
        } else if dom_wild {
            dows[dow as usize]
        } else if dow_wild {
            doms[dom as usize]
        } else {
            // Standard Vixie cron: if both dom and dow are restricted, either matches.
            doms[dom as usize] || dows[dow as usize]
        };
        if !day_match {
            // Jump to the start of the next day (or +1h near DST boundaries).
            let mins_left = (23 - dt.hour()) * 60 + (60 - dt.minute());
            ts += (mins_left.max(1) as i64) * 60;
            continue;
        }
        let hour = dt.hour() as u8;
        if !hours[hour as usize] {
            let mins_left = 60 - dt.minute();
            ts += (mins_left.max(1) as i64) * 60;
            continue;
        }
        let minute = dt.minute() as u8;
        if minutes[minute as usize] {
            return Some(dt);
        }
        ts += 60;
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CronFieldKind {
    Numeric,
    Month,
    Dow,
}

fn parse_cron_atom(raw: &str, kind: CronFieldKind) -> Option<u8> {
    if let Ok(v) = raw.parse::<u8>() {
        return Some(v);
    }
    match kind {
        CronFieldKind::Numeric => None,
        CronFieldKind::Month => match raw.to_ascii_uppercase().as_str() {
            "JAN" => Some(1),
            "FEB" => Some(2),
            "MAR" => Some(3),
            "APR" => Some(4),
            "MAY" => Some(5),
            "JUN" => Some(6),
            "JUL" => Some(7),
            "AUG" => Some(8),
            "SEP" => Some(9),
            "OCT" => Some(10),
            "NOV" => Some(11),
            "DEC" => Some(12),
            _ => None,
        },
        CronFieldKind::Dow => match raw.to_ascii_uppercase().as_str() {
            "SUN" => Some(0),
            "MON" => Some(1),
            "TUE" => Some(2),
            "WED" => Some(3),
            "THU" => Some(4),
            "FRI" => Some(5),
            "SAT" => Some(6),
            _ => None,
        },
    }
}

fn parse_cron_field(raw: &str, min: u8, max: u8, kind: CronFieldKind) -> Option<Vec<bool>> {
    let mut allowed = vec![false; (max as usize) + 1];
    let parse_max = if kind == CronFieldKind::Dow { 7 } else { max };
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let (range_part, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                let s = rhs.parse::<u8>().ok()?;
                if s == 0 {
                    return None;
                }
                (lhs, s)
            }
            None => (part, 1),
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let lo = parse_cron_atom(a.trim(), kind)?;
            let hi = parse_cron_atom(b.trim(), kind)?;
            if lo < min || hi > parse_max || lo > hi {
                return None;
            }
            (lo, hi)
        } else {
            let v = parse_cron_atom(range_part.trim(), kind)?;
            if v < min || v > parse_max {
                return None;
            }
            if part.contains('/') {
                (v, max)
            } else {
                (v, v)
            }
        };
        let mut cur = start;
        while cur <= end {
            let slot = if kind == CronFieldKind::Dow && cur == 7 { 0 } else { cur };
            allowed[slot as usize] = true;
            match cur.checked_add(step) {
                Some(next) => cur = next,
                None => break,
            }
        }
    }
    allowed.iter().any(|&b| b).then_some(allowed)
}

/// Extract an explicit next firing timestamp reported by Claude Code's
/// `CronCreate` tool result:
/// - numeric `nextFireAt` / `nextRun` in `tool_use_result` (Claude Code emits
///   epoch milliseconds as a JSON number, possibly float),
/// - RFC3339 string in those fields, or
/// - the latest RFC3339 timestamp present in the result text.
fn extract_next_run_time(structured: Option<&Value>, text: &str) -> Option<SystemTime> {
    if let Some(obj) = structured.and_then(Value::as_object) {
        for key in ["nextFireAt", "next_fire_at", "nextRun", "next_run", "nextRunAt", "next_run_at"] {
            if let Some(val) = obj.get(key) {
                if let Some(ts) = parse_epoch_number(val) {
                    return Some(ts);
                }
                if let Some(ts) = val.as_str().and_then(parse_rfc3339_system_time) {
                    return Some(ts);
                }
            }
        }
    }
    let mut latest: Option<SystemTime> = None;
    for token in text.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '.' | ';' | '"' | '\'' | '`'));
        if cleaned.len() >= 20 && cleaned.contains('T') {
            if let Some(ts) = parse_rfc3339_system_time(cleaned) {
                latest = Some(match latest {
                    Some(prev) => prev.max(ts),
                    None => ts,
                });
            }
        }
    }
    latest
}

fn parse_epoch_number(val: &Value) -> Option<SystemTime> {
    let raw = val.as_f64()?;
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    // Values >= 1e12 are epoch milliseconds (e.g. 1764600540000.0 from Claude
    // Code's JS Date.now()); values in [1e9, 1e12) are epoch seconds.
    let secs = if raw >= 1_000_000_000_000.0 {
        raw / 1_000.0
    } else if raw >= 1_000_000_000.0 {
        raw
    } else {
        return None;
    };
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs_f64(secs))
}

fn extract_human_schedule(structured: Option<&Value>) -> Option<String> {
    let obj = structured?.as_object()?;
    for key in ["humanSchedule", "human_schedule"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            return Some(s.to_string());
        }
    }
    None
}

fn tool_result_text(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    if let Some(arr) = content.as_array() {
        let mut out = String::new();
        for item in arr {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
        }
        return out;
    }
    String::new()
}

fn extract_cron_id_from_obj(value: &Value) -> Option<String> {
    let obj = value.as_object()?;
    for key in ["id", "jobId", "job_id", "cronId", "taskId"] {
        if let Some(id) = obj.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            return Some(id.to_string());
        }
    }
    None
}

fn extract_cron_id(structured: Option<&Value>, text: &str) -> Option<String> {
    if let Some(id) = structured.and_then(extract_cron_id_from_obj) {
        return Some(id);
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(text.trim()) {
        if let Some(id) = extract_cron_id_from_obj(&parsed) {
            return Some(id);
        }
    }
    let lower = text.to_ascii_lowercase();
    for marker in ["job id:", "job id ", "job ", "id:", "id="] {
        let mut search_from = 0;
        while let Some(pos) = lower[search_from..].find(marker) {
            let after = search_from + pos + marker.len();
            let rest = text[after..].trim_start();
            let candidate = rest
                .trim_start_matches(['`', '"', '\'', '('])
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
                .next()
                .unwrap_or("");
            if is_plausible_job_id(candidate) {
                return Some(candidate.to_string());
            }
            search_from = after;
        }
    }
    None
}

fn is_plausible_job_id(token: &str) -> bool {
    if token.len() < 4 || token.len() > 64 {
        return false;
    }
    let lower = token.to_ascii_lowercase();
    !matches!(
        lower.as_str(),
        "with"
            | "that"
            | "this"
            | "from"
            | "will"
            | "when"
            | "runs"
            | "only"
            | "once"
            | "every"
            | "cron"
            | "loop"
            | "task"
            | "scheduled"
            | "recurring"
            | "session"
            | "created"
            | "active"
            | "none"
    )
}

fn is_empty_cron_list(structured: Option<&Value>, text: &str) -> bool {
    if let Some(arr) = structured.and_then(Value::as_array) {
        return arr.is_empty();
    }
    if let Some(arr) = structured.and_then(|v| v.get("jobs")).and_then(Value::as_array) {
        return arr.is_empty();
    }
    let lower = text.trim().to_ascii_lowercase();
    lower == "[]"
        || lower.contains("no scheduled")
        || lower.contains("no active cron")
        || lower.contains("no active job")
        || lower.contains("0 scheduled")
}

pub(super) fn parse_rfc3339_system_time(raw: &str) -> Option<SystemTime> {
    let dt = chrono::DateTime::parse_from_rfc3339(raw.trim()).ok()?;
    let secs = dt.timestamp();
    if secs < 0 {
        return None;
    }
    Some(SystemTime::UNIX_EPOCH + Duration::new(secs as u64, dt.timestamp_subsec_nanos()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cron_create_blocks_until_cron_delete_or_seven_day_cap() {
        let mut sched = ScheduledTasks::default();
        let now = Instant::now();
        let wall = SystemTime::now();
        assert!(!sched.has_active(now));

        sched.observe_at(
            &json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_cron1",
                        "name": "CronCreate",
                        "input": { "cron": "*/5 * * * *", "prompt": "check", "recurring": true }
                    }]
                }
            }),
            now,
            wall,
        );
        // Not active until tool_result confirms creation succeeded.
        assert!(!sched.has_active(now));

        sched.observe_at(
            &json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "toolu_cron1",
                        "is_error": false,
                        "content": "Scheduled recurring job cron_ab12cd (*/5 * * * *). Session-only (not written to disk, dies when Claude exits)."
                    }]
                }
            }),
            now,
            wall,
        );
        assert!(sched.has_active(now));
        assert_eq!(sched.cron_count(now), 1);
        assert!(sched.next_expiry(now).is_some(), "recurring crons have a bounded 7-day + jitter auto-expiry");
        assert!(
            sched.has_active(now + Duration::from_secs(7 * 24 * 60 * 60 + 25 * 60)),
            "L-a: recurring cron must remain active past 7d + 25m to cover its final firing and jitter"
        );
        assert!(sched.has_active(now + MAX_RECURRING_CRON_LIFETIME - Duration::from_secs(1)));
        assert!(!sched.has_active(now + MAX_RECURRING_CRON_LIFETIME + Duration::from_secs(1)));

        // Deleting the job clears it immediately.
        sched.observe_at(
            &json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_del1",
                        "name": "CronDelete",
                        "input": { "id": "cron_ab12cd" }
                    }]
                }
            }),
            now,
            wall,
        );
        sched.observe_at(
            &json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "toolu_del1",
                        "is_error": false,
                        "content": "Deleted job cron_ab12cd"
                    }]
                }
            }),
            now,
            wall,
        );
        assert!(!sched.has_active(now));
        assert_eq!(sched.cron_count(now), 0);
    }

    #[test]
    fn m4_one_shot_cron_expires_after_scheduled_fire_plus_slack() {
        let mut sched = ScheduledTasks::default();
        let now = Instant::now();
        // Fixed wall clock: pick a timestamp and schedule a one-shot 5 minutes ahead.
        let base_local = Local.with_ymd_and_hms(2026, 6, 15, 10, 0, 0).single().expect("valid local time");
        let base_wall: SystemTime = base_local.into();
        let expr = format!("{} {} {} {} *", 5, 10, 15, 6);

        sched.observe_at(
            &json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_once",
                        "name": "CronCreate",
                        "input": { "cron": expr, "prompt": "remind me", "recurring": false }
                    }]
                }
            }),
            now,
            base_wall,
        );
        sched.observe_at(
            &json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "toolu_once",
                        "is_error": false,
                        "content": "{\"id\":\"once_1234\"}"
                    }]
                }
            }),
            now,
            base_wall,
        );

        assert!(sched.has_active(now));
        assert!(sched.has_active(now + Duration::from_secs(5 * 60)), "still active at scheduled minute");
        assert!(
            !sched.has_active(now + Duration::from_secs(5 * 60) + ONE_SHOT_CRON_SLACK + Duration::from_secs(1)),
            "one-shot cron must auto-expire after scheduled fire + slack"
        );
        assert!(sched.next_expiry(now).is_some());
    }

    #[test]
    fn errored_cron_create_does_not_activate() {
        let mut sched = ScheduledTasks::default();
        let now = Instant::now();
        sched.observe(&json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "toolu_bad", "name": "CronCreate", "input": { "cron": "invalid" } }] }
        }));
        sched.observe(&json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_bad", "is_error": true, "content": "invalid cron" }] }
        }));
        assert!(!sched.has_active(now));
    }

    #[test]
    fn cron_create_fallback_id_and_cron_list_empty_reset() {
        let mut sched = ScheduledTasks::default();
        let now = Instant::now();
        sched.observe(&json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "toolu_anon", "name": "CronCreate", "input": { "cron": "0 * * * *" } }] }
        }));
        sched.observe(&json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_anon", "is_error": false, "content": "ok" }] }
        }));
        assert!(sched.has_active(now));

        // Empty CronList clears any tracked crons.
        sched.observe(&json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "toolu_list", "name": "CronList", "input": {} }] }
        }));
        sched.observe(&json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_list", "is_error": false, "content": "No scheduled jobs." }] }
        }));
        assert!(!sched.has_active(now));
    }

    #[test]
    fn h2_and_l5_schedule_wakeup_clamps_to_cli_bounds_and_expires_only_at_deadline() {
        let mut sched = ScheduledTasks::default();
        let now = Instant::now();
        let wall = SystemTime::now();

        // L5: small delay (10s) is clamped up to Claude Code's 60s minimum.
        sched.observe_at(
            &json!({
                "type": "assistant",
                "message": { "content": [{ "type": "tool_use", "id": "toolu_w_small", "name": "ScheduleWakeup", "input": { "delaySeconds": 10, "reason": "poll" } }] }
            }),
            now,
            wall,
        );
        sched.observe_at(
            &json!({
                "type": "user",
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_w_small", "is_error": false, "content": "Next wakeup scheduled (in 60s)" }] }
            }),
            now,
            wall,
        );
        assert!(sched.has_active(now + Duration::from_secs(60)));
        assert!(!sched.has_active(now + Duration::from_secs(60) + WAKEUP_SLACK + Duration::from_secs(1)));

        // Upper clamp: delay above 3600s is clamped to 3600s.
        sched.observe_at(
            &json!({
                "type": "assistant",
                "message": { "content": [{ "type": "tool_use", "id": "toolu_w_big", "name": "ScheduleWakeup", "input": { "delaySeconds": 99_999 } }] }
            }),
            now,
            wall,
        );
        sched.observe_at(
            &json!({
                "type": "user",
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_w_big", "is_error": false, "content": "Next wakeup scheduled" }] }
            }),
            now,
            wall,
        );
        assert!(sched.has_active(now + Duration::from_secs(3600)));
        assert!(!sched.has_active(now + Duration::from_secs(3600) + WAKEUP_SLACK + Duration::from_secs(1)));
    }

    #[test]
    fn replayed_expired_schedule_wakeup_is_ignored() {
        let mut sched = ScheduledTasks::default();
        let now = Instant::now();
        let wall = SystemTime::now();
        sched.observe_at(
            &json!({
                "type": "assistant",
                "message": { "content": [{ "type": "tool_use", "id": "toolu_old", "name": "ScheduleWakeup", "input": { "delaySeconds": 60 } }] }
            }),
            now,
            wall,
        );
        sched.observe_at(
            &json!({
                "type": "user",
                "timestamp": "2020-01-01T00:00:00Z",
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_old", "is_error": false, "content": "Next wakeup scheduled" }] }
            }),
            now,
            wall,
        );
        assert!(!sched.has_active(now), "wakeup whose timestamp + delay already elapsed must not block");
    }

    #[test]
    fn n2_and_ld_one_shot_cron_beyond_7d_named_fields_dow_range_7_and_unparseable_fail_safe() {
        let now = Instant::now();
        let base_local = Local.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).single().expect("valid local time");
        let base_wall: SystemTime = base_local.into();

        // 1. One-shot scheduled 8 days in the future (June 9 at 14:30) MUST stay active
        //    past 24h AND past 7 days, expiring only after June 9 14:30 + slack!
        let mut sched = ScheduledTasks::default();
        sched.observe_at(
            &json!({
                "type": "assistant",
                "message": { "content": [{ "type": "tool_use", "id": "tu-8d", "name": "CronCreate", "input": { "cron": "30 14 9 JUN *", "recurring": false } }] }
            }),
            now,
            base_wall,
        );
        sched.observe_at(
            &json!({
                "type": "user",
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu-8d", "is_error": false, "content": "{\"id\":\"cron_8d\"}" }] }
            }),
            now,
            base_wall,
        );
        assert!(sched.has_active(now + Duration::from_secs(25 * 3600)), "N2: must NOT expire at 24h");
        assert!(sched.has_active(now + Duration::from_secs(8 * 24 * 3600)), "N2: must stay active past 7d until day 8 14:30");
        assert!(
            !sched.has_active(now + Duration::from_secs(8 * 24 * 3600 + 5 * 3600)),
            "N2: must expire after the real day-8 firing time + slack"
        );

        // 2. L-d: named weekday (`0 9 * * MON`) and dow range ending in 7 (`0 9 * * 1-7`) parse cleanly.
        assert!(next_cron_fire("0 9 * * MON", base_local).is_some(), "MON must parse");
        assert!(next_cron_fire("0 9 * * 1-7", base_local).is_some(), "L-d: 1-7 dow range must parse");
        assert!(next_cron_fire("0 9 * * 5-7", base_local).is_some(), "L-d: 5-7 dow range must parse");
        assert!(next_cron_fire("@daily", base_local).is_some(), "@daily macro must parse");

        // 3. Explicit RFC3339 nextRun in tool_result is honoured directly (e.g. 45 days ahead).
        let mut explicit = ScheduledTasks::default();
        explicit.observe_at(
            &json!({
                "type": "assistant",
                "message": { "content": [{ "type": "tool_use", "id": "tu-exp", "name": "CronCreate", "input": { "cron": "custom-future", "recurring": false } }] }
            }),
            now,
            base_wall,
        );
        let forty_five_days = base_wall + Duration::from_secs(45 * 24 * 3600);
        let iso_45 = chrono::DateTime::<chrono::Utc>::from(forty_five_days).to_rfc3339();
        explicit.observe_at(
            &json!({
                "type": "user",
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu-exp", "is_error": false, "content": format!("Scheduled cron_exp (next run {iso_45})") }] }
            }),
            now,
            base_wall,
        );
        assert!(explicit.has_active(now + Duration::from_secs(44 * 24 * 3600)));
        assert!(!explicit.has_active(now + Duration::from_secs(45 * 24 * 3600) + ONE_SHOT_CRON_SLACK + Duration::from_secs(2)));

        // 4. N2 fail-safe: completely unparseable one-shot cron with no nextRun stays active
        //    indefinitely (NOT dropped at 24h) until CronDelete or empty CronList.
        let mut unparseable = ScheduledTasks::default();
        unparseable.observe_at(
            &json!({
                "type": "assistant",
                "message": { "content": [{ "type": "tool_use", "id": "tu-unk", "name": "CronCreate", "input": { "cron": "every full moon", "recurring": false } }] }
            }),
            now,
            base_wall,
        );
        unparseable.observe_at(
            &json!({
                "type": "user",
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu-unk", "is_error": false, "content": "{\"id\":\"cron_unk\"}" }] }
            }),
            now,
            base_wall,
        );
        assert!(
            unparseable.has_active(now + Duration::from_secs(30 * 24 * 3600)),
            "N2: unparseable one-shot cron must fail safe and NEVER expire at 24h"
        );
        assert_eq!(unparseable.next_expiry(now), None);
        assert_eq!(
            unparseable.active_descriptions(now),
            vec!["cron_unk (every full moon)".to_string()]
        );

        // 5. L-1 & L-6: real Claude Code CLI `tool_use_result` with numeric
        //    epoch-ms float `nextFireAt` and `humanSchedule` (plus `max(explicit, computed)`).
        let mut real_cli = ScheduledTasks::default();
        real_cli.observe_at(
            &json!({
                "type": "assistant",
                "message": { "content": [{ "type": "tool_use", "id": "tu-real", "name": "CronCreate", "input": { "cron": "*/3 * * * *", "recurring": false } }] }
            }),
            now,
            base_wall,
        );
        let thirty_days_ms = (base_wall + Duration::from_secs(30 * 24 * 3600))
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            * 1000.0;
        real_cli.observe_at(
            &json!({
                "type": "user",
                "tool_use_result": {
                    "durable": false,
                    "humanSchedule": "Every 3 minutes",
                    "id": "c7a04183",
                    "nextFireAt": thirty_days_ms,
                    "recurring": false
                },
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu-real", "is_error": false, "content": "Scheduled job c7a04183 (Every 3 minutes). Next run: Dec 1 11:49pm." }] }
            }),
            now,
            base_wall,
        );
        assert!(
            real_cli.has_active(now + Duration::from_secs(29 * 24 * 3600)),
            "L-1: numeric epoch-ms nextFireAt must be parsed and honoured via max(explicit, computed)"
        );
        assert!(!real_cli.has_active(now + Duration::from_secs(30 * 24 * 3600) + ONE_SHOT_CRON_SLACK + Duration::from_secs(2)));
        assert_eq!(
            real_cli.active_descriptions(now),
            vec!["c7a04183 (Every 3 minutes)".to_string()],
            "L-6: active_descriptions must include humanSchedule"
        );
    }

    /// A one-shot cron this module cannot read is logged by its length: the
    /// expression is whatever the model wrote, and the log is a file people
    /// paste into bug reports.
    #[test]
    fn an_unreadable_one_shot_cron_is_logged_by_its_length_only() {
        const CRON: &str = "a synthetic sentence where a cron belongs";
        let capture = crate::resident::tests::Capture::start();
        let mut sched = ScheduledTasks::default();
        let now = Instant::now();
        let wall = SystemTime::now();

        sched.observe_at(
            &json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_odd1",
                        "name": "CronCreate",
                        "input": { "cron": CRON, "prompt": "check", "recurring": false }
                    }]
                }
            }),
            now,
            wall,
        );
        sched.observe_at(
            &json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "toolu_odd1",
                        "is_error": false,
                        "content": "Scheduled one-shot job cron_odd1."
                    }]
                }
            }),
            now,
            wall,
        );

        let text = capture.logs.text();
        assert!(!text.contains("synthetic"), "{text}");
        assert!(
            text.lines().any(|line| line.contains("cannot compute one-shot CronCreate firing time")
                && line.contains(&format!("cron_bytes={}", CRON.len()))),
            "{text}"
        );
    }
}
