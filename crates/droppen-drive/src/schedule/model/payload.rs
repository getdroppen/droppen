//! Stored JSON payload shapes for schedule rows ([`Body`], [`Parties`]) and
//! run rows ([`RunBody`]).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::super::compat;
#[cfg(doc)]
use super::{Schedule, ScheduleRun};
use super::{ScheduleAction, ScheduleApproval, ScheduleMissed, ScheduleOverlap, ScheduleRunArchive, ScheduleRunTrigger, ScheduleTrigger};

/// Who a schedule is from, where that was not a person, and whom its failures
/// are told to. Its keys stand beside those of the [`Body`] it is part of, and
/// a run does not depend on them: each is in [`Body::ignorable`] where it is
/// written.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Parties {
    /// See [`Schedule::created_by`].
    pub created_by: Option<String>,
    /// The key the session gave for that, so that asking again does not make a
    /// second one.
    pub create_key: Option<String>,
    /// Who last wrote the message or whom it goes to, for an action that sends
    /// one: `user` for a person, a session's ref, or that of a plugin or the
    /// cloud's sync. The message's envelope says it. `None` for an action that
    /// sends none; beside one that does, nobody noted who wrote it, and that is
    /// not to be taken for a person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written_by: Option<String>,
    /// See [`Schedule::notify_on_failure`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_on_failure: Option<String>,
    /// What that session was last told is wrong, less what differs from one
    /// time to the next (`failure_notice`); `None` once a run worked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub told_failure: Option<String>,
}

