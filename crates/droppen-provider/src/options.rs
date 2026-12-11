//! What a spawn or a send is asked to do: the login it runs under, the
//! composer's options, where a message goes in a session's queue, and the
//! errors that stop a run before it starts.

use droppen_accounts::store::{AccountError, AccountLaunch, AccountProvider};
use gotcha::Schematic;

#[cfg(doc)]
use crate::{host::RunHost, operations::Sent};

/// Everything that can stop a run before it starts.
#[derive(Debug, Clone, thiserror::Error)]
pub enum InjectError {
    /// A plain refusal, reported to the client verbatim.
    #[error("{0}")]
    Message(String),
    /// Sessions in the user's own `~/.claude` keep using their own login, always.
    #[error("local_session_cannot_use_account")]
    LocalSessionAccount,
    /// A spawn was handed the other CLI's account.
    #[error("this account authenticates {} and cannot run a {} session", account.label(), wanted.label())]
    ProviderMismatch {
        /// The CLI the account belongs to.
        account: AccountProvider,
        /// The CLI being spawned.
        wanted: AccountProvider,
    },
    /// No account is configured for this provider (all accounts, including any
    /// local-login account, were removed or none have been added yet).
    #[error("no {} accounts configured; add an account (including local login) in Settings first", provider.label())]
    NoAccount {
        /// The CLI being started.
        provider: AccountProvider,
    },
    /// The account store refused.
    #[error("{0}")]
    Account(#[from] AccountError),
    /// A plain I/O failure on the way to a spawn.
    ///
    /// The TypeScript lets these escape as ordinary `Error`s, which
    /// `spawnErrorMessage` (the former TypeScript server's `app.ts`) replaces
    /// with the route's own wording rather than showing the user an `errno`.
    #[error("{0}")]
    Internal(String),
}

impl InjectError {
    /// What the client is told, masking anything the TypeScript would mask.
    pub fn client_message(&self, fallback: &str) -> String {
        match self {
            InjectError::Internal(_) | InjectError::Account(AccountError::Io(_)) => fallback.to_string(),
            other => other.to_string(),
        }
    }
}

impl InjectError {
    /// A failure to report as it is worded.
    pub fn message(text: impl Into<String>) -> Self {
        InjectError::Message(text.into())
    }
}

/// Which login a spawn should run under.
///
/// The three states are the wire's three states: the field absent, the field
/// `null`, and the field naming an account. They mean different things — `null`
/// is "the local login even though a default is configured", while absent leaves
/// the choice to the caller's fallback.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AccountChoice {
    /// The `accountId` field was absent.
    #[default]
    Unset,
    /// `accountId: null` — the local login, explicitly.
    Local,
    /// `accountId: "<uuid>"`.
    Account(String),
    /// `accountId: "<uuid>"` with `accountFrom: "start"`: the account
    /// `GET /api/accounts/start` named for a pair no model-less start reaches
    /// (`placed: false`). The start rule's choice, not a person's — logged as
    /// that, and re-checked at the spawn ([`RunHost::rule_account`]).
    Rule(String),
}

/// Where a request's `accountId` came from, when it was not somebody's pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum AccountFrom {
    /// `GET /api/accounts/start` named it, with `placed: false`.
    Start,
}

impl AccountChoice {
    /// [`Self::from_request`], with where a named account came from: one the
    /// start rule named is the rule's choice ([`AccountChoice::Rule`]).
    pub fn from_start_request(value: Option<Option<String>>, from: Option<AccountFrom>) -> Self {
        match (Self::from_request(value), from) {
            (AccountChoice::Account(id), Some(AccountFrom::Start)) => AccountChoice::Rule(id),
            (choice, _) => choice,
        }
    }

    /// Build the choice from the double-`Option` a request body deserializes to.
    pub fn from_request(value: Option<Option<String>>) -> Self {
        match value {
            None => AccountChoice::Unset,
            Some(None) => AccountChoice::Local,
            Some(Some(id)) => AccountChoice::Account(id),
        }
    }

    /// The account named, if one was.
    pub fn named(&self) -> Option<&str> {
        match self {
            AccountChoice::Account(id) => Some(id),
            _ => None,
        }
    }
}

