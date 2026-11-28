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
//! What Turbo answers with is the agent's own allow-this-once option, and
//! nothing else: an "always" answer is remembered by the agent, in its own
//! settings (Antigravity keeps them as global permission grants), beyond this
//! session and beyond Turbo, and nothing Turbo does may outlive it. A request
//! that offers no allow-once option goes to the user as it would without Turbo.
//!
//! Leaving Turbo takes effect at once — a pick of another mode in the
//! composer, a message in another mode, a switch that failed, the process
//! ending — while going into it waits for the next message that picks it.

use droppen_sessions::delivery::{PermissionOption, PermissionOptionKind};

pub(crate) use droppen_provider::models::TURBO_PERMISSION as ID;

/// What the composer calls it.
pub(crate) const LABEL: &str = "Turbo";

/// What choosing it means, beside its name in the composer.
pub(crate) const DESCRIPTION: &str = "Auto-approves every tool call, terminal commands included";

/// Whether `permission` is Turbo.
pub(crate) fn is(permission: &str) -> bool {
    permission == ID
}

/// A mode Turbo may switch the agent to as a fallback: not a planning one, in
/// which an agent writes nothing, and not one that drops the agent's own
/// checks ([`droppen_provider::models::is_dangerous_permission`]: a skip-all
/// mode would answer what Turbo is there to see, and nobody would), nor an
/// agent's own `turbo`, which is not Droppen's and says nothing of what it does.
fn safe_fallback(mode: &str) -> bool {
    !mode.eq_ignore_ascii_case("plan") && !droppen_provider::models::is_dangerous_permission(mode) && !mode.eq_ignore_ascii_case(ID)
}

/// The agent's own mode a session in Turbo runs in, out of the modes it
/// offers (`offered`) and the one a fresh session of it starts in (`fresh`):
/// its most permissive short of planning that still asks, which is `auto`
/// where it has one, then its accept-edits mode (`accept-edits`, `acceptEdits`
/// or `autoEdit`, as agents spell it), then its default, then the
/// first it offers that is neither planning nor a skip-all. `None` when none
/// is: the session's mode is then left as it is.
pub(crate) fn agent_mode<'a>(offered: &[&'a str], fresh: Option<&str>) -> Option<&'a str> {
    let find = |wanted: &str| offered.iter().copied().find(|mode| *mode == wanted);
    find("auto")
        .or_else(|| find("accept-edits"))
        .or_else(|| find("acceptEdits"))
        .or_else(|| find("autoEdit"))
        .or_else(|| fresh.and_then(find).filter(|mode| safe_fallback(mode)))
        .or_else(|| find("default"))
        .or_else(|| offered.iter().copied().find(|mode| safe_fallback(mode)))
}

/// The option Turbo answers a permission request with: the agent's
/// allow-this-once option. `None` when it offers none — only an "always"
/// one, or only rejections — and the request goes to the user.
pub(crate) fn allow_option(options: &[PermissionOption]) -> Option<&PermissionOption> {
    options.iter().find(|option| option.kind == PermissionOptionKind::AllowOnce)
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

    /// No fallback is a mode that skips the agent's own checks, or the agent's
    /// own `turbo`: not when a fresh session starts in it, and not when it is
    /// first. With nothing safe left, the mode is left alone.
    #[test]
    fn the_agents_mode_is_never_a_skip_all_or_its_own_turbo() {
        assert_eq!(agent_mode(&["turbo", "careful"], Some("turbo")), Some("careful"), "fresh in its own turbo");
        assert_eq!(agent_mode(&["Turbo", "ask"], Some("Turbo")), Some("ask"));
        assert_eq!(agent_mode(&["bypassPermissions", "ask", "plan"], None), Some("ask"), "a skip-all first");
        assert_eq!(agent_mode(&["yolo", "default"], Some("yolo")), Some("default"), "fresh in a skip-all");
        for skip_all in ["bypassPermissions", "full-access", "danger-full-access", "bypass-all", "yolo", "turbo"] {
            assert_eq!(agent_mode(&[skip_all, "plan"], Some(skip_all)), None, "{skip_all}: nothing safe, left alone");
        }
        // A skip-all is one in any case.
        assert_eq!(agent_mode(&["YOLO", "Bypass-All", "ask"], Some("YOLO")), Some("ask"));
        assert_eq!(agent_mode(&["Yolo", "plan"], Some("Yolo")), None);
        // Gemini CLI's modes: its accept-edits spelling, never `yolo`.
        assert_eq!(agent_mode(&["default", "autoEdit", "yolo"], Some("default")), Some("autoEdit"));
        assert_eq!(agent_mode(&["default", "yolo"], Some("yolo")), Some("default"));
    }

    fn option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
        PermissionOption {
            id: id.into(),
            name: id.into(),
            kind,
        }
    }

    #[test]
    fn turbo_answers_only_with_allow_once_and_never_always_or_reject() {
        use PermissionOptionKind::*;
        let all = [option("always", AllowAlways), option("once", AllowOnce), option("no", RejectOnce)];
        assert_eq!(allow_option(&all).map(|option| option.id.as_str()), Some("once"));
        let always = [option("no", RejectOnce), option("always", AllowAlways)];
        assert_eq!(allow_option(&always), None, "only an \"always\": the user decides, nothing outlives Turbo");
        let none = [option("no", RejectOnce), option("never", RejectAlways), option("other", Other)];
        assert_eq!(allow_option(&none), None, "no allow option: the user decides");
    }
}
