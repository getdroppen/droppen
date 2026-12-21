//! On-disk and API shapes for a local account: the stored record and mirror
//! file ([`StoredUser`], [`UsersFile`]), the secret-free summary
//! ([`UserSummary`]), why an account operation was refused ([`UserError`]),
//! and the login verdict ([`Verdict`]).

use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::{valid_name, UsersStore};

/// Why a user operation was refused.
#[derive(Debug, thiserror::Error)]
pub enum UserError {
    /// The name or the password does not meet the rules.
    #[error("{0}")]
    Invalid(String),
    /// No user by that name.
    #[error("no such user: {0}")]
    NotFound(String),
    /// A user by that name is already on file.
    #[error("user already exists: {0}")]
    Duplicate(String),
    /// The store could not be read or written.
    #[error("{0}")]
    Io(String),
}

/// One account, as it sits on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredUser {
    /// The login name; unique, and always already lower-case (see [`valid_name`]).
    pub name: String,
    /// The argon2id PHC string. Never leaves this module.
    pub password_phc: String,
    /// When the account was created, ISO-8601.
    pub created_at: String,
    /// When the password was last changed, ISO-8601.
    pub updated_at: String,
    /// An app-internal account (see [`UsersStore::add_app`]). Absent — false —
    /// in every file an earlier build wrote.
    #[serde(default, skip_serializing_if = "is_false")]
    pub app: bool,
}

pub(super) fn is_false(value: &bool) -> bool {
    !*value
}

/// `users.json` as a whole.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsersFile {
    /// Every account, in the order they were created.
    #[serde(default)]
    pub users: Vec<StoredUser>,
}

/// One account, with nothing secret in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSummary {
    /// The login name.
    pub name: String,
    /// When the account was created, ISO-8601.
    pub created_at: String,
    /// When the password was last changed, ISO-8601.
    pub updated_at: String,
    /// Whether it is an app-internal account ([`UsersStore::add_app`]).
    pub app: bool,
}

/// What a login attempt found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The password matched.
    Ok,
    /// It did not, or there is no such user. The caller must not tell them apart.
    No,
}
