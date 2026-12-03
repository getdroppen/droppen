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

use serde_json::Value;

/// Safety margin added past `ScheduleWakeup`'s requested `delaySeconds` so
/// timer jitter never retires the resident right before the wakeup fires.
const WAKEUP_SLACK: Duration = Duration::from_secs(30);

/// Maximum `delaySeconds` honored for `ScheduleWakeup` (7 days, matching
/// Claude Code's own session timer horizon).
const MAX_WAKEUP_DELAY_SECS: u64 = 7 * 24 * 60 * 60;

#[derive(Debug, Clone)]
enum PendingCall {
    CronCreate { recurring: bool },
    CronDelete { id: String },
    CronList,
    ScheduleWakeup { delay: Duration },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CronJob {
    #[allow(dead_code)]
    recurring: bool,
    /// True when no job id could be extracted from the CLI's `CronCreate`
    /// result and we fell back to keying by `tool_use_id`.
    synthetic: bool,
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
    /// Active `ScheduleWakeup` deadline, if any.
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
                    self.pending.insert(id.to_string(), PendingCall::CronCreate { recurring });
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
                        let clamped = secs.min(MAX_WAKEUP_DELAY_SECS);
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
                PendingCall::CronCreate { recurring } => {
                    let (job_id, synthetic) = match extract_cron_id(structured, &text) {
                        Some(id) => (id, false),
                        None => (tool_use_id.to_string(), true),
                    };
                    self.crons.insert(job_id, CronJob { recurring, synthetic });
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

    /// Called when the CLI opens a spontaneous turn (no prompt written by
    /// Droppen) with no background tasks active — indicating a pending
    /// `ScheduleWakeup` fired.
    pub(super) fn note_spontaneous_turn(&mut self) {
        self.wakeup_until = None;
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
        !self.crons.is_empty() || self.wakeup_until.is_some_and(|until| now < until)
    }

    /// Next instant when scheduled work could naturally expire (for
    /// `ScheduleWakeup` when no crons are active), so the driver's event loop
    /// wakes promptly to start the idle grace period once the wakeup window
    /// passes.
    pub(super) fn next_expiry(&self, now: Instant) -> Option<Instant> {
        if !self.crons.is_empty() {
            return None;
        }
        self.wakeup_until.filter(|&until| now < until)
    }

    #[cfg(test)]
    pub(super) fn cron_count(&self) -> usize {
        self.crons.len()
    }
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
    fn cron_create_blocks_until_cron_delete() {
        let mut sched = ScheduledTasks::default();
        let now = Instant::now();
        assert!(!sched.has_active(now));

        sched.observe(&json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_cron1",
                    "name": "CronCreate",
                    "input": { "cron": "*/5 * * * *", "prompt": "check", "recurring": true }
                }]
            }
        }));
        // Not active until tool_result confirms creation succeeded.
        assert!(!sched.has_active(now));

        sched.observe(&json!({
            "type": "user",
            "message": {
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_cron1",
                    "is_error": false,
                    "content": "Scheduled recurring job cron_ab12cd (*/5 * * * *). Session-only (not written to disk, dies when Claude exits)."
                }]
            }
        }));
        assert!(sched.has_active(now));
        assert_eq!(sched.cron_count(), 1);
        assert_eq!(sched.next_expiry(now), None, "crons do not auto-expire on a timer");

        // Deleting the job clears it.
        sched.observe(&json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_del1",
                    "name": "CronDelete",
                    "input": { "id": "cron_ab12cd" }
                }]
            }
        }));
        sched.observe(&json!({
            "type": "user",
            "message": {
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_del1",
                    "is_error": false,
                    "content": "Deleted job cron_ab12cd"
                }]
            }
        }));
        assert!(!sched.has_active(now));
        assert_eq!(sched.cron_count(), 0);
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
    fn schedule_wakeup_blocks_until_deadline_or_spontaneous_turn() {
        let mut sched = ScheduledTasks::default();
        let now = Instant::now();
        let wall = SystemTime::now();
        sched.observe_at(
            &json!({
                "type": "assistant",
                "message": { "content": [{ "type": "tool_use", "id": "toolu_w1", "name": "ScheduleWakeup", "input": { "delaySeconds": 120, "reason": "poll" } }] }
            }),
            now,
            wall,
        );
        sched.observe_at(
            &json!({
                "type": "user",
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_w1", "is_error": false, "content": "Next wakeup scheduled (in 120s)" }] }
            }),
            now,
            wall,
        );
        assert!(sched.has_active(now));
        assert!(sched.has_active(now + Duration::from_secs(120)));
        assert!(!sched.has_active(now + Duration::from_secs(120) + WAKEUP_SLACK + Duration::from_secs(1)));

        sched.note_spontaneous_turn();
        assert!(!sched.has_active(now));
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
