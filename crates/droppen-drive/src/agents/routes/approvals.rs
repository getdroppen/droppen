//! `[agents] approvals`: whether a session may approve for a person.
//!
//! While it is off, two things are refused, `403`, and written into the audit
//! log as refused:
//!
//! * an answer to a permission prompt or a question of another session, to
//!   allow as well as to deny ([`check_answer`]);
//! * the start of a session with a permission mode that is not known to keep
//!   its CLI's checks ([`check_start`], [`keeps_checks`]). A schedule needs no
//!   check of its own here: with such a mode it waits for a person whatever
//!   this says ([`crate::schedule::approval`]).
//!
//! An ACP agent's modes are its own, and none is known here: its `auto` may ask
//! nobody. So while it is off a session starts such an agent only in the mode
//! the agent starts in by itself: that one may be named ([`stays`]), and a
//! start that names none picks none for it ([`leaves_mode`]).
//!
//! It is asked at every request, so it holds for a session that was open
//! before the server started with it off. What a person answers or starts goes
//! through other routes, which do not ask. Nor does it stand in the way of a
//! message to a session that skips its checks already: a person opened that
//! one, or a session while this was on.
//!
//! It is no sandbox, as little as the approval of schedules
//! ([`crate::schedule::approval`]): a process that runs as the same user can
//! change the configuration or the instance's database.

use std::time::Instant;

use gotcha::axum::http::StatusCode;

use droppen_http::config::AgentApprovals;
use droppen_http::error::ApiError;
use droppen_provider::models::ModelsQuery;
use droppen_provider::ProviderRegistry;
use droppen_sessions::Source;

use super::super::bus::RefusalRecord;
use super::super::store::{self, AuditAction};
use super::resolve::truncate_chars;
use super::start::{Checked, Origin};
use super::MAX_TITLE_CHARS;
use crate::schedule::approval::permission_is_safe;
use crate::Drive;

/// The answer of one session to a prompt of another.
pub(super) struct Answer<'a> {
    /// The answering session.
    pub caller_ref: &'a str,
    /// The session whose prompt it is.
    pub target_ref: &'a str,
    /// The prompt, as the answer names it.
    pub request_id: &'a str,
    /// Why it was answered so.
    pub reason: &'a str,
}

/// What an answer is for.
#[derive(Clone, Copy)]
pub(super) enum Prompt {
    /// A tool's permission prompt.
    Permission,
    /// A question.
    Question,
}

/// Refuse `answer` while sessions may not approve for a person.
pub(super) fn check_answer(drive: &Drive, prompt: Prompt, answer: &Answer<'_>) -> Result<(), ApiError> {
    if drive.agents.limits().approvals == AgentApprovals::On {
        return Ok(());
    }
    let (action, what) = match prompt {
        Prompt::Permission => ("answer_permission_refused", "permission prompt"),
        Prompt::Question => ("answer_question_refused", "question"),
    };
    // As the caller wrote it: whether there is such a prompt was not looked up.
    let request_id = truncate_chars(answer.request_id, MAX_TITLE_CHARS);
    record(
        drive,
        &AuditAction {
            caller_ref: answer.caller_ref,
            action,
            target_ref: Some(answer.target_ref),
            request_id: Some(&request_id),
            summary: &format!("refused an answer to a {what}: [agents] approvals is off"),
            reason: Some(answer.reason),
            content: &format!("{request_id}:{}", answer.reason),
        },
    );
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        format!(
            "sessions may not answer each other's prompts on this device ([agents] approvals = \"off\"). A person has to answer this {what} in Droppen; do not retry."
        ),
    ))
}

/// Whether a session that starts in `permission` is known to keep its CLI's
/// checks: the modes a schedule may name without a person's approval, and one
/// that asks before every action, which no schedule may name.
pub(crate) fn keeps_checks(providers: &ProviderRegistry, source: Source, permission: &str) -> bool {
    let asks_every_time = providers
        .models(source)
        .is_some_and(|models| models.permission_asks_every_time(permission));
    asks_every_time || permission_is_safe(providers, source, permission)
}

/// Whether naming `permission` leaves the ACP agent `checked` starts in the
/// mode it starts in by itself, and that is not one known to skip checks.
async fn stays(drive: &Drive, checked: &Checked, permission: &str) -> bool {
    let (Some(agent), Some(models)) = (&checked.acp_agent, drive.providers.models(checked.source)) else {
        return false;
    };
    // First, so that a refusal starts no agent to ask.
    if crate::composer_prefs::is_dangerous(permission) {
        return false;
    }
    let query = ModelsQuery {
        source: checked.source,
        account_id: None,
        acp_agent: Some(agent.clone()),
    };
    models.starting_permission(&query).await.as_deref() == Some(permission)
}

/// Whether the start `checked` describes, which names no mode, leaves its ACP
/// agent in the one it starts in by itself: a session's does, while sessions
/// may not approve for a person. A schedule's gets the default it always got.
pub(super) fn leaves_mode(drive: &Drive, checked: &Checked, origin: &Origin) -> bool {
    drive.agents.limits().approvals == AgentApprovals::Off && checked.acp_agent.is_some() && matches!(origin, Origin::Agent { .. })
}

/// Refuse the start `checked` describes if its permission mode is not known to
/// keep the CLI's checks, while sessions may not approve for a person. One
/// that names no mode gets a safe default, or an ACP agent's own
/// ([`leaves_mode`]).
pub(super) async fn check_start(drive: &Drive, caller_ref: &str, checked: &Checked) -> Result<(), ApiError> {
    if drive.agents.limits().approvals == AgentApprovals::On {
        return Ok(());
    }
    let Some(permission) = checked.permission.as_deref() else {
        return Ok(());
    };
    if keeps_checks(&drive.providers, checked.source, permission) || stays(drive, checked, permission).await {
        return Ok(());
    }
    record(
        drive,
        &AuditAction {
            caller_ref,
            action: "start_session_refused",
            target_ref: None,
            request_id: None,
            summary: &format!(
                "refused to start a {} session in {} (permission={permission}): [agents] approvals is off",
                checked.source, checked.cwd
            ),
            reason: None,
            content: &checked.prompt,
        },
    );
    let why = match crate::composer_prefs::is_dangerous(permission) {
        true => "skips permission checks",
        false => "Droppen does not know, so it may skip permission checks",
    };
    let unnamed = match checked.acp_agent {
        Some(_) => "to start the agent in its own mode",
        None => "for the safe default",
    };
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        format!(
            "sessions may not start a session with the permission mode '{permission}' on this device ([agents] approvals = \"off\"): it is one that {why}. Nothing was started. Leave `permission` out {unnamed}, or ask a person to start the session in Droppen."
        ),
    ))
}

/// Write a refusal into the audit log, or, once, that more are not kept.
fn record(drive: &Drive, refusal: &AuditAction<'_>) {
    match drive.agents.note_refusal(refusal.caller_ref, Instant::now()) {
        RefusalRecord::Refusal => store::record_audit(&drive.paths, refusal),
        RefusalRecord::LimitReached => store::record_audit(
            &drive.paths,
            &AuditAction {
                caller_ref: refusal.caller_ref,
                action: "refusals_not_recorded",
                target_ref: None,
                request_id: None,
                summary: "[agents] approvals refused this session more often than is kept; the rest of this minute's refusals are not recorded",
                reason: None,
                content: "",
            },
        ),
        RefusalRecord::Nothing => {}
    }
}
