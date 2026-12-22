//! The envelope around the first message of a session a schedule started.

use std::time::Duration;

use super::{escape_attr, neutralize_closing_tags};
use crate::agents::store::{AgentAccount, LOCAL_LOGIN_MARKER};

/// What the envelope of a schedule's first message says.
pub struct ScheduleEnvelope<'a> {
    /// The schedule's id; the envelope's `created-by` is `schedule/<id>`.
    pub schedule_id: &'a str,
    /// Its name.
    pub schedule_name: &'a str,
    /// The run's id.
    pub run_id: &'a str,
    /// How the run came about: `timer`, `manual` or `catch_up`.
    pub trigger: &'a str,
    /// The time the run is for.
    pub scheduled_for: &'a str,
    /// How late it is.
    pub late_by: Duration,
    /// The session status receipts go to, when there is one.
    pub report_to: Option<&'a str>,
    /// The login the session runs under, when its CLI has logins.
    pub account: Option<&'a AgentAccount>,
    /// Its permission or sandbox mode.
    pub permission: Option<&'a str>,
    /// Whether the mode was asked for (`explicit`) or is the safe default (`default`).
    pub permission_source: &'a str,
}

/// The first message of a session a schedule started: the prompt in the
/// envelope the server signs as itself (`from="droppen"`, as a status receipt
/// is), `kind="schedule"`, naming the schedule and the run, how the run came
/// about, the time it was for and how late it is. The session can tell a
/// timer from a person and from another session, and a run made up after
/// downtime says so in `trigger` and `late-by`. Like `start_session`'s
/// envelope it carries `created-by`, the `report-to` when there is one, the
/// login and the permission mode with where that came from.
pub fn wrap_schedule_prompt(envelope: &ScheduleEnvelope<'_>, prompt: &str) -> String {
    let report_attr = envelope
        .report_to
        .map(|to| format!(" report-to=\"{}\"", escape_attr(to)))
        .unwrap_or_default();
    let account_attr = envelope
        .account
        .map(|account| match account.id.as_deref() {
            Some(id) => format!(" account=\"{}\" account-id=\"{}\"", escape_attr(&account.name), escape_attr(id)),
            None => format!(" account=\"{LOCAL_LOGIN_MARKER}\""),
        })
        .unwrap_or_default();
    let perm_attr = envelope
        .permission
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| format!(" permission=\"{}\"", escape_attr(p)))
        .unwrap_or_default();
    let body = neutralize_closing_tags(prompt.trim());
    format!(
        "<cross-session-message from=\"{}\" from-name=\"Droppen\" kind=\"schedule\" created-by=\"schedule/{}\" schedule=\"{}\" schedule-name=\"{}\" run=\"{}\" trigger=\"{}\" scheduled-for=\"{}\" late-by=\"{}s\"{report_attr}{account_attr}{perm_attr} permission-source=\"{}\">\n\n{body}\n</cross-session-message>",
        crate::agents::status::STATUS_SENDER,
        escape_attr(envelope.schedule_id),
        escape_attr(envelope.schedule_id),
        escape_attr(envelope.schedule_name),
        escape_attr(envelope.run_id),
        escape_attr(envelope.trigger),
        escape_attr(envelope.scheduled_for),
        envelope.late_by.as_secs(),
        escape_attr(envelope.permission_source),
    )
}
