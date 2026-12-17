//! Wire shapes, error types, target selection, and in-memory capture registry for `claude setup-token`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_http::openapi_ext::Optional;

// ----------------------------------------------------------------- wire shapes

/// Where a capture stands.
///
/// The name is the inline enum in `openapi/openapi.json`'s `SetupTokenStatus`;
/// Rust needs a named type for it, which the contract reads as the same string
/// union.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum SetupTokenState {
    /// The wizard is running and no token has appeared yet.
    Pending,
    /// A token was captured and stored; `accountId` names the account.
    Captured,
    /// The CLI exited without ever printing a token.
    Exited,
    /// A token appeared but could not be stored.
    Error,
}

/// `POST /api/accounts/setup-token` body.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct SetupTokenStart {
    /// Display name for the account the wizard will create.
    pub label: String,
}

/// `POST /api/accounts/setup-token/{captureId}/code` body.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct SetupTokenCode {
    /// The authorization code the OAuth page showed, as the user copied it.
    pub code: String,
}

/// `POST /api/accounts/setup-token` response.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct SetupTokenStarted {
    /// Poll `GET /api/accounts/setup-token/{captureId}` with this.
    pub capture_id: String,
    /// Attach this terminal to watch the wizard.
    pub terminal_id: String,
}

/// What a status poll is allowed to see: an account id, never the token.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct SetupTokenStatus {
    /// Where the capture stands.
    pub status: SetupTokenState,
    /// The terminal the wizard is running in.
    pub terminal_id: String,
    /// The URL to authorize, once the CLI has printed one. Nothing opens it for
    /// the user: it is shown as text to copy.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub auth_url: Optional<String>,
    /// Present once captured; the token itself never leaves the server.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub account_id: Optional<String>,
    /// Why the captured token was stored without being checked against
    /// Anthropic. Absent when a check ran and accepted it.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub unverified: Optional<String>,
    /// How the CLI exited, when it exited without a token.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub exit_code: Optional<i32>,
    /// The token was already on file: `accountId` names the existing account.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub reused: Optional<bool>,
    /// Why the token could not be stored.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub error: Optional<String>,
}

/// Why the wizard could not be started.
#[derive(Debug, thiserror::Error)]
pub enum SetupTokenError {
    /// `claude` is not installed, or not on this server's `PATH`.
    #[error("the `claude` CLI is not on PATH, so the token wizard cannot start")]
    NoCli,
    /// The throwaway config directory could not be made.
    #[error("cannot prepare the token wizard's config directory: {0}")]
    Scratch(String),
    /// The pty could not be opened, or `claude` could not be spawned.
    #[error("cannot start the token wizard")]
    Terminal,
}

/// What a finished capture does with the token it caught.
#[derive(Debug, Clone)]
pub enum Target {
    /// File it as a new account under this label.
    New(String),
    /// Replace this account's credential in place, keeping its id — and with the
    /// id, every session already bound to it.
    Existing {
        /// The account being re-authorized.
        id: String,
        /// Its label, for the terminal's title.
        label: String,
    },
}

impl Target {
    pub(super) fn label(&self) -> &str {
        match self {
            Target::New(label) => label,
            Target::Existing { label, .. } => label,
        }
    }
}

// -------------------------------------------------------------- the registry

/// One capture, as the server tracks it.
#[derive(Debug)]
struct Entry {
    status: SetupTokenState,
    terminal_id: String,
    auth_url: Option<String>,
    account_id: Option<String>,
    unverified: Option<String>,
    exit_code: Option<i32>,
    reused: bool,
    error: Option<String>,
    /// The throwaway `CLAUDE_CONFIG_DIR` tree, removed when the wizard exits.
    home: PathBuf,
}

impl Entry {
    fn to_status(&self) -> SetupTokenStatus {
        SetupTokenStatus {
            status: self.status,
            terminal_id: self.terminal_id.clone(),
            auth_url: Optional(self.auth_url.clone()),
            account_id: Optional(self.account_id.clone()),
            unverified: Optional(self.unverified.clone()),
            exit_code: Optional(self.exit_code),
            // `if (entry.reused) status.reused = true` — never a literal `false`.
            reused: Optional(self.reused.then_some(true)),
            error: Optional(self.error.clone()),
        }
    }
}

/// Every capture this server has started, live and recently finished.
///
/// Lives in the server's state (its `AppState::wizards`) rather than in a
/// `static` — like every other registry in the port, so two servers in one
/// process (which is what the integration tests run) cannot see each other's
/// captures.
#[derive(Debug, Default)]
pub struct Captures {
    entries: Mutex<HashMap<String, Entry>>,
}

impl Captures {
    /// An empty registry, ready to be shared by every handler.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// What a status poll sees, or `None` for an unknown or expired capture.
    pub fn status(&self, capture_id: &str) -> Option<SetupTokenStatus> {
        self.lock().get(capture_id).map(Entry::to_status)
    }

    /// How many captures are on file; the expiry sweep is observable through it.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether no capture is on file.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().expect("setup-token captures poisoned")
    }

    pub(super) fn insert(&self, capture_id: String, terminal_id: String, home: PathBuf) {
        self.lock().insert(
            capture_id,
            Entry {
                status: SetupTokenState::Pending,
                terminal_id,
                auth_url: None,
                account_id: None,
                unverified: None,
                exit_code: None,
                reused: false,
                error: None,
                home,
            },
        );
    }

    pub(super) fn terminal_id(&self, capture_id: &str) -> Option<String> {
        self.lock().get(capture_id).map(|entry| entry.terminal_id.clone())
    }

    pub(super) fn home(&self, capture_id: &str) -> Option<PathBuf> {
        self.lock().get(capture_id).map(|entry| entry.home.clone())
    }

    pub(super) fn saw_auth_url(&self, capture_id: &str, url: String) {
        if let Some(entry) = self.lock().get_mut(capture_id) {
            entry.auth_url = Some(url);
        }
    }

    pub(super) fn captured(&self, capture_id: &str, account_id: String, reused: bool, unverified: Option<String>) {
        if let Some(entry) = self.lock().get_mut(capture_id) {
            entry.status = SetupTokenState::Captured;
            entry.account_id = Some(account_id);
            entry.reused = reused;
            entry.unverified = unverified;
        }
    }

    pub(super) fn failed(&self, capture_id: &str, message: String) {
        if let Some(entry) = self.lock().get_mut(capture_id) {
            entry.status = SetupTokenState::Error;
            entry.error = Some(message);
        }
    }

    /// Record the exit, but only over a capture that never got anywhere: a
    /// stored token stays `captured` however the CLI then went away.
    pub(super) fn note_exit(&self, capture_id: &str, exit_code: i32) {
        if let Some(entry) = self.lock().get_mut(capture_id) {
            if entry.status == SetupTokenState::Pending {
                entry.status = SetupTokenState::Exited;
                entry.exit_code = Some(exit_code);
            }
        }
    }

    pub(super) fn remove(&self, capture_id: &str) {
        self.lock().remove(capture_id);
    }
}
