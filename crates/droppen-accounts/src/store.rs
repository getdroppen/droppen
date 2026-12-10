//! The account store: several Claude logins, kept server-side.
//!
//! Port of the former TypeScript server's `accounts.ts`. A secret never leaves
//! this module: everything the API returns goes through [`Account`], and only
//! [`AccountsStore::account_env`] reads the raw value — to hand it to a spawn as
//! an environment variable. Two narrow accessors publish *about* a credential
//! without publishing it: [`AccountsStore::env_values`], for the named
//! configuration variables of a block, and [`AccountsStore::credential_hash`],
//! for a name saying which credential is stored rather than what it is.
//!
//! # Where the accounts live
//!
//! In [`droppen_instance::db`], at `<config>/state.db`. `accounts.json` was a mirror for
//! one version — `0600`, tmp+rename, key names and pretty printing kept
//! compatible with the TypeScript store — so that a build rolled back onto this
//! machine would still find the logins. The rollback floor has since risen to a
//! build that reads the database, and a second copy of every OAuth refresh token
//! is not a thing to keep on disk for a reason that no longer exists. Nothing
//! reads the file any more.
//!
//! `droppen_auth::users` keeps its file and this one does not, which looks like
//! an inconsistency and is not: that store's copy is a *second opinion*, because
//! an empty users table means authentication is switched off. An empty accounts
//! table means the user has not added a login yet, which is an ordinary answer,
//! so nothing here needs a vote from a file.
//!
//! The split is the interesting part. Accounts are rows in `accounts`, and
//! `sessionAccounts` is a table of its own, because the two have nothing in
//! common but a file. There are two or three accounts and they change when a
//! person types a token; there are thirty-five bindings and there is one more
//! every time a session starts, for ever. In the file, pinning a session to an
//! account re-encoded and re-`fsync`ed **every account's OAuth refresh token**,
//! which is a great deal of writing, and a great deal of exposure, to record
//! that a conversation belongs to a login. It is now one `INSERT` of two short
//! strings, and nothing else on the machine moves.

use std::path::PathBuf;
use std::sync::Arc;

use super::login::Logins;
use super::rest::LimitLog;
use droppen_instance::db::{self, Db};
use droppen_instance::paths::Paths;

mod launch;
mod migration;
mod model;
mod persistence;

pub use model::{
    account_dir_in, agy_gemini_dir_in, agy_home_dir_in, default_rotation, is_uuid, usage_config_dir_in, validate_auto_compact_window,
    validate_pairing, Account, AccountError, AccountKind, AccountLaunch, AccountList, AccountPatch, AccountProvider, Credential,
    AUTO_COMPACT_WINDOW_RANGE, CLAUDE_AUTO_COMPACT_WINDOW_ENV, CLAUDE_MAX_CONTEXT_TOKENS_ENV, CLAUDE_OAUTH_ENV, CODEX_BASE_URL_VAR,
    CODEX_KEY_CANDIDATES,
};

#[cfg(test)]
use model::{block_sha256, normalize_secret};
#[cfg(test)]
use persistence::{now_iso, sanitize_account};

/// The store, owning its database handle.
///
/// No lock, where the TypeScript keeps one at module scope and this port kept
/// one until the JSON mirror went. Every mutation below does its read, its check
/// and its write inside a single [`Db::write`] transaction, which is atomic
/// against the machine's *other* server as well — something no mutex private to
/// one process ever was. The lock that outlived that only ordered the whole-file
/// rewrites of `accounts.json` against the commits they described, and there is
/// no longer a file to rewrite.
pub struct AccountsStore {
    paths: Arc<Paths>,
    db: Arc<Db>,
    /// How each CLI is started under one of these accounts.
    logins: Logins,
}

impl AccountsStore {
    /// A store rooted at the given path set, over the machine-wide database,
    /// starting each CLI the way its login says.
    pub fn new(paths: Arc<Paths>, logins: Logins) -> Self {
        let db = db::at(paths.config_db());
        let store = Self { paths, db, logins };
        store.migrate_flattened_local();
        store
    }

    /// How each CLI is started under one of these accounts.
    pub fn logins(&self) -> &Logins {
        &self.logins
    }

    /// Per-account directory; only ever named after a validated uuid.
    pub fn account_dir(&self, id: &str) -> Result<PathBuf, AccountError> {
        account_dir_in(&self.paths, id)
    }

    /// `CLAUDE_CONFIG_DIR` for this account's *usage probe*.
    ///
    /// Deliberately not the managed session root: the probe needs a logged-in
    /// config of its own, while sessions share one root and differ only by the
    /// injected token.
    pub fn usage_config_dir(&self, id: &str) -> Result<PathBuf, AccountError> {
        usage_config_dir_in(&self.paths, id)
    }

    /// An empty working directory, so the probe CLI adopts no project of the user's.
    pub fn usage_cwd(&self, id: &str) -> Result<PathBuf, AccountError> {
        Ok(self.account_dir(id)?.join("cwd"))
    }

    /// The limit log and the rests, in this *instance's* database.
    ///
    /// Opened on demand rather than held, like every other instance store: the
    /// accounts are machine-wide, but what one instance has seen them do is
    /// its own (see [`super::rest`]).
    pub fn limit_log(&self) -> LimitLog {
        LimitLog::new(db::at(self.paths.instance_db()))
    }

    /// The rotation decisions, in this instance's database beside the rests.
    pub fn rotation_log(&self) -> super::rotation::RotationLog {
        super::rotation::RotationLog::new(db::at(self.paths.instance_db()))
    }
}

#[cfg(test)]
mod tests;