/// A schedule's `payload`: its definition, and the store's own bookkeeping.
///
/// Every field has a default, because a row is read field by field rather
/// than refused whole, and `extra` keeps whatever keys a newer binary wrote so
/// that this one writes them back untouched.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Body {
    /// Display name.
    pub name: String,
    /// A [`ScheduleTrigger`], as JSON.
    pub trigger: Value,
    /// See [`Schedule::jitter_seconds`].
    pub jitter_seconds: u32,
    /// A [`ScheduleAction`], as JSON.
    pub action: Value,
    /// `skip` when absent, the safe reading.
    pub overlap: Option<ScheduleOverlap>,
    /// `skip` when absent.
    pub missed: Option<ScheduleMissed>,
    /// See [`Schedule::expires_at`].
    pub expires_at: Option<String>,
    /// See [`Schedule::max_runs`].
    pub max_runs: Option<u32>,
    /// See [`Schedule::run_count`].
    pub run_count: u32,
    /// See [`Schedule::legacy_start`].
    pub legacy_start: bool,
    /// Whether `scheduled_tasks` holds this schedule's row for an older
    /// binary. Written in the same transaction as that row, so a mirrored
    /// schedule whose row is gone was deleted by that binary.
    pub mirrored: bool,
    /// When it was created, ISO-8601.
    pub created_at: String,
    /// When its definition last changed, ISO-8601.
    pub updated_at: String,
    /// When it completed or expired, ISO-8601.
    pub finished_at: Option<String>,
    /// See [`Schedule::problem`].
    pub problem: Option<String>,
    /// When the problem was found, ISO-8601.
    pub problem_at: Option<String>,
    /// See [`Schedule::approval`]. A binary that does not know it does not run
    /// the schedule.
    pub approval: Option<ScheduleApproval>,
    /// Who it is from.
    #[serde(flatten)]
    pub parties: Parties,
    /// The paths (`action.note`) of keys a binary that does not know them may
    /// ignore: the schedule runs the same without them. Only the server writes
    /// it, never a request. This release names the keys of [`Parties`] where it
    /// writes them.
    pub ignorable: Vec<String>,
    /// Keys a newer binary wrote, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Body {
    /// Whether `key` is one this binary has, and not one [`Body::extra`] keeps.
    pub(crate) fn has_key(key: &str) -> bool {
        let alone = Map::from_iter([(key.to_string(), Value::Null)]);
        !serde_json::from_value::<Self>(Value::Object(alone)).is_ok_and(|body| body.extra.contains_key(key))
    }

    /// The trigger, if it is of a kind this binary knows. Whether it knows
    /// all of it is [`compat::read`]'s to say.
    pub fn trigger(&self) -> Option<ScheduleTrigger> {
        let mut known = self
            .trigger
            .as_object()?
            .iter()
            .filter_map(|(key, value)| ScheduleTrigger::of_key(key, value));
        let trigger = known.next()?;
        known.next().is_none().then_some(trigger)
    }

    /// The action, if it is of a kind this binary knows. Whether it knows all
    /// of it is [`compat::read`]'s to say.
    pub fn action(&self) -> Option<ScheduleAction> {
        serde_json::from_value(self.action.clone()).ok()
    }

    /// Replace the trigger. What only a newer binary knows of it, and says may
    /// be ignored, stays ([`compat::carry_over`]).
    pub fn set_trigger(&mut self, trigger: &ScheduleTrigger) {
        let mut new = serde_json::to_value(trigger).unwrap_or(Value::Null);
        compat::carry_over("trigger", &self.trigger, &mut new, &self.ignorable);
        self.trigger = new;
    }

    /// Replace the action. What only a newer binary knows of it, and says may
    /// be ignored, stays ([`compat::carry_over`]).
    pub fn set_action(&mut self, action: &ScheduleAction) {
        let mut new = serde_json::to_value(action).unwrap_or(Value::Null);
        compat::carry_over("action", &self.action, &mut new, &self.ignorable);
        self.action = new;
    }

    /// Note which session created the schedule, and under which key.
    pub fn set_created_by(&mut self, who: &str, key: Option<&str>) {
        self.parties.created_by = Some(who.to_string());
        self.parties.create_key = key.map(str::to_string);
        self.may_ignore("createdBy");
        self.may_ignore("createKey");
    }

    /// Note who wrote the message or whom it goes to; `None` where the action
    /// sends none.
    pub fn set_written_by(&mut self, who: Option<&str>) {
        self.parties.written_by = who.map(str::to_string);
        self.ignorable_while("writtenBy", who.is_some());
    }

    /// Set the session its failures are told to. Another one has been told
    /// nothing yet.
    pub fn set_notify_on_failure(&mut self, session: Option<&str>) {
        if self.parties.notify_on_failure.as_deref() != session {
            self.set_told_failure(None);
        }
        self.parties.notify_on_failure = session.map(str::to_string);
        self.ignorable_while("notifyOnFailure", session.is_some());
    }

    /// Note what that session was told is wrong; `None` for nothing.
    pub fn set_told_failure(&mut self, what: Option<String>) {
        self.ignorable_while("toldFailure", what.is_some());
        self.parties.told_failure = what;
    }

    /// Say that a binary that does not know the key at `path` may ignore it.
    fn may_ignore(&mut self, path: &str) {
        if !self.ignorable.iter().any(|ignorable| ignorable == path) {
            self.ignorable.push(path.to_string());
        }
    }

    /// [`Body::may_ignore`] while the key at `path` is there, and not after.
    fn ignorable_while(&mut self, path: &str, there: bool) {
        match there {
            true => self.may_ignore(path),
            false => self.ignorable.retain(|ignorable| ignorable != path),
        }
    }

    /// The overlap rule, `skip` when unset.
    pub fn overlap(&self) -> ScheduleOverlap {
        self.overlap.unwrap_or(ScheduleOverlap::Skip)
    }

    /// The missed-time rule, `skip` when unset.
    pub fn missed(&self) -> ScheduleMissed {
        self.missed.unwrap_or(ScheduleMissed::Skip)
    }

    /// Whether its runs go to `session`: with their message, their status
    /// receipts, or the notice that one failed.
    pub fn addresses(&self, session: &str) -> bool {
        let by_its_action = match self.action() {
            Some(ScheduleAction::StartSession(start)) => start.report_to.0.as_deref() == Some(session),
            Some(ScheduleAction::SendMessage(send)) => send.target == session,
            None => false,
        };
        by_its_action || self.parties.notify_on_failure.as_deref() == Some(session)
    }

    /// The `action_kind` column: the action's own tag, whichever binary wrote it.
    pub fn action_kind(&self) -> String {
        self.action.get("kind").and_then(Value::as_str).unwrap_or_default().to_string()
    }

    /// The `target_ref` column: the session an action is addressed to, when it
    /// is addressed to one.
    pub fn target_ref(&self) -> Option<String> {
        self.action.get("target").and_then(Value::as_str).map(str::to_owned)
    }
}

/// A run's `payload`: what is not a column.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunBody {
    /// How it came about; `timer` when absent.
    pub trigger: Option<ScheduleRunTrigger>,
    /// See [`ScheduleRun::late_by_ms`].
    pub late_by_ms: u64,
    /// See [`ScheduleRun::qid`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qid: Option<String>,
    /// See [`ScheduleRun::error`].
    pub error: Option<String>,
    /// See [`ScheduleRun::warning`].
    pub warning: Option<String>,
    /// See [`ScheduleRun::archive`].
    pub archive: Option<ScheduleRunArchive>,
    /// When the next try to archive is due, in epoch milliseconds: a minute
    /// after a turn ended, or after a try that found the session still waited
    /// on. `None` while waiting for a turn to end.
    pub archive_due_ms: Option<i64>,
    /// See [`ScheduleRun::archive_error`].
    pub archive_error: Option<String>,
    /// Keys a newer binary wrote, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
