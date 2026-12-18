//! Antigravity's quota banner: a spent quota agy reports as the answer to a
//! turn it ends `end_turn` like any other ([`crate::limits::quota_banner`]),
//! read here as the limit it is.

use droppen_accounts::quota::UsageLogin;
use droppen_accounts::rest;
use droppen_accounts::rotation::{self, AHEAD_FRESH_MS, EXHAUSTED_PERCENT};
use droppen_acp::protocol::{ContentBlock, SessionUpdate};
use droppen_sessions::account::LimitClass;

use crate::limits::{quota_banner, Banner, BANNER_MAX_CHARS};
use crate::login::agy_model_family;

use super::Driver;

/// Past this many bytes what a turn said is not kept: four bytes a character
/// is more than any banner needs.
const KEPT_BYTES: usize = 4 * BANNER_MAX_CHARS;

/// Under this much gone, a window read in the last [`AHEAD_FRESH_MS`] is not
/// one a banner can say ran out.
const ROOM_PERCENT: f64 = 80.0;

/// A banner whose reset is within this of a window's names that window.
const SAME_RESET_MS: i64 = 15 * 60 * 1000;

/// What the account's own reading says of the quota a banner names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// A window it names is spent ([`EXHAUSTED_PERCENT`]).
    Spent,
    /// Every window it can name has room ([`ROOM_PERCENT`]).
    Room,
    /// No window it names was read recently, or not all have room.
    Unknown,
}

/// What the turn in flight said after its last tool call, and after the
/// agent's last usage update: the agent's text, while it is short enough to
/// be a banner.
///
/// agy reads out the context's usage once a reply of the model's is done. A
/// quota that runs out between two replies of one turn, with no tool call
/// between, ends it on the model's own words, the usage, then the banner: the
/// banner is all the turn said after that usage.
#[derive(Default)]
pub(super) struct LastWords {
    /// Since the last tool call.
    all: Words,
    /// Since the last usage update too.
    reply: Words,
}

/// Text said since some point of a turn, while it can be a banner.
#[derive(Default)]
struct Words {
    text: String,
    /// It said more than a banner, or something other than text.
    not_a_banner: bool,
}

impl Words {
    fn clear(&mut self) {
        self.text.clear();
        self.not_a_banner = false;
    }

    fn take(&mut self, content: &ContentBlock) {
        if self.not_a_banner {
            return;
        }
        match content {
            ContentBlock::Text { text } if self.text.len() + text.len() <= KEPT_BYTES => self.text.push_str(text),
            _ => {
                self.text.clear();
                self.not_a_banner = true;
            }
        }
    }

    /// The text, unless it cannot be a banner.
    fn text(&self) -> Option<&str> {
        (!self.not_a_banner).then_some(self.text.as_str())
    }
}

impl LastWords {
    /// Forget it: a new turn starts.
    pub(super) fn clear(&mut self) {
        self.all.clear();
        self.reply.clear();
    }

    /// Take in one update of the turn. A tool call starts its last words
    /// afresh: a banner is what comes after the work, if any was done. A
    /// usage update starts the last reply's.
    pub(super) fn note(&mut self, update: &SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                self.all.take(&chunk.content);
                self.reply.take(&chunk.content);
            }
            SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_) => self.clear(),
            SessionUpdate::UsageUpdate(_) => self.reply.clear(),
            _ => {}
        }
    }

    /// What can be a banner: all of the last words, then the last reply's.
    fn texts(&self) -> impl Iterator<Item = &str> {
        [&self.all, &self.reply].into_iter().filter_map(Words::text)
    }
}

impl Driver {
    /// The banner a turn that ended with `stop` really ended on, when it did:
    /// agy said its quota is spent rather than answering. The words alone do
    /// not make it one ([`quota_banner`]). Then the account's own reading of
    /// the quota they name decides ([`Driver::own_reading`]): spent, it is a
    /// refusal; with room, it is not, whatever said it, so a model that quotes
    /// the banner whole on a healthy account is still answering. Without a
    /// reading to go by, the CLI's own marks decide; a refusal the reading has
    /// not caught up with yet is still one.
    pub(super) fn quota_refusal(&self, stop: &str, current_model: Option<&str>) -> Option<String> {
        if stop == "cancelled" {
            return None;
        }
        let (said, banner) = self.turn.said.texts().find_map(|said| Some((said, quota_banner(said, current_model)?)))?;
        let refused = match self.own_reading(&banner, current_model) {
            Reading::Spent => true,
            Reading::Room => false,
            Reading::Unknown => banner.marked,
        };
        refused.then(|| said.trim().to_string())
    }

    /// What this process' account's reading says of the quota `banner` names.
    ///
    /// Antigravity reads out a five-hour and a weekly window per model family
    /// (`agy usage`), and its banner names neither: only the family, through
    /// the model, and when the quota comes back. So the windows it can be are
    /// the family's, less the five-hour one when the quota comes back further
    /// out than that window can; and when one of them resets with the banner
    /// ([`SAME_RESET_MS`]), that one. Each must have been read in the last
    /// [`AHEAD_FRESH_MS`] and be still to reset to say anything.
    fn own_reading(&self, banner: &Banner, current_model: Option<&str>) -> Reading {
        let Some(account_id) = self.account_id.as_deref() else {
            return Reading::Unknown;
        };
        let now = rest::now_ms();
        let family = match banner.verdict.scope.as_str() {
            scope @ ("gemini" | "3p") => Some(scope),
            _ => agy_model_family(current_model),
        };
        let windows: Vec<rotation::Window> = self
            .host
            .quota
            .cached(&UsageLogin::Account(account_id.to_string()))
            .windows
            .iter()
            .map(rotation::Window::from_quota)
            .collect();
        let mut named: Vec<&rotation::Window> = windows
            .iter()
            .filter(|window| rotation::relevant(&window.label, family))
            .filter(|window| banner.verdict.class != LimitClass::Weekly || !five_hour(&window.label))
            .collect();
        let resets_with = |window: &&rotation::Window| {
            banner
                .verdict
                .until_ms
                .zip(window.resets_at_ms)
                .is_some_and(|(until, resets)| until.abs_diff(resets) <= SAME_RESET_MS.unsigned_abs())
        };
        if named.iter().any(resets_with) {
            named.retain(resets_with);
        }
        let fresh: Vec<&rotation::Window> = named
            .iter()
            .copied()
            .filter(|window| window.read_at_ms.is_some_and(|at| now.saturating_sub(at) < AHEAD_FRESH_MS))
            .filter(|window| window.resets_at_ms.is_none_or(|at| at > now))
            .collect();
        if fresh.iter().any(|window| window.used_percent >= EXHAUSTED_PERCENT) {
            Reading::Spent
        } else if !named.is_empty() && fresh.len() == named.len() && fresh.iter().all(|window| window.used_percent < ROOM_PERCENT) {
            Reading::Room
        } else {
            Reading::Unknown
        }
    }
}

/// Whether a window of this label is a five-hour one (`5h`, `5h (Gemini)`).
fn five_hour(label: &str) -> bool {
    label == "5h" || label.starts_with("5h (")
}

#[cfg(test)]
mod last_words_tests;
