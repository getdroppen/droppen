//! Who did what to which schedule, in the instance's `agent_audit_log`.
//!
//! One row for each create, change, delete, approval and run by hand, whoever
//! asked and over whichever routes: `caller_ref` is a session's ref, a
//! plugin's (`plugin:<id>`) or a login, `target_ref` is `schedule/<id>`, and the
//! summary names the fields that changed and whether the schedule waits for
//! approval after it. What the fields say is not in it, only a digest of the
//! action. The runs a schedule's own time makes are in its list of runs, and
//! each session one starts has its `start_session` row.

use serde_json::Value;

use droppen_instance::paths::Paths;

use super::approval::{self, Writer};
use super::model::{Body, ScheduleRun, ScheduleStatus};
use super::store::Stored;
use crate::agents::store::{record_audit, AuditAction};

/// Note that `writer` did `action` to the schedule `id`. `content` is what the
/// row's digest is of.
pub(crate) fn note(paths: &Paths, writer: &Writer, action: &str, id: &str, summary: &str, content: &str) {
    record_audit(
        paths,
        &AuditAction {
            caller_ref: writer.name(),
            action,
            target_ref: Some(&format!("schedule/{id}")),
            request_id: None,
            summary,
            reason: None,
            content,
        },
    );
}

/// Note a new schedule.
pub(crate) fn created(paths: &Paths, writer: &Writer, stored: &Stored) {
    note(
        paths,
        writer,
        "create_schedule",
        stored.id(),
        &format!("created a schedule ({})", state(stored)),
        &content(stored),
    );
}

/// Note a change, from `before` to `after`.
pub(crate) fn changed(paths: &Paths, writer: &Writer, before: &Stored, after: &Stored) {
    let fields = differences(before, after);
    let fields = match fields.is_empty() {
        true => "nothing".to_string(),
        false => fields.join(", "),
    };
    let summary = format!("changed {fields} ({})", state(after));
    note(paths, writer, "update_schedule", after.id(), &summary, &content(after));
}

/// Note an approval.
pub(crate) fn approved(paths: &Paths, writer: &Writer, stored: &Stored) {
    note(
        paths,
        writer,
        "approve_schedule",
        stored.id(),
        &format!("approved a schedule ({})", state(stored)),
        &content(stored),
    );
}

/// Note a schedule that is gone.
pub(crate) fn deleted(paths: &Paths, writer: &Writer, id: &str) {
    note(paths, writer, "delete_schedule", id, "deleted a schedule and its runs", "");
}

/// Note a run by hand.
pub(crate) fn ran(paths: &Paths, writer: &Writer, run: &ScheduleRun) {
    let summary = format!(
        "ran a schedule by hand (status={}, session={})",
        run.status.as_str(),
        run.session_ref.0.as_deref().unwrap_or("-")
    );
    note(paths, writer, "run_schedule", &run.schedule_id, &summary, &run.run_id);
}

/// The state a schedule is in, and what it waits for if it does.
fn state(stored: &Stored) -> String {
    let approval = stored.body.as_ref().and_then(|body| body.approval.as_ref());
    match approval.filter(|_| approval::is_waiting(stored)) {
        Some(approval) => format!("waits for approval of: {}", approval.changed.join(", ")),
        None => stored.row.state.clone(),
    }
}

/// What the digest of a schedule's row is of: what it does.
fn content(stored: &Stored) -> String {
    stored.body.as_ref().map(|body| body.action.to_string()).unwrap_or_default()
}

/// The fields of the definition that differ, the action's by their own names.
fn differences(before: &Stored, after: &Stored) -> Vec<String> {
    let fields = |stored: &Stored| {
        let body = stored.body.clone().unwrap_or_default();
        // The state it is in, or will be once approved.
        let state = body.approval.as_ref().map(|approval| approval.then).or(stored.status());
        let Body {
            name,
            trigger,
            jitter_seconds,
            action,
            overlap,
            missed,
            expires_at,
            max_runs,
            parties,
            ..
        } = body;
        let mut fields = vec![
            ("name".to_string(), Value::from(name)),
            ("trigger".to_string(), trigger),
            ("jitterSeconds".to_string(), jitter_seconds.into()),
            ("overlap".to_string(), serde_json::json!(overlap)),
            ("missed".to_string(), serde_json::json!(missed)),
            ("expiresAt".to_string(), serde_json::json!(expires_at)),
            ("maxRuns".to_string(), serde_json::json!(max_runs)),
            ("notifyOnFailure".to_string(), serde_json::json!(parties.notify_on_failure)),
            ("enabled".to_string(), (state == Some(ScheduleStatus::Active)).into()),
        ];
        if let Value::Object(action) = action {
            fields.extend(action.into_iter().map(|(key, value)| (format!("action.{key}"), value)));
        }
        fields.retain(|(_, value)| !value.is_null());
        fields
    };
    let (before, after) = (fields(before), fields(after));
    let differs = |(name, value): &(String, Value), other: &[(String, Value)]| !other.iter().any(|(theirs, said)| theirs == name && said == value);
    let mut names: Vec<String> = after
        .iter()
        .filter(|field| differs(field, &before))
        .map(|(name, _)| name.clone())
        .collect();
    // One that is gone is in neither the new fields nor the names so far.
    names.extend(
        before
            .iter()
            .filter(|(name, _)| !after.iter().any(|(theirs, _)| theirs == name))
            .map(|(name, _)| name.clone()),
    );
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::testing::task;

    #[test]
    fn a_change_is_named_by_its_fields_and_never_by_what_they_say() {
        let before = task("t", "0 9 * * *", "/w");
        let mut after = before.clone();
        after.body_mut().name = "other".into();
        after.body_mut().max_runs = Some(3);
        after.body_mut().action["prompt"] = "a secret plan".into();
        after.body_mut().action["title"] = "t".into();
        after.set_status(ScheduleStatus::Paused, 1);
        let names = differences(&before, &after);
        assert_eq!(names, ["name", "maxRuns", "enabled", "action.prompt", "action.title"]);
        let mut back = names;
        back.sort();
        let mut undone = differences(&after, &before);
        undone.sort();
        assert_eq!(undone, back, "taken away is a change too");
        assert!(differences(&before, &before).is_empty());
    }
}
