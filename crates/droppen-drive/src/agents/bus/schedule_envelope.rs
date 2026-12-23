//! The envelope around what a schedule says: the first message of a session it
//! started, and a message to a session that was there.

use std::time::Duration;

use super::{escape_attr, ignorable, neutralize_closing_tags};
use crate::agents::store::{AgentAccount, LOCAL_LOGIN_MARKER};

/// The run a schedule's envelope names.
#[derive(Debug, Clone, Copy)]
pub struct ScheduledRun<'a> {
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
}

/// What the envelope of a schedule's first message says.
pub struct ScheduleEnvelope<'a> {
    /// The run.
    pub run: ScheduledRun<'a>,
    /// The session status receipts go to, when there is one.
    pub report_to: Option<&'a str>,
    /// The login the session runs under, when its CLI has logins.
    pub account: Option<&'a AgentAccount>,
    /// Its permission or sandbox mode.
    pub permission: Option<&'a str>,
    /// Whether the mode was asked for (`explicit`) or is the safe default (`default`).
    pub permission_source: &'a str,
}

/// The start of the envelope of whatever `run` sends, up to and with
/// `late-by`, with `name`, its schedule's, as an attribute has it.
fn head(run: &ScheduledRun<'_>, name: &str) -> String {
    format!(
        "<cross-session-message from=\"{}\" from-name=\"Droppen\" kind=\"schedule\" created-by=\"schedule/{}\" schedule=\"{}\" schedule-name=\"{}\" run=\"{}\" trigger=\"{}\" scheduled-for=\"{}\" late-by=\"{}s\"",
        crate::agents::status::STATUS_SENDER,
        escape_attr(run.schedule_id),
        escape_attr(run.schedule_id),
        name,
        escape_attr(run.run_id),
        escape_attr(run.trigger),
        escape_attr(run.scheduled_for),
        run.late_by.as_secs(),
    )
}

/// A schedule's message to a session that is there already: `message` in the
/// envelope a session it starts gets, less what only a start decides (whom it
/// reports to, its login and its permission mode), and with who wrote it.
///
/// `written-by` is whoever last set the message or whom it goes to: `user` for
/// a person, a session's ref, or the ref of what else acts for one. A timer
/// says nothing of its own, and the envelope is signed by the server: without
/// it, words another session wrote would read as Droppen's.
///
/// The name is whatever its schedule was given, so it is made plain here
/// ([`plain_attr`]).
pub fn wrap_scheduled_message(run: &ScheduledRun<'_>, written_by: &str, message: &str) -> String {
    let head = head(run, &plain_attr(run.schedule_name));
    let body = neutralize_closing_tags(message.trim());
    format!("{head} written-by=\"{}\">\n\n{body}\n</cross-session-message>", plain_attr(written_by))
}

/// `text`, which somebody chose, as the value of an attribute that reads as it
/// is: a space for each control character and line break, none of the
/// characters that draw nothing or turn the text around, escaped, and its
/// lookalikes of an envelope's tag neutralized. In that order: what escaping
/// makes of a `<` is not to be escaped again.
fn plain_attr(text: &str) -> String {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    let plain: String = text
        .chars()
        .filter(|c| c.is_whitespace() || !ignorable(*c))
        .map(|c| if breaks(c) { ' ' } else { c })
        .collect();
    neutralize_closing_tags(&escape_attr(&plain))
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
        "{}{report_attr}{account_attr}{perm_attr} permission-source=\"{}\">\n\n{body}\n</cross-session-message>",
        head(&envelope.run, &escape_attr(envelope.run.schedule_name)),
        escape_attr(envelope.permission_source),
    )
}
