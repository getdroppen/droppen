//! How long a message for a session with no process may wait for its agent:
//! the limits an agent driven over ACP is started and its session opened
//! under, and what they add up to at worst. What a caller of the agent bus
//! whose call may start such an agent has to allow for.

use std::time::Duration;

/// How long an agent driven over ACP may take to start and open a session.
///
/// Generous: `initialize` may import a whole framework and its plugins (an
/// agent may be a Python program), and `session/load` reads and replays the
/// whole history.
pub const AGENT_START_TIMEOUT: Duration = Duration::from_secs(120);

/// How many tries' time opening a session with the instance's extra MCP
/// servers has in all: one for `initialize`, and one for each of the at most
/// three tries at the session after it.
pub const AGENT_OPEN_TRIES: u32 = 4;

/// What ending an agent that ran out of time and starting the next one may
/// take besides the limits: the kill waited out, the last of its stderr read.
pub const AGENT_RESTART_SLACK: Duration = Duration::from_secs(10);

/// The longest one opening of a session takes with tries of `try_timeout`
/// and starts of `start_timeout`, the time between its processes aside
/// ([`AGENT_RESTART_SLACK`]): every try's time on the first process —
/// `initialize` slow, then each try with the extra servers refused or out of
/// time — and after it a second process's whole start without them.
pub const fn agent_open_budget(try_timeout: Duration, start_timeout: Duration) -> Duration {
    let millis = AGENT_OPEN_TRIES as u128 * try_timeout.as_millis() + start_timeout.as_millis();
    Duration::from_millis(millis as u64)
}

/// The longest a message for a session with no process waits, at worst, for
/// its provider to open the session: two openings at the providers' limits,
/// and the time between processes in each. An Antigravity session its agent
/// will not reopen is opened anew; an ACP agent's one opening, after the
/// start that learns what it offers, takes less. A wait at the spawn gate
/// behind another start is not counted.
pub const AGENT_OPEN_BUDGET: Duration = {
    let one = agent_open_budget(AGENT_START_TIMEOUT, AGENT_START_TIMEOUT).as_millis() + AGENT_RESTART_SLACK.as_millis();
    Duration::from_millis((2 * one) as u64)
};

#[cfg(test)]
mod tests {
    use super::*;

    /// One opening: four tries' time on the first process and a whole start
    /// on the second, ten minutes at the limits; two of them, and the time
    /// between processes, twenty minutes and twenty seconds.
    #[test]
    fn the_budget_is_two_openings_at_the_limits() {
        assert_eq!(agent_open_budget(AGENT_START_TIMEOUT, AGENT_START_TIMEOUT), Duration::from_secs(600));
        assert_eq!(
            agent_open_budget(Duration::from_millis(300), Duration::from_millis(500)),
            Duration::from_millis(1_700)
        );
        assert_eq!(AGENT_OPEN_BUDGET, Duration::from_secs(1_220));
    }
}
