//! A person's word before a schedule runs with its guard rails off.
//!
//! A schedule outlives the session that made it: what it may do, it may do
//! every night. So where a session asks for one that is not known to be safe,
//! the schedule waits ([`ScheduleStatus::NeedsApproval`]) until a person has
//! said yes to it as it is.
//!
//! # What is safe
//!
//! Its permission mode is one its CLI is known to have
//! ([`Models::permission_is_known`]) and not one that drops the guard rails.
//! Or it names none, and its sessions start as those of `start_session` do
//! that name none; a task of the scheduled-task routes leaves that to the CLI
//! instead, whose own settings may say anything.
//!
//! A message to a session that is there is safe, whatever that session may do:
//! any session can send it one now, with `send_message`, and the message
//! changes no permission mode. What a schedule adds is that it goes on, which
//! its limits, the audit log and the list of schedules are for. So one that
//! waits and is made to send a message instead waits no longer, as with a safe
//! permission; and one made to start a session again is looked at as if it had
//! never been approved.
//!
//! A word nothing here can place is not safe: a newer CLI may take it to skip
//! every question. An ACP agent has modes of its own, none of which are known
//! here, so whichever a session names is looked at by a person.
//!
//! # The rule
//!
//! [`Write::change`] applies every write to an existing schedule, and
//! [`Write::created`] looks at a new one. After the write, a schedule that is
//! not safe waits when
//!
//! * a session made it;
//! * a session changed something the approval was about ([`guarded`]): what is
//!   run, where, as whom, with which permission, under which name, or for how
//!   long. One that is done, its one time or its end gone by or its `maxRuns`
//!   reached, was approved for no more than that, so starting it over counts
//!   as well;
//! * it was waiting already, whoever wrote.
//!
//! What a person writes never makes a schedule wait, whatever its permission.
//! It does not let a waiting one go either, short of a safe permission:
//! renaming it, moving its time or saving a whole form says nothing about what
//! it will run. Only [`approve`] does, and it names the `updatedAt` it has
//! read, so what is approved is what was looked at. [`touch`] therefore gives
//! every change its own.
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
//! session to call `start_session` with a dangerous one, as any session may
//! unless `[agents] approvals` is off.
//!
//! [`Models::permission_is_known`]: droppen_provider::models::Models::permission_is_known

use std::time::SystemTime;

use droppen_http::error::ApiError;
use droppen_provider::ProviderRegistry;
use droppen_sessions::Source;

use super::model::{Body, ScheduleAction, ScheduleApproval, ScheduleApprovedRun, ScheduleStatus, ScheduleTrigger, StartSessionAction};
use super::store::{iso_ms, ms, ms_of, Stored};
use super::{runner, timing};
use crate::credential_settings::PrimaryCaller;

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

/// A write to a schedule: who makes it, when, and the CLIs, which know their
/// own permission modes.
#[derive(Clone, Copy)]
pub(crate) struct Write<'a> {
    writer: &'a Writer,
    now: SystemTime,
    providers: &'a ProviderRegistry,
}

/// Whether `permission` is a mode the CLI of `source` is known to have, and
/// not one that drops the guard rails.
pub(crate) fn permission_is_safe(providers: &ProviderRegistry, source: Source, permission: &str) -> bool {
    let known = providers.models(source).is_some_and(|models| models.permission_is_known(permission));
    known && !crate::composer_prefs::is_dangerous(permission)
}

/// Whether the sessions of `body` are known to keep their CLI's guard rails
/// (see the [module](self)). Those of an action this binary does not know are
/// not.
fn is_safe(body: &Body, providers: &ProviderRegistry) -> bool {
    let start = match body.action() {
        Some(ScheduleAction::StartSession(start)) => start,
        Some(ScheduleAction::SendMessage(_)) => return true,
        None => return false,
    };
    match start.permission.0.as_deref() {
        Some(permission) => permission_is_safe(providers, start.source, permission),
        None => !body.legacy_start,
    }
}

/// Why a schedule that makes `start` waits.
fn reason(start: &StartSessionAction) -> &'static str {
    match start.permission.0.as_deref() {
        Some(permission) if crate::composer_prefs::is_dangerous(permission) => "it asks for a dangerous permission",
        Some(_) => "it asks for a permission mode Droppen does not know, which may be a dangerous one",
        None => "it names no permission mode, which leaves that to the CLI's own settings",
    }
}