/// Everything the composer can ask a spawn to do differently.
#[derive(Debug, Clone, Default)]
pub struct SendOptions {
    /// `--model` / `-m`.
    pub model: Option<String>,
    /// `--effort` / `-c model_reasoning_effort=`.
    pub effort: Option<String>,
    /// `--permission-mode` / `--sandbox`.
    pub permission: Option<String>,
    /// Instant chat: replace the coding persona and disable all tools.
    pub chat: bool,
    /// Image paths from `/api/uploads`.
    pub images: Vec<String>,
    /// Non-image attachment paths from `/api/uploads`.
    pub files: Vec<String>,
    /// Which login to run under.
    pub account: AccountChoice,
    /// New claude sessions only: fall back to the configured default account.
    pub use_default_account: bool,
    /// The queue id the message is to travel under, when the route chose one.
    ///
    /// Set for a message the client named (`clientMessageId`): the route
    /// claims the name and picks the id *before* anything is enqueued, so the
    /// receipt can follow the message from the first instant a driver holds it.
    /// `None` mints one, as every send did before.
    pub message_id: Option<String>,
    /// New ACP sessions only: the id of the configured agent to start
    /// (`acp::agents`). A message to an existing session always goes to
    /// the agent that session runs on.
    pub acp_agent: Option<String>,
    /// The session's own composer picks, for a send that leaves a setting
    /// open: what a process this send has to *start* is started under.
    ///
    /// The agent bus's messages name no settings, so that a running process
    /// keeps the ones it runs under. With no process to deliver to, though,
    /// open means the CLI's own default — for claude's permission mode, a
    /// prompt for everything the user's `auto` would have let through. These
    /// stand in for the composer the message did not come from. A provider
    /// that delivers to a running process ignores them, and so does one whose
    /// CLI keeps a session's settings by itself.
    pub picks: Picks,
    /// Where the message goes in the session's queue if it has to wait.
    pub queue_at: QueueAt,
    /// Stop the turn in flight once the message is in the queue, in the same
    /// step of the session's driver: the turn the message lands behind is the
    /// one stopped, never one it starts itself. Nothing in flight, nothing
    /// stopped ([`Sent::interrupted`]).
    pub interrupt: bool,
}

/// Which end of a session's queue a message that has to wait goes to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QueueAt {
    /// Behind every message already waiting: the order they were sent in.
    #[default]
    Tail,
    /// Ahead of every message still waiting, so that it is the next one the
    /// session takes. Behind whatever the CLI already has, or may have: a
    /// steered message, one whose turn is being started, or one a dead
    /// process left unacknowledged. While a process is still starting, the
    /// message it starts for waits like any other until the CLI has it.
    Head,
}

/// Where a send puts its message, and whether it stops the turn in flight:
/// [`SendOptions::queue_at`] and [`SendOptions::interrupt`], as a driver takes
/// them with the message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Placement {
    /// Which end of the queue.
    pub at: QueueAt,
    /// Stop the turn in flight once the message is queued.
    pub interrupt: bool,
}

impl Placement {
    /// The index the message goes in at, in a queue of `len` whose head — the
    /// first index the driver has not handed to the CLI yet — is `head`.
    pub fn index(self, head: usize, len: usize) -> usize {
        match self.at {
            QueueAt::Tail => len,
            QueueAt::Head => head.min(len),
        }
    }
}

/// A model, an effort and a permission mode, any of them unpicked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picks {
    /// The model id.
    pub model: Option<String>,
    /// The reasoning effort.
    pub effort: Option<String>,
    /// The permission mode.
    pub permission: Option<String>,
}

impl SendOptions {
    /// These options, with every setting they leave open taken from
    /// [`SendOptions::picks`]: what a send that has to start a process starts
    /// it under. A chat takes no permission mode from them.
    pub fn starting(&self) -> SendOptions {
        let permission = match (&self.permission, self.chat) {
            (None, false) => self.picks.permission.clone(),
            (asked, _) => asked.clone(),
        };
        SendOptions {
            model: self.model.clone().or_else(|| self.picks.model.clone()),
            effort: self.effort.clone().or_else(|| self.picks.effort.clone()),
            permission,
            ..self.clone()
        }
    }

    /// Where the message goes, and whether it stops the turn in flight.
    pub fn placement(&self) -> Placement {
        Placement {
            at: self.queue_at,
            interrupt: self.interrupt,
        }
    }
}

/// The suffix that tells a CLI where its attachments are.
///
/// It is also the contract the transcript parser reads back
/// (`droppen_sessions::util::parse_attachment_suffix`), so the wording is fixed.
pub fn attachment_suffix(paths: &[String]) -> String {
    let list = paths.iter().map(|p| format!("- {p}")).collect::<Vec<_>>().join("\n");
    format!("\n\n[{} attached file(s) — view with the Read tool:]\n{list}", paths.len())
}

/// A prompt as claude reads it: the text, and where its attachments are.
///
/// Public for the one other place a user's words reach claude: an answer to a
/// question it is blocked on, which travels in the permission response rather
/// than as a message, and has to point at an attachment just the same.
pub fn claude_prompt(text: &str, images: &[String], files: &[String]) -> String {
    let attach: Vec<String> = images.iter().chain(files.iter()).cloned().collect();
    if attach.is_empty() {
        text.to_string()
    } else {
        format!("{text}{}", attachment_suffix(&attach))
    }
}

/// Refuse an account that belongs to the other CLI.
pub fn require_provider(launch: &AccountLaunch, wanted: AccountProvider) -> Result<(), InjectError> {
    if launch.provider == wanted {
        return Ok(());
    }
    Err(InjectError::ProviderMismatch {
        account: launch.provider,
        wanted,
    })
}
