//! A turn that failed after `auto` mode could not check its tool calls.
//!
//! In `auto` mode claude asks a second model whether a tool call is safe. An
//! account or a gateway that does not serve that request leaves it without an
//! answer, and claude then refuses the call. The turn still runs to its end,
//! and its `result` is an error whose text is only what the model said last,
//! which seldom gives the reason. What does is on the refused calls: claude
//! 2.1.354 marks each with why nothing checked it, and a call that was checked
//! and found unsafe has no mark. Older ones (2.1.312) mark nothing.

use serde::Deserialize;
use serde_json::Value;

/// What a turn that failed so is reported to have failed on: in the session,
/// in a schedule's run, on the phone and in a status receipt, which has room
/// for 200 characters.
///
/// "May not": claude marks an outage of the check the same way. The web app
/// knows the message by its first sentence (`auto-mode-failure.ts`) and says
/// it in the reader's language.
pub(super) const UNCHECKED: &str = "Some actions did not run: auto mode's safety check was unavailable. This account or gateway may not support it. Set the task's or session's permission to acceptEdits: commands then wait for approval.";

/// What calls that went unchecked have to do with how a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unchecked {
    /// Nothing: there were none, or the turn did not fail.
    Nothing,
    /// They are what it failed on.
    Cause,
    /// It failed on something else, a limit or a lost connection, after some
    /// went unchecked: two things for a person to see to, neither of which
    /// says anything about the other.
    Beside,
}

/// The fields of a `result` line that say so.
#[derive(Deserialize)]
struct Ending {
    is_error: bool,
    subtype: String,
    /// How the turn came to its end: `completed`, unless something broke it
    /// off.
    terminal_reason: Option<String>,
    permission_denials: Vec<Denial>,
}

/// A tool call that did not run.
#[derive(Deserialize)]
struct Denial {
    auto_mode_unchecked: Option<Why>,
}

/// Why nothing checked a call.
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Why {
    /// The request for a check brought no answer that is one.
    NoVerdict,
    /// The check does not run for this session at all.
    NoCheckInSession,
    /// Another reason. One is known, `nobody_to_ask`, and that is not about
    /// `auto` mode: the mode asks a person, and there is none.
    #[serde(other)]
    Other,
}

impl Unchecked {
    /// What `result`, claude's line of that name, says of it.
    pub(super) fn of(result: &Value) -> Self {
        let Ok(ending) = Ending::deserialize(result) else {
            return Self::Nothing;
        };
        let any = ending
            .permission_denials
            .iter()
            .any(|denial| matches!(denial.auto_mode_unchecked, Some(Why::NoVerdict | Why::NoCheckInSession)));
        if !ending.is_error || !any {
            Self::Nothing
        } else if ending.subtype == "success" && ending.terminal_reason.as_deref() == Some("completed") {
            Self::Cause
        } else {
            Self::Beside
        }
    }
}

#[cfg(test)]
mod tests;
