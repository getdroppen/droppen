//! The two switches of `[agents]`, `schedules` and `approvals`: what the log
//! says of them when the server starts, and how much of what `approvals`
//! refuses goes on record.
//!
//! A refusal is an audit row like any other, and the audit log keeps a fixed
//! number of rows. A session that asks again and again would push out what
//! others did, so only [`REFUSALS_KEPT`] of its refusals a minute are kept,
//! and one row more that says so.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use droppen_http::config::{AgentApprovals, AgentsSettings};

use super::AgentsBus;

/// How many refusals of one session go on record within [`REFUSAL_WINDOW`].
/// Fixed, unlike `max_answers_per_minute`, which may be unlimited.
pub(in crate::agents) const REFUSALS_KEPT: u32 = 20;
/// How long a session's refusals are counted together, from the first.
const REFUSAL_WINDOW: Duration = Duration::from_secs(60);

/// What of a refused call goes into the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::agents) enum RefusalRecord {
    /// The refusal.
    Refusal,
    /// That there were more than [`REFUSALS_KEPT`], and the rest of this
    /// window's are not kept.
    LimitReached,
    /// Nothing: the log says already that some are not kept.
    Nothing,
}

/// The refusals of each session in its window: when that began, and how many.
#[derive(Default)]
pub(super) struct Refusals {
    windows: Mutex<HashMap<String, (Instant, u32)>>,
}

impl AgentsBus {
    /// Count a refused call of `caller_key`, and say what of it to keep.
    pub(in crate::agents) fn note_refusal(&self, caller_key: &str, now: Instant) -> RefusalRecord {
        let mut windows = self.refusals.windows.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|_, (began, _)| now.saturating_duration_since(*began) < REFUSAL_WINDOW);
        let (_, count) = windows.entry(caller_key.to_string()).or_insert((now, 0));
        *count = count.saturating_add(1);
        match *count {
            count if count <= REFUSALS_KEPT => RefusalRecord::Refusal,
            count if count == REFUSALS_KEPT + 1 => RefusalRecord::LimitReached,
            _ => RefusalRecord::Nothing,
        }
    }
}

/// Say in the log what is out of the ordinary: a word a switch does not have,
/// and `approvals` turned off, so that whoever turned it off can see it took.
pub(super) fn log(settings: &AgentsSettings) {
    if let Some(word) = settings.unknown_schedules() {
        tracing::warn!(
            schedules = word,
            "[agents] schedules is none of manage, read and off; sessions get no schedule tools"
        );
    }
    if let Some(word) = settings.unknown_approvals() {
        tracing::warn!(approvals = word, "[agents] approvals is neither on nor off; it is taken as off");
    }
    if settings.approvals() == AgentApprovals::Off {
        tracing::info!("[agents] approvals is off: sessions cannot answer each other's prompts, nor start one that skips permission checks");
    }
}

#[cfg(test)]
mod tests;
