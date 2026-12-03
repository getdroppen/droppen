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

/// Maximum lifetime of a session-only `CronCreate` job (7 days, matching
/// Claude Code's own auto-expiry for recurring session crons).
const MAX_CRON_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Fallback lifetime for a one-shot `CronCreate` whose cron expression could
/// not be parsed.
const ONE_SHOT_FALLBACK_TTL: Duration = Duration::from_secs(24 * 60 * 60);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CronJob {
    /// True when no job id could be extracted from the CLI's `CronCreate`
    /// result and we fell back to keying by `tool_use_id`.
    synthetic: bool,
    /// Monotonic deadline after which this cron job no longer blocks idle
    /// retirement (next fire + slack for one-shot; 7-day auto-expiry cap for
    /// recurring jobs).
    expires_at: Instant,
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
                    let target_wall = if recurring {
                        base_wall + MAX_CRON_LIFETIME
                    } else {
                        let base_local: chrono::DateTime<Local> = base_wall.into();
                        match cron.as_deref().and_then(|expr| next_cron_fire(expr, base_local)) {
                            Some(fire_local) => {
                                let fire_wall: SystemTime = fire_local.into();
                                let with_slack = fire_wall + ONE_SHOT_CRON_SLACK;
                                let cap = base_wall + MAX_CRON_LIFETIME;
                                with_slack.min(cap)
                            }
                            None => base_wall + ONE_SHOT_FALLBACK_TTL,
                        }
                    };
                    if let Ok(remaining) = target_wall.duration_since(wall_now) {
                        if !remaining.is_zero() {
                            let (job_id, synthetic) = match extract_cron_id(structured, &text) {
                                Some(id) => (id, false),
                                None => (tool_use_id.to_string(), true),
                            };
                            self.crons.insert(
                                job_id,
                                CronJob {
                                    synthetic,
                                    expires_at: now + remaining,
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
        self.crons.retain(|_, job| now < job.expires_at);
        if self.wakeup_until.is_some_and(|until| now >= until) {
            self.wakeup_until = None;
        }
    }

    /// Clear all tracked scheduled work (called when the process is replaced
    /// via `relink`, since session-only crons and wakeups live only in the old
    /// process's memory).
    pub(super) fn clear(&mut self) {
        self.pending.clear();
        self.crons.clear();
        self.wakeup_until = None;
    }

    /// Whether any active cron job or unexpired `ScheduleWakeup` must keep the
    /// resident process alive at `now`.
    pub(super) fn has_active(&self, now: Instant) -> bool {
        self.crons.values().any(|job| now < job.expires_at) || self.wakeup_until.is_some_and(|until| now < until)
    }

    /// Next instant when all currently tracked scheduled work will have expired
    /// (clamped per step to [`MAX_SLEEP_STEP`]), so the driver's event loop
    /// wakes promptly to start the full idle grace period once the last active
    /// cron or wakeup finishes.
    pub(super) fn next_expiry(&self, now: Instant) -> Option<Instant> {
        let latest = self
            .crons
            .values()
            .map(|job| job.expires_at)
            .chain(self.wakeup_until)
            .filter(|&until| now < until)
            .max()?;
        Some(latest.min(now + MAX_SLEEP_STEP))
    }

    #[cfg(test)]
    pub(super) fn cron_count(&self, now: Instant) -> usize {
        self.crons.values().filter(|job| now < job.expires_at).count()
    }
}

/// Compute the next local wall-clock firing time strictly after `after` for a
/// standard 5-field cron expression (`minute hour dom month dow`), scanning up
/// to [`MAX_CRON_LIFETIME`] (7 days).
fn next_cron_fire(expr: &str, after: chrono::DateTime<Local>) -> Option<chrono::DateTime<Local>> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return None;
    }
    let minutes = parse_cron_field(fields[0], 0, 59, false)?;
    let hours = parse_cron_field(fields[1], 0, 23, false)?;
    let dom_wild = fields[2] == "*";
    let doms = parse_cron_field(fields[2], 1, 31, false)?;
    let months = parse_cron_field(fields[3], 1, 12, false)?;
    let dow_wild = fields[4] == "*";
    let dows = parse_cron_field(fields[4], 0, 6, true)?;

    // Start on the next whole minute strictly after `after`.
    let base_secs = after.timestamp();
    let start_secs = base_secs - base_secs.rem_euclid(60) + 60;
    let limit_secs = base_secs.saturating_add(MAX_CRON_LIFETIME.as_secs() as i64);

    let mut ts = start_secs;
    while ts <= limit_secs {
        let Some(dt) = Local.timestamp_opt(ts, 0).single() else {
            ts += 60;
            continue;
        };
        let month = dt.month() as u8;
        if !months[month as usize] {
            ts += 24 * 60 * 60;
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

fn parse_cron_field(raw: &str, min: u8, max: u8, wrap_seven_to_zero: bool) -> Option<Vec<bool>> {
    let mut allowed = vec![false; (max as usize) + 1];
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
            let mut lo = a.parse::<u8>().ok()?;
            let mut hi = b.parse::<u8>().ok()?;
            if wrap_seven_to_zero {
                if lo == 7 {
                    lo = 0;
                }
                if hi == 7 {
                    hi = 0;
                }
            }
            if lo < min || hi > max || lo > hi {
                return None;
            }
            (lo, hi)
        } else {
            let mut v = range_part.parse::<u8>().ok()?;
            if wrap_seven_to_zero && v == 7 {
                v = 0;
            }
            if v < min || v > max {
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
            allowed[cur as usize] = true;
            match cur.checked_add(step) {
                Some(next) => cur = next,
                None => break,
            }
        }
    }
    allowed.iter().any(|&b| b).then_some(allowed)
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
        assert!(sched.next_expiry(now).is_some(), "recurring crons have a bounded 7-day auto-expiry");
        assert!(sched.has_active(now + MAX_CRON_LIFETIME - Duration::from_secs(1)));
        assert!(!sched.has_active(now + MAX_CRON_LIFETIME + Duration::from_secs(1)));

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
}
