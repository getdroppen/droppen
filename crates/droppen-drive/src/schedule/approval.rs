//! A person's word before a schedule runs with its guard rails off.
//!
//! A schedule outlives the session that made it: what it may do, it may do
//! every night. So where a session asks for one that runs with a dangerous
//! permission mode, the schedule waits ([`ScheduleStatus::NeedsApproval`])
//! until a person has said yes to it as it is.
//!
//! # The rule
//!
//! [`change`] applies every write to an existing schedule, and [`created`]
//! looks at a new one. After the write, a dangerous schedule waits when
//!
//! * a session made it;
//! * a session changed something the approval was about ([`guarded`]): what is
//!   run, where, as whom, with which permission, under which name, or for how
//!   long;
//! * it was waiting already, whoever wrote.
//!
//! What a person writes never makes a schedule wait. It does not let a waiting
//! one go either, short of a safe permission: renaming it, moving its time or
//! saving a whole form says nothing about what it will run. Only [`approve`]
//! does, and it names the `updatedAt` it has read, so what is approved is what
//! was looked at. [`touch`] therefore gives every change its own.
//!
//! While it waits, a schedule has no next time, is refused when it is run by
//! hand, and has no row for an older binary. The state it had, or was given
//! meanwhile, is [`ScheduleApproval::then`].
//!
//! # What this is not
//!
//! It keeps a session from arming something dangerous by mistake, or because
//! somebody talked it into it. It is no sandbox: a process that runs as the
//! same user can write to the instance's database, or use `crontab`. Nor does
//! it look into prompts: a schedule with a safe permission may still ask its
//! session to call `start_session` with a dangerous one, as any session may.

use std::time::SystemTime;

use droppen_http::error::ApiError;

use super::model::{Body, ScheduleAction, ScheduleApproval, ScheduleApprovedRun, ScheduleStatus, ScheduleTrigger, StartSessionAction};
use super::store::{iso_ms, ms, ms_of, Stored};
use super::{runner, timing};
use crate::credential_settings::PrimaryCaller;

/// Why a waiting schedule is not run, nor switched on.
pub(crate) const WAITING: &str =
    "this schedule is waiting for approval: it runs with a dangerous permission a session asked for. It runs once a person approves it, or it is given a safe permission";

/// Who writes to a schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Writer {
    /// A person, by their login.
    Person(String),
    /// Something that acts for one: a session, or a plugin's frame.
    Agent(String),
}

impl Writer {
    /// Who a request to the schedule routes comes from. Whatever holds less
    /// than a person's own login writes as a session does.
    pub(crate) fn of(caller: &PrimaryCaller) -> Self {
        match caller.is_primary() {
            true => Self::Person(caller.audit_ref()),
            false => Self::Agent(caller.audit_ref()),
        }
    }

    /// Its ref, for the audit log.
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Person(name) | Self::Agent(name) => name,
        }
    }
}

/// Whether the sessions of `body` run with their CLI's guard rails off, as far
/// as can be told: a dangerous mode by name; an action this binary does not
/// know; or no mode at all on a task that leaves it to the CLI, whose own
/// settings may say anything.
pub(crate) fn is_dangerous(body: &Body) -> bool {
    let Some(ScheduleAction::StartSession(start)) = body.action() else {
        return true;
    };
    match start.permission.0.as_deref() {
        Some(permission) => crate::composer_prefs::is_dangerous(permission),
        None => body.legacy_start,
    }
}

/// What differs between `before` and `after` that an approval is about, by
/// field.
fn guarded(before: &Body, after: &Body) -> Vec<String> {
    let mut changed = Vec::new();
    let mut note = |differs: bool, field: &str| {
        if differs {
            changed.push(field.to_string());
        }
    };
    // The name is in the envelope of every session's first message.
    note(before.name != after.name, "name");
    match (before.action(), after.action()) {
        (Some(ScheduleAction::StartSession(before)), Some(ScheduleAction::StartSession(after))) => {
            // Every field by its name, so that a new one is a decision here.
            let StartSessionAction {
                source,
                cwd,
                prompt,
                permission,
                acp_agent,
                account,
                // These neither reach the prompt nor widen what may be done.
                model: _,
                effort: _,
                title: _,
                report_to: _,
                status_receipts: _,
                after_run: _,
            } = before;
            note(source != after.source, "source");
            note(acp_agent != after.acp_agent, "acpAgent");
            note(cwd != after.cwd, "cwd");
            note(prompt != after.prompt, "prompt");
            note(account != after.account, "account");
            note(permission != after.permission, "permission");
        }
        _ => note(before.action != after.action, "action"),
    }
    // Once is not every day.
    let once = |body: &Body| matches!(body.trigger(), Some(ScheduleTrigger::At(_)));
    note(once(before) && !once(after), "trigger");
    if !once(before) {
        let end = |body: &Body| body.expires_at.as_deref().and_then(ms_of).unwrap_or(i64::MAX);
        note(end(after) > end(before), "expiresAt");
        let runs = |body: &Body| body.max_runs.unwrap_or(u32::MAX);
        note(runs(after) > runs(before), "maxRuns");
    }
    changed
}

/// Give `stored` an `updatedAt` later than the one it has, whatever the clock
/// says, so that two changes are never told apart by luck.
pub(crate) fn touch(stored: &mut Stored, now: SystemTime) {
    let body = stored.body_mut();
    let last = ms_of(&body.updated_at).unwrap_or(i64::MIN);
    body.updated_at = iso_ms(ms(now).max(last.saturating_add(1)));
}

