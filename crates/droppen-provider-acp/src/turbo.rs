//! Turbo: an ACP session whose agent process runs with the agent's own
//! "skip every permission prompt" flag ([`droppen_provider::models::TURBO_PERMISSION`]).
//!
//! An agent driven over ACP stops at every tool permission it asks the client
//! for, and may offer no mode in which it stops asking: Antigravity's most
//! permissive, `auto`, still asks before anything it takes to be irreversible.
//! What it does offer is a process flag, `agy acp --dangerously-skip-permissions`.
//! Turbo is that flag, on the one process of the one session that picked it.
//!
//! * Only an agent whose flag is known here offers Turbo ([`skip_flag`]);
//!   every other ACP agent shows no Turbo at all.
//! * The flag goes on that session's process only: never on the agent's
//!   configured command line, which every session and the option probe share,
//!   and never on the probe. One process runs one session.
//! * Switching restarts the session's process with or without the flag and
//!   reopens the session (`session/load`), between turns: a turn in flight is
//!   never cut short for it. A process that will not start with the flag is
//!   started without it, and the session is told.
//! * A session reopened with no pick of a mode starts without it.

pub(crate) use droppen_provider::models::TURBO_PERMISSION as ID;

/// What the composer calls it.
pub(crate) const LABEL: &str = "Turbo";

/// What choosing it means, beside its name in the composer.
pub(crate) const DESCRIPTION: &str =
    "Runs the agent with its own skip-all-permissions flag: every tool call, terminal commands included, goes ahead unasked";

/// The agents whose skip-all flag is known, by the id Droppen configures them
/// under, and the arguments it is. Antigravity's is documented by `agy acp --help`
/// ("Auto-approve all tool permission requests") and checked against agy 1.5.18:
/// a session made without it is reopened with it by `session/load`.
const SKIP_FLAGS: &[(&str, &[&str])] = &[("agy", &["--dangerously-skip-permissions"])];

/// The arguments that make `agent`'s process skip every permission prompt, when
/// they are known; `None` when the agent offers no Turbo.
pub(crate) fn skip_flag(agent: &str) -> Option<&'static [&'static str]> {
    SKIP_FLAGS.iter().find(|(id, _)| *id == agent).map(|(_, args)| *args)
}

/// Whether `permission` is Turbo.
pub(crate) fn is(permission: &str) -> bool {
    permission == ID
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_antigravity_has_a_known_skip_flag() {
        assert_eq!(skip_flag("agy"), Some(&["--dangerously-skip-permissions"][..]));
        for other in ["gemini", "claude-acp", "opencode", "bub", "fake", "AGY"] {
            assert_eq!(skip_flag(other), None, "{other}");
        }
    }
}
