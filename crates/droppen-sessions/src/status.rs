//! Core session identity, status, activity, ownership scope, and chat
//! exclusion-path primitives shared across this crate.

use std::path::PathBuf;

use droppen_instance::paths::Paths;
use gotcha::Schematic;
use serde::{Deserialize, Serialize};

#[cfg(doc)]
use crate::models::SessionSummary;
#[cfg(doc)]
use crate::resident::ResidentInfo;

/// Which CLI a session belongs to.
// Ordered as declared: `TranscriptSources` lists the sources in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Claude Code.
    Claude,
    /// OpenAI Codex.
    Codex,
    /// Antigravity CLI (`agy`).
    Agy,
    /// An agent run over the Agent Client Protocol: any of the agents the user
    /// configured (`acp_agent`); which one is the session's
    /// [`SessionSummary::acp_agent`].
    Acp,
}

impl Source {
    /// The wire name, as it appears in a path.
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Claude => "claude",
            Source::Codex => "codex",
            Source::Agy => "agy",
            Source::Acp => "acp",
        }
    }

    /// Parse a wire name (`"claude"`, `"codex"`, `"acp"`), staying in lockstep
    /// with `Source`'s serde representation.
    pub fn parse(raw: &str) -> Option<Self> {
        serde_json::from_value(serde_json::Value::String(raw.to_string())).ok()
    }
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a session is doing anything right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    /// No live CLI process is attached.
    Idle,
    /// A live CLI process is working.
    Running,
    /// A live CLI process is waiting on the user.
    Waiting,
}

/// Whether anything is in flight for a session, in one word.
///
/// [`SessionStatus`] is a *guess*: it comes from a live-process registration
/// plus a heuristic over the tail of the transcript, and both halves are wrong
/// in the cases that matter most — a turn whose recent writing is all
/// sidechain reads as `waiting`, and a message queued behind a turn is
/// invisible to it entirely. This is the answer the driver gives, and where
/// this server holds the process it is not a guess at all.
///
/// Deliberately one word rather than a set of flags. The question a list row
/// has to answer is "is this session doing something, and if not, why is my
/// message not moving" — four answers cover it, and the detail is on
/// [`ResidentInfo`] for whoever wants it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum SessionActivity {
    /// A turn is in flight — or a process is starting to run one.
    Working,
    /// No turn is in flight, but messages are waiting to go in. Either the
    /// session is between turns for a moment, or a settings change is parked
    /// behind background work; [`ResidentInfo::awaiting_background`] says which.
    Queued,
    /// Nothing is in flight and nothing is waiting, but claude is still minding
    /// background tasks a finished turn left running.
    Background,
    /// Nothing at all.
    Idle,
}

impl SessionActivity {
    /// The best answer available with no driver to ask.
    ///
    /// What every row starts as: an external session, a session some other
    /// server drives, a codex thread nobody is injecting into. The transcript
    /// heuristic is all there is, so `running` is taken at its word and
    /// everything else reads as idle — `waiting` in particular is *not* work.
    pub fn from_status(status: SessionStatus) -> Self {
        match status {
            SessionStatus::Running => SessionActivity::Working,
            SessionStatus::Idle | SessionStatus::Waiting => SessionActivity::Idle,
        }
    }
}

/// Whose session this is, from this server's point of view.
///
/// The distinction the whole list is built on. A server *owns* the sessions it
/// made: a claude transcript in the Claude root this instance owns, or a codex
/// thread whose id is in this instance's own record. Everything else — the
/// user's own `~/.claude`, another remote-hand's sessions, a codex thread started
/// from a terminal — is **external**: readable, searchable, openable, but not
/// this server's to drive.
///
/// Ownership is not a permission check; it is a statement about who is allowed to
/// *resume* a conversation. Two servers resuming one transcript interleave their
/// turns into it, which is the failure this replaces with a `409`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum SessionScope {
    /// This server made it, and may drive it.
    Owned,
    /// Somebody else made it. Browse-only from this server.
    External,
}

/// Which scopes a listing asks for.
///
/// Separate from [`SessionScope`] because it has a third answer a row never has:
/// `all`, which is what the global feed and the directory picker want.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum ScopeFilter {
    /// Only this server's own sessions. The default, and the sidebar's view.
    #[default]
    Owned,
    /// Only sessions somebody else made.
    External,
    /// Both, each row saying which it is.
    All,
}

impl ScopeFilter {
    /// Whether a row of this scope belongs in the listing.
    pub fn admits(self, scope: SessionScope) -> bool {
        match self {
            ScopeFilter::All => true,
            ScopeFilter::Owned => scope == SessionScope::Owned,
            ScopeFilter::External => scope == SessionScope::External,
        }
    }
}

/// Sessions whose `cwd` is the API-chat scratch directory are hidden from the list.
///
/// `CHATS_CWD` in the former TypeScript server's `chats.ts` — under the *data*
/// directory, not the config one: an instant chat's scratch tree is working
/// state, not settings.
pub fn chats_cwd(paths: &Paths) -> PathBuf {
    paths.data_dir().join("chats")
}
