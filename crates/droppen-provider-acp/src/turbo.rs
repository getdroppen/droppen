//! Turbo: Droppen's own permission mode for an ACP session
//! ([`droppen_provider::models::TURBO_PERMISSION`]).
//!
//! An agent driven over ACP stops at every tool permission it asks the client
//! for (`session/request_permission`), and an agent may offer no mode in which
//! it stops asking: Antigravity's most permissive, `auto`, still asks before
//! anything it takes to be irreversible, terminal commands and file writes
//! included. A session in Turbo is one the user wants to run unattended, so
//! this server answers those requests itself, at once, with the agent's own
//! allow option, and the agent runs in its most permissive mode short of
//! planning so it asks as little as it will.
//!
//! It is a mode of the session, not of the agent's process. The process is
//! started the same way in every mode (no flag of the agent's own skips its
//! checks), so a session goes into Turbo and back out with its next message,
//! like any other mode, and every request it answers is one this server saw:
//! each is written down as answered by Turbo, in the session's permission
//! list and its transcript.
//!
//! What Turbo answers with is the agent's own allow option, preferring the one
//! that allows this call only: an "always" answer may be remembered by the
//! agent, in its own settings, beyond this session and beyond Turbo. A request
//! that offers no allow option at all goes to the user as it would without
//! Turbo.

use droppen_sessions::delivery::{PermissionOption, PermissionOptionKind};

pub(crate) use droppen_provider::models::TURBO_PERMISSION as ID;

/// What the composer calls it.
pub(crate) const LABEL: &str = "Turbo";

/// What choosing it means, beside its name in the composer.
pub(crate) const DESCRIPTION: &str = "Auto-approves every tool call, terminal commands included";

/// Who a request Turbo answered is recorded as answered by.
pub(crate) const ANSWERED_BY: &str = "Turbo";

/// Whether `permission` is Turbo.
pub(crate) fn is(permission: &str) -> bool {
    permission == ID
}

/// A planning mode: one in which an agent only plans, and writes nothing.
fn plans(mode: &str) -> bool {
    mode.eq_ignore_ascii_case("plan")
}

/// The agent's own mode a session in Turbo runs in, out of the modes it
/// offers (`offered`) and the one a fresh session of it starts in (`fresh`):
/// its most permissive short of planning, which is `auto` where it has one,
/// then its accept-edits mode, then its default. `None` when every mode it
/// offers only plans: the session's mode is then left as it is.
pub(crate) fn agent_mode<'a>(offered: &[&'a str], fresh: Option<&str>) -> Option<&'a str> {
    let find = |wanted: &str| offered.iter().copied().find(|mode| *mode == wanted);
    find("auto")
        .or_else(|| find("accept-edits"))
        .or_else(|| find("acceptEdits"))
        .or_else(|| fresh.and_then(find).filter(|mode| !plans(mode)))
        .or_else(|| find("default"))
        .or_else(|| offered.iter().copied().find(|mode| !plans(mode) && !is(mode)))
}

/// The option Turbo answers a permission request with: the agent's
/// allow-this-once option, else the one that allows it always; `None` when it
/// offers neither, and the request goes to the user.
pub(crate) fn allow_option(options: &[PermissionOption]) -> Option<&PermissionOption> {
    let of = |kind: PermissionOptionKind| options.iter().find(|option| option.kind == kind);
    of(PermissionOptionKind::AllowOnce).or_else(|| of(PermissionOptionKind::AllowAlways))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agents_mode_is_its_most_permissive_short_of_planning() {
        let agy = ["default", "accept-edits", "auto", "plan"];
        assert_eq!(agent_mode(&agy, Some("default")), Some("auto"));
        assert_eq!(agent_mode(&["default", "accept-edits", "plan"], Some("default")), Some("accept-edits"));
        // The spelling Claude Code's ACP adapter uses; its bypass mode is not
        // Turbo's: under it the agent would ask nothing, and nothing would be
        // seen.
        assert_eq!(agent_mode(&["default", "acceptEdits", "plan", "bypassPermissions"], None), Some("acceptEdits"));
        // Neither: the agent's own default, unless that is planning.
        assert_eq!(agent_mode(&["ask", "plan", "code"], Some("code")), Some("code"));
        assert_eq!(agent_mode(&["plan", "default"], Some("plan")), Some("default"));
        assert_eq!(agent_mode(&["plan", "write"], Some("plan")), Some("write"));
        assert_eq!(agent_mode(&["read-only", "plan"], None), Some("read-only"));
        // Only planning to offer: the mode is left alone.
        assert_eq!(agent_mode(&["plan", "Plan"], Some("plan")), None);
        assert_eq!(agent_mode(&[], None), None);
    }

    fn option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
        PermissionOption {
            id: id.into(),
            name: id.into(),
            kind,
        }
    }

    #[test]
    fn turbo_answers_with_allow_once_before_allow_always_and_never_rejects() {
        use PermissionOptionKind::*;
        let all = [option("always", AllowAlways), option("once", AllowOnce), option("no", RejectOnce)];
        assert_eq!(allow_option(&all).map(|option| option.id.as_str()), Some("once"));
        let always = [option("no", RejectOnce), option("always", AllowAlways)];
        assert_eq!(allow_option(&always).map(|option| option.id.as_str()), Some("always"));
        let none = [option("no", RejectOnce), option("never", RejectAlways), option("other", Other)];
        assert_eq!(allow_option(&none), None, "no allow option: the user decides");
    }
}