/// Make a new schedule wait, if a session made it and it is dangerous.
pub(crate) fn created(stored: &mut Stored, writer: &Writer, now: SystemTime) {
    if let Writer::Agent(who) = writer {
        if stored.body.as_ref().is_none_or(is_dangerous) {
            hold(stored, asked(who, vec!["created".to_string()], now));
        }
    }
}

/// Apply `change` to a schedule for `writer`, and decide whether it waits
/// after it. `change` sees the schedule in the state it has once approved, and
/// says `None` for nothing to do; the answer is the schedule before and after.
/// `switches_on` is whether the request asks
/// for the schedule to be on: a person who does that to a waiting one is told
/// what it waits for.
pub(crate) fn change(
    stored: &mut Stored,
    writer: &Writer,
    now: SystemTime,
    switches_on: bool,
    change: impl FnOnce(&mut Stored) -> Result<Option<()>, ApiError>,
) -> Result<Option<(Stored, Stored)>, ApiError> {
    let was = stored.clone();
    let before = was.body.clone().unwrap_or_default();
    let waiting = release(stored, now);
    if change(stored)?.is_none() {
        return Ok(None);
    }
    touch(stored, now);
    let after = stored.body.clone().unwrap_or_default();
    let news = match writer {
        Writer::Person(_) => Vec::new(),
        Writer::Agent(_) => guarded(&before, &after),
    };
    if !is_dangerous(&after) || (waiting.is_none() && news.is_empty()) {
        if waiting.is_some() {
            super::reschedule(stored, now);
        }
        return Ok(Some((was, stored.clone())));
    }
    if switches_on && waiting.is_some() && matches!(writer, Writer::Person(_)) {
        return Err(ApiError::conflict(WAITING));
    }
    let approval = match waiting {
        Some(waiting) if news.is_empty() => waiting,
        Some(waiting) => {
            let mut changed = waiting.changed;
            for field in news {
                if !changed.contains(&field) {
                    changed.push(field);
                }
            }
            asked(writer.name(), changed, now)
        }
        None => asked(writer.name(), news, now),
    };
    hold(stored, approval);
    Ok(Some((was, stored.clone())))
}

/// Let a waiting schedule run, for a person who read it as it was at `seen`.
/// Says what becomes of its time, which may have gone by while it waited.
pub(crate) fn approve(stored: &mut Stored, seen: &str, now: SystemTime) -> Result<ScheduleApprovedRun, ApiError> {
    if stored.body.as_ref().is_none_or(|body| body.updated_at != seen) {
        return Err(ApiError::conflict(
            "this schedule changed since you read it; look at it again before you approve it",
        ));
    }
    if release(stored, now).is_none() {
        return Err(ApiError::conflict("this schedule is not waiting for approval"));
    }
    touch(stored, now);
    super::reschedule(stored, now);
    Ok(match runner::decide(stored, now) {
        None => ScheduleApprovedRun::Never,
        Some(timing::Due::NotYet) => ScheduleApprovedRun::Scheduled,
        Some(timing::Due::OnTime { .. } | timing::Due::CatchUp { .. }) => ScheduleApprovedRun::Now,
        Some(timing::Due::Missed { .. } | timing::Due::Expired) => ScheduleApprovedRun::Missed,
    })
}

/// Whether `stored` waits. Either sign of it is enough.
pub(crate) fn is_waiting(stored: &Stored) -> bool {
    stored.status() == Some(ScheduleStatus::NeedsApproval) || stored.body.as_ref().is_some_and(|body| body.approval.is_some())
}

/// Note that a schedule is done. One that waits is so once it is approved.
pub(crate) fn conclude(stored: &mut Stored, status: ScheduleStatus, now: SystemTime) {
    match stored.body_mut().approval.as_mut() {
        Some(approval) => approval.then = status,
        None => stored.set_status(status, ms(now)),
    }
}

/// What a session asked for.
fn asked(who: &str, changed: Vec<String>, now: SystemTime) -> ScheduleApproval {
    ScheduleApproval {
        asked_by: who.to_string(),
        asked_at: iso_ms(ms(now)),
        changed,
        then: ScheduleStatus::Paused,
    }
}

/// Make `stored` wait for `approval`, keeping the state it is in for after.
fn hold(stored: &mut Stored, mut approval: ScheduleApproval) {
    approval.then = stored.status().unwrap_or(ScheduleStatus::Paused);
    stored.set_status(ScheduleStatus::NeedsApproval, 0);
    stored.row.next_run_ms = None;
    stored.body_mut().approval = Some(approval);
}

/// Take a wait off `stored` and put it in the state it has without one.
/// Whoever calls this decides what follows.
fn release(stored: &mut Stored, now: SystemTime) -> Option<ScheduleApproval> {
    if !is_waiting(stored) {
        return None;
    }
    // A state with nothing beside it to say what it was: switched off.
    let approval = stored.body_mut().approval.take().unwrap_or_else(|| asked("", Vec::new(), now));
    let then = match approval.then {
        ScheduleStatus::NeedsApproval => ScheduleStatus::Paused,
        then => then,
    };
    stored.set_status(then, ms(now));
    Some(approval)
}

#[cfg(test)]
mod tests;
