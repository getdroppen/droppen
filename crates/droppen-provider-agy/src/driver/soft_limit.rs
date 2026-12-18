//! Antigravity's quota banner: a spent quota agy reports as the answer to a
//! turn it ends `end_turn` like any other ([`crate::limits::quota_banner`]),
//! read here as the limit it is.

use droppen_accounts::quota::UsageLogin;
use droppen_accounts::rest;
use droppen_accounts::rotation::{self, EXHAUSTED_PERCENT};
use droppen_acp::protocol::{ContentBlock, SessionUpdate};

use crate::limits::{quota_banner, BANNER_MAX_CHARS};
use crate::login::agy_model_family;

use super::Driver;

/// Past this many bytes what a turn said is not kept: four bytes a character
/// is more than any banner needs.
const KEPT_BYTES: usize = 4 * BANNER_MAX_CHARS;

/// What the turn in flight said after its last tool call: the agent's text,
/// while it is short enough to be a banner.
#[derive(Default)]
pub(super) struct LastWords {
    text: String,
    /// It said more than a banner, or something other than text.
    not_a_banner: bool,
}

impl LastWords {
    /// Forget it: a new turn starts.
    pub(super) fn clear(&mut self) {
        self.text.clear();
        self.not_a_banner = false;
    }

    /// Take in one update of the turn. A tool call starts its last words
    /// afresh: a banner is what comes after the work, if any was done.
    pub(super) fn note(&mut self, update: &SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(chunk) if !self.not_a_banner => match &chunk.content {
                ContentBlock::Text { text } if self.text.len() + text.len() <= KEPT_BYTES => self.text.push_str(text),
                _ => {
                    self.text.clear();
                    self.not_a_banner = true;
                }
            },
            SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_) => self.clear(),
            _ => {}
        }
    }

    /// The text, unless it cannot be a banner.
    fn text(&self) -> Option<&str> {
        (!self.not_a_banner).then_some(self.text.as_str())
    }
}

impl Driver {
    /// The banner a turn that ended with `stop` really ended on, when it did:
    /// agy said its quota is spent rather than answering. The words alone do
    /// not make it one ([`quota_banner`]): they must carry the CLI's own
    /// marks, or the account's own reading must say the quota is gone. So a
    /// model that quotes the banner, at whatever length, is still answering;
    /// and a refusal the reading has not caught up with yet is still one.
    pub(super) fn quota_refusal(&self, stop: &str, current_model: Option<&str>) -> Option<String> {
        if stop == "cancelled" {
            return None;
        }
        let said = self.turn.said.text()?;
        let banner = quota_banner(said, current_model)?;
        (banner.marked || self.own_window_spent(current_model)).then(|| said.trim().to_string())
    }

    /// Whether this process' account has a window this session's model uses
    /// read as spent ([`EXHAUSTED_PERCENT`]), recently enough to go by.
    fn own_window_spent(&self, current_model: Option<&str>) -> bool {
        let Some(account_id) = self.account_id.as_deref() else {
            return false;
        };
        let own: Vec<rotation::Window> = self
            .host
            .quota
            .cached(&UsageLogin::Account(account_id.to_string()))
            .windows
            .iter()
            .map(rotation::Window::from_quota)
            .collect();
        rotation::near_window(&own, agy_model_family(current_model), EXHAUSTED_PERCENT, rest::now_ms()).is_some()
    }
}
