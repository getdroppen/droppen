//! Turbo: an ACP session whose agent process runs with the agent's own
//! "skip every permission prompt" flag, in the agent's own most permissive
//! mode ([`droppen_provider::models::TURBO_PERMISSION`]).
//!
//! An agent driven over ACP stops at every tool permission it asks the client
//! for, and may offer no mode in which it stops asking: Antigravity's most
//! permissive, `auto`, still asks before anything it takes to be irreversible.
//! What it does offer is a process flag, `agy acp --dangerously-skip-permissions`.
//! For Antigravity, Turbo is both: that flag, on the one process of the one
//! session that picked it, and the agent's mode set to `auto` once the session
//! is open in it ([`Skip`]).
//!
//! * Only an agent whose flag is known here offers Turbo ([`skip`]): known by
//!   its id *and* by the program it runs, so an `agy` agent pointed at another
//!   CLI gets no flag. Every other ACP agent shows no Turbo at all.
//! * The flag goes on that session's process only: never on the agent's
//!   configured command line, which every session and the option probe share,
//!   and never on the probe. One process runs one session.
//! * Switching restarts the session's process with or without the flag and
//!   reopens the session (`session/load`), between turns: a turn in flight is
//!   never cut short for it, and the restart stops whatever the agent was
//!   running in the background. After every Turbo start the mode is set again,
//!   as a reloaded session may come back in its default; leaving Turbo sets
//!   the session's picked mode back.
//! * A process that will not start with the flag is started without it: the
//!   session is told, its stored pick is put back to the mode it runs in, and
//!   nothing tries the flag again until Turbo is picked again. A mode that will
//!   not set leaves the flag on — that is what Turbo is — and says so.
//! * A session reopened with no pick of a mode starts without it.

use std::path::Path;

use crate::agents::AcpAgent;

pub(crate) use droppen_provider::models::TURBO_PERMISSION as ID;

/// What the composer calls it.
pub(crate) const LABEL: &str = "Turbo";

/// What choosing it means, beside its name in the composer.
pub(crate) const DESCRIPTION: &str = "Restarts this session's agent with its skip-all-permissions flag and its most permissive mode: every tool call, terminal commands included, goes ahead unasked. Switching it on or off restarts the agent, which stops its background tasks";

/// What Turbo is for one agent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Skip {
    /// The arguments its process is started with, after its own.
    pub(crate) args: &'static [&'static str],
    /// Its own mode the session is set to once open in that process.
    pub(crate) mode: &'static str,
}

/// The agents whose skip-all flag is known: by the id Droppen configures them
/// under, the program they run, and what Turbo is for them. Antigravity's flag
/// is documented by `agy acp --help` ("Auto-approve all tool permission
/// requests") and checked against agy 1.5.18: a session made without it is
/// reopened with it by `session/load`.
const SKIPS: &[(&str, &str, Skip)] = &[(
    "agy",
    "agy",
    Skip {
        args: &["--dangerously-skip-permissions"],
        mode: "auto",
    },
)];

/// What Turbo is for `agent`, when its flag is known: its id and the program
/// its command names are both the ones listed. `None` when it offers no Turbo.
pub(crate) fn skip(agent: &AcpAgent) -> Option<&'static Skip> {
    let program = Path::new(agent.command.trim()).file_name().and_then(|name| name.to_str()).unwrap_or_default();
    SKIPS
        .iter()
        .find(|(id, runs, _)| *id == agent.id && *runs == program)
        .map(|(_, _, skip)| skip)
}

/// Whether `permission` is Turbo.
pub(crate) fn is(permission: &str) -> bool {
    permission == ID
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, command: &str) -> AcpAgent {
        AcpAgent {
            id: id.into(),
            name: id.into(),
            command: command.into(),
            args: vec!["acp".into()],
            env: vec![],
            last_check: None,
        }
    }

    #[test]
    fn only_antigravity_running_agy_has_a_known_skip_flag() {
        let agy = skip(&agent("agy", "agy")).expect("agy");
        assert_eq!((agy.args, agy.mode), (&["--dangerously-skip-permissions"][..], "auto"));
        assert!(skip(&agent("agy", " /Users/ada/.local/bin/agy ")).is_some(), "by its path too");
        for (id, command) in [("agy", "gemini"), ("agy", "/usr/bin/agy-wrapper"), ("agy", "/opt/agy/bin/claude"), ("gemini", "agy"), ("fake", "agy"), ("AGY", "agy")] {
            assert_eq!(skip(&agent(id, command)), None, "{id} running {command}");
        }
    }
}