/// What a session is told of a waiting schedule that makes `start`: why it
/// waits, and what can be done about it. A task that starts as those of the
/// scheduled-task routes do (`legacy_start`) has to name a mode.
pub(crate) fn notice(start: &StartSessionAction, legacy_start: bool) -> String {
    let safe = match legacy_start {
        true => "Giving it a permission that is known to be safe",
        false => "Taking its `permission` away (null), or giving it one that is known to be safe,",
    };
    format!(
        "waiting for approval: {}, so it does not run until a person approves it in the Droppen web app. You cannot approve it. {safe} makes it run without approval.",
        reason(start)
    )
}

/// The refusal to run a waiting schedule, or to switch it on.
pub(crate) fn refusal(stored: &Stored) -> ApiError {
    let reason = match stored.action() {
        Some(ScheduleAction::StartSession(start)) => reason(&start),
        // One that sends a message is safe, and does not wait.
        Some(ScheduleAction::SendMessage(_)) | None => "it does something this version does not know",
    };
    ApiError::conflict(format!(
        "this schedule is waiting for approval: {reason}. It runs once a person approves it, or its permission is one that is known to be safe"
    ))
}

/// What differs between `before` and `after`, neither of them waiting, that an
/// approval is about, by field.
fn guarded(before: &Stored, after: &Stored) -> Vec<String> {
    let finished = |stored: &Stored| stored.status().is_some_and(ScheduleStatus::is_finished);
    let starts_over = finished(before) && !finished(after);
    let (before, after) = (before.body.clone().unwrap_or_default(), after.body.clone().unwrap_or_default());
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
    // It was done, and was approved for no more than it did.
    note(starts_over, "state");
    note(after.run_count < before.run_count, "runCount");
    // Once is not every day.
    let once = |body: &Body| matches!(body.trigger(), Some(ScheduleTrigger::At(_)));
    note(once(&before) && !once(&after), "trigger");
    if !once(&before) {
        let end = |body: &Body| body.expires_at.as_deref().and_then(ms_of).unwrap_or(i64::MAX);
        note(end(&after) > end(&before), "expiresAt");
        let runs = |body: &Body| body.max_runs.unwrap_or(u32::MAX);
        note(runs(&after) > runs(&before), "maxRuns");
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

impl<'a> Write<'a> {
    /// A write by `writer` at `now`.
    pub(crate) fn new(writer: &'a Writer, now: SystemTime, providers: &'a ProviderRegistry) -> Self {
        Self { writer, now, providers }
    }

    /// Make a new schedule wait, if a session made it and it is not safe.
    pub(crate) fn created(&self, stored: &mut Stored) {
        if let Writer::Agent(who) = self.writer {
            if !stored.body.as_ref().is_some_and(|body| is_safe(body, self.providers)) {
                hold(stored, asked(who, vec!["created".to_string()], self.now));
            }
        }
    }

    /// Apply `change` to a schedule, and decide whether it waits after it.
    /// `change` sees the schedule in the state it has once approved, and says
    /// `None` for nothing to do; the answer is the schedule before and after.
    /// `switches_on` is whether the request asks for the schedule to be on: a
    /// person who does that to a waiting one is told what it waits for.
    pub(crate) fn change(
        &self,
        stored: &mut Stored,
        switches_on: bool,
        change: impl FnOnce(&mut Stored) -> Result<Option<()>, ApiError>,
    ) -> Result<Option<(Stored, Stored)>, ApiError> {
        let Self { writer, now, providers } = *self;
        let was = stored.clone();
        let waiting = release(stored, now);
        let before = stored.clone();
        if change(stored)?.is_none() {
            return Ok(None);
        }
        touch(stored, now);
        let news = match writer {
            Writer::Person(_) => Vec::new(),
            Writer::Agent(_) => guarded(&before, stored),
        };
        let safe = stored.body.as_ref().is_some_and(|body| is_safe(body, providers));
        if safe || (waiting.is_none() && news.is_empty()) {
            if waiting.is_some() {
                super::reschedule(stored, now);
            }
            return Ok(Some((was, stored.clone())));
        }
        if switches_on && waiting.is_some() && matches!(writer, Writer::Person(_)) {
            return Err(refusal(stored));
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
