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

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use gotcha::Schematic;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::login::Logins;
use super::rest::{AccountRest, LimitLog};
use droppen_instance::db::{self, Db};
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_instance::paths::Paths;
use droppen_sessions::account::{AccountRef, LimitClass};
use droppen_base::env_block::{is_env_name, EnvVar, InvalidEnvBlock, DENIED_ENV_KEYS};
use droppen_base::time::iso8601;

/// Where the one setting in this store that is not a row lives.
///
/// `defaultAccountId` is a single machine-wide scalar — "which login do new
/// sessions follow" — and a scalar is what `kv` is for. It keeps its own row so
/// that changing it does not rewrite an account, which is the same reason the
/// bindings got a table.
const SETTINGS_SCOPE: &str = "accounts";
const DEFAULT_KEY: &str = "default-account-id";
/// The same scalar for the other CLI. A second key rather than a second column
/// on one row: "which login do new codex threads follow" is its own question,
/// and answering it must not rewrite the claude answer beside it.
const DEFAULT_CODEX_KEY: &str = "default-codex-account-id";
/// The same scalar for Antigravity (`agy`).
const DEFAULT_AGY_KEY: &str = "default-agy-account-id";
/// What either default key holds when somebody chose the machine's own login.
///
/// Not the absence of a row: no row is "nobody chose", and a start that nobody
/// pointed anywhere may take a stand-in when the local login is signed out
/// ([`super::rotation::start_choice`]). A chosen local login is never replaced.
/// Never a uuid, so it cannot be mistaken for an account; [`load_snapshot`] drops it
/// from `default_account_id` like any value naming no account.
const LOCAL_DEFAULT: &str = "local";

/// Which CLI an account's credential is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum AccountProvider {
    /// Claude Code.
    Claude,
    /// Codex.
    Codex,
    /// Antigravity (`agy`).
    Agy,
}

impl Default for AccountProvider {
    /// Every account stored before this field existed is a Claude login.
    fn default() -> Self {
        AccountProvider::Claude
    }
}

impl AccountProvider {
    /// The CLI this provider's sessions belong to.
    pub fn source(self) -> droppen_sessions::Source {
        match self {
            AccountProvider::Claude => droppen_sessions::Source::Claude,
            AccountProvider::Codex => droppen_sessions::Source::Codex,
            AccountProvider::Agy => droppen_sessions::Source::Agy,
        }
    }

    /// The provider whose accounts drive this CLI, or `None` for one that has
    /// no accounts: an ACP agent runs on its own configuration.
    pub fn of(source: droppen_sessions::Source) -> Option<Self> {
        match source {
            droppen_sessions::Source::Claude => Some(AccountProvider::Claude),
            droppen_sessions::Source::Codex => Some(AccountProvider::Codex),
            droppen_sessions::Source::Agy => Some(AccountProvider::Agy),
            droppen_sessions::Source::Acp => None,
        }
    }

    /// What this provider's default account is filed under in `kv`.
    fn default_key(self) -> &'static str {
        match self {
            AccountProvider::Claude => DEFAULT_KEY,
            AccountProvider::Codex => DEFAULT_CODEX_KEY,
            AccountProvider::Agy => DEFAULT_AGY_KEY,
        }
    }

    /// The name a refusal calls this CLI by.
    pub fn label(self) -> &'static str {
        match self {
            AccountProvider::Claude => "claude",
            AccountProvider::Codex => "codex",
            AccountProvider::Agy => "agy",
        }
    }
}

/// How an account authenticates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    /// A `claude setup-token` OAuth token, minted by the wizard.
    OauthToken,
    /// A block of environment variables the user typed, injected as they are.
    Env,
    /// An isolated CLI-managed native login stored on disk under `<data>/accounts/<id>/`.
    NativeLogin,
}

impl AccountKind {
    /// The variables a credential of this kind is, as it stands: the token
    /// under the variable an OAuth account is handed over in, or the block as
    /// it was typed. What every CLI's [`super::login::Login`] starts from.
    pub fn vars(self, secret: &str, env: &[EnvVar]) -> Vec<(String, String)> {
        match self {
            AccountKind::OauthToken => vec![(CLAUDE_OAUTH_ENV.to_string(), secret.to_string())],
            AccountKind::Env => env.iter().map(|var| (var.key.clone(), var.value.clone())).collect(),
            AccountKind::NativeLogin => Vec::new(),
        }
    }
}

/// The variable a Claude OAuth account's token is handed over in.
pub const CLAUDE_OAUTH_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// The variables a codex block may carry its key under, in the order tried.
pub const CODEX_KEY_CANDIDATES: [&str; 2] = ["OPENAI_API_KEY", "CODEX_API_KEY"];
/// The variable a codex block may carry its endpoint under.
pub const CODEX_BASE_URL_VAR: &str = "OPENAI_BASE_URL";
/// The variable Claude Code reads its auto-compact window from: the context
/// size, in tokens, its automatic compaction is measured against.
pub const CLAUDE_AUTO_COMPACT_WINDOW_ENV: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
/// The variable a claude block declares its model's real context window in.
pub const CLAUDE_MAX_CONTEXT_TOKENS_ENV: &str = "CLAUDE_CODE_MAX_CONTEXT_TOKENS";
/// The auto-compact windows an account may set, in tokens.
///
/// The range Claude Code itself takes for [`CLAUDE_AUTO_COMPACT_WINDOW_ENV`]
/// (<https://code.claude.com/docs/en/model-config>): outside it the CLI moves
/// the value to the nearer end and warns, so a value it would not honour as
/// written is refused here rather than stored.
pub const AUTO_COMPACT_WINDOW_RANGE: std::ops::RangeInclusive<u64> = 100_000..=1_000_000;

/// Whether an account of `provider` may be given this auto-compact window, or
/// have its window cleared (`None`).
///
/// Claude only, either way: the window is a Claude Code setting, and nothing a
/// codex account starts would read it.
pub fn validate_auto_compact_window(provider: AccountProvider, window: Option<u64>) -> Result<(), AccountError> {
    if provider != AccountProvider::Claude {
        return Err(AccountError::Invalid("only a claude account has an auto-compact window".to_string()));
    }
    match window {
        Some(window) if !AUTO_COMPACT_WINDOW_RANGE.contains(&window) => Err(AccountError::Invalid(format!(
            "the auto-compact window must be between {} and {} tokens",
            AUTO_COMPACT_WINDOW_RANGE.start(),
            AUTO_COMPACT_WINDOW_RANGE.end()
        ))),
        _ => Ok(()),
    }
}

/// The block as one canonical string, for the duplicate check.
///
/// Sorted, so that the same variables typed in another order are the same
/// credential — which they are, to every CLI that reads them.
fn block_sha256(env: &[EnvVar]) -> String {
    let mut lines: Vec<String> = env.iter().map(|var| format!("{}={}", var.key, var.value)).collect();
    lines.sort();
    sha256_hex(&lines.join("\n"))
}

/// Whether this CLI can be driven by this kind of credential at all.
///
/// Codex is the narrow one, and not by choice: `codex app-server` reads no
/// OAuth token from anywhere but `auth.json`, and there is no codex wizard here
/// to mint one. A key in a block is the only credential remote-hand can inject.
pub fn validate_pairing(provider: AccountProvider, kind: AccountKind) -> Result<(), AccountError> {
    match (provider, kind) {
        (AccountProvider::Claude, AccountKind::OauthToken | AccountKind::Env)
        | (AccountProvider::Codex, AccountKind::Env)
        | (AccountProvider::Agy, AccountKind::NativeLogin | AccountKind::Env) => Ok(()),
        (AccountProvider::Codex, AccountKind::OauthToken) => Err(AccountError::Invalid(
            "a codex account is a block of environment variables: codex reads no OAuth token Droppen could inject".to_string(),
        )),
        (AccountProvider::Agy, AccountKind::OauthToken) => Err(AccountError::Invalid(
            "an Antigravity account uses native login or an environment block, not a Claude OAuth token".to_string(),
        )),
        (AccountProvider::Claude | AccountProvider::Codex, AccountKind::NativeLogin) => Err(AccountError::Invalid(
            "native_login accounts are only supported for Antigravity".to_string(),
        )),
    }
}

/// What the API is allowed to see: no secret, and no hash of one either.
///
/// Named `Account` because that is the schema name in `openapi/openapi.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    /// Stable uuid; also the name of the account's data directory.
    pub id: String,
    /// Display name the user gave it.
    pub label: String,
    /// How it authenticates.
    pub kind: AccountKind,
    /// Address of the login, once a usage verification has read one.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub email: Optional<String>,
    /// Whether the quota panel probes this account.
    pub usage_enabled: bool,
    /// When it was stored, ISO-8601.
    pub created_at: String,
    /// When it last changed, ISO-8601.
    pub updated_at: String,
    /// Why the credential was stored without being checked.
    ///
    /// Only ever set on the reply that stored it, and only when the live check
    /// could not run at all — no `claude` on `PATH`, a timeout, a rate limit. It
    /// is not persisted and never appears in `GET /api/accounts`: it exists so
    /// the client can say "saved, but nobody has proved this works" instead of
    /// implying a check that did not happen.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub unverified: Optional<String>,
    /// Which CLI it authenticates.
    pub provider: AccountProvider,
    /// The variable names an env account sets, in the order they were typed.
    ///
    /// Names only: the list a picker, a session row and this page all read has
    /// no value in it. The block itself is returned only by
    /// `GET /api/accounts/{id}/env`, which the settings page calls when it
    /// opens an env account for editing — an explicit read, not one every list
    /// response carries.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub env_keys: Optional<Vec<String>>,
    /// The limits this instance has seen the account hit that have not lifted
    /// yet: one entry per scope, active ones only.
    ///
    /// Recorded, not acted on — nothing switches accounts or holds a queue
    /// because of it. Empty when the account is not
    /// resting; per instance, because the log it comes from is.
    // The description above is part of the published contract and is left as
    // it was; since phase 2 the rotation does read these rests to choose where
    // a session goes next (see `super::rotation`).
    pub rest: Vec<AccountRest>,
    /// Whether the account is in its CLI's rotation pool: a session whose
    /// account hits a limit may be moved onto it and carry on there.
    ///
    /// Defaults to `true` for a Claude OAuth account and `false` for an env or
    /// Codex account.
    pub rotation: bool,
    /// The auto-compact window a Claude account's sessions start with, in
    /// tokens: Claude Code's `CLAUDE_CODE_AUTO_COMPACT_WINDOW`. Absent leaves
    /// the CLI to its own default.
    ///
    /// An env account whose block sets that variable itself runs with the
    /// block's value instead, and one whose block declares
    /// `CLAUDE_CODE_MAX_CONTEXT_TOKENS` with the smaller of the two, but never
    /// less than 100000.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub auto_compact_window: Optional<u64>,
}

/// `GET /api/accounts` and everything that returns the whole list.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AccountList {
    /// Account new claude sessions follow; `null` is none: the local login, or,
    /// while it is signed out and nobody chose it (`local.claude.isDefault`), an
    /// account in the pool standing in for it (`GET /api/accounts/start`).
    pub default_account_id: Nullable<String>,
    /// Every stored account.
    pub accounts: Vec<Account>,
    /// Account new codex sessions follow; `null` is none, as for claude.
    pub default_codex_account_id: Nullable<String>,
    /// Account new Antigravity (`agy`) sessions follow; `null` is none, as for claude.
    #[serde(default)]
    pub default_agy_account_id: Nullable<String>,
    /// The machine's own login for each CLI — the one a session with no account
    /// runs on — and whether it can start a session right now. A picker uses it
    /// to stop offering a signed-out local login as the default.
    #[serde(default)]
    pub local: super::local_login::LocalLogins,
}

/// Everything one account contributes to a spawn, as its CLI's
/// [`super::login::Login`] builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountLaunch {
    /// The CLI this launch is for; a spawn refuses the other one's account.
    pub provider: AccountProvider,
    /// Variables to add to the child's environment. Never logged.
    pub env: Vec<(String, String)>,
    /// Extra argv to pass when launching this CLI (e.g. Codex `-c` model
    /// provider overrides or Antigravity `--gemini-dir <dir>`).
    pub extra_args: Vec<String>,
}

/// Everything that can go wrong in the store.
#[derive(Debug, Clone, thiserror::Error)]
pub enum AccountError {
    /// The input cannot be stored (empty label, whitespace in the token…).
    #[error("{0}")]
    Invalid(String),
    /// No such account.
    #[error("unknown account: {0}")]
    NotFound(String),
    /// The store itself could not be read or written.
    ///
    /// The TypeScript lets the underlying `fs` error escape as a plain `Error`,
    /// which every route masks behind its own fallback text — so this variant
    /// exists to be masked rather than reported.
    #[error("the account store could not be written: {0}")]
    Io(String),
    /// The account belongs to the other CLI.
    #[error("provider_mismatch")]
    ProviderMismatch {
        /// The CLI the account authenticates.
        account: AccountProvider,
        /// The CLI the caller wanted it for.
        wanted: AccountProvider,
    },
    /// The same token is already stored under another label.
    #[error("this token is already stored as \"{existing_label}\"")]
    Duplicate {
        /// The account that already holds this token.
        existing_id: String,
        /// Its label, which the 409 body reports.
        existing_label: String,
    },
}

/// A refused block is an invalid input, with the parser's sentence as its
/// message.
impl From<InvalidEnvBlock> for AccountError {
    fn from(error: InvalidEnvBlock) -> Self {
        AccountError::Invalid(error.0)
    }
}

/// The on-disk shape. Field order matches the TypeScript's object literals.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAccount {
    id: String,
    label: String,
    kind: AccountKind,
    /// The OAuth token, for an `oauth_token` account; empty for an env one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    secret: String,
    /// What the duplicate check compares: the token's hash, or the block's.
    secret_sha256: String,
    usage_enabled: bool,
    created_at: String,
    updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    email: Option<String>,
    /// Absent on every row written before there was a second CLI to choose.
    #[serde(default)]
    provider: AccountProvider,
    /// The block, for an `env` account; empty for an OAuth one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    env: Vec<EnvVar>,
    /// Whether it is in the rotation pool, when somebody said; absent on every
    /// row written before there was a pool, which reads as [`default_rotation`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rotation: Option<bool>,
    /// The auto-compact window somebody set for its claude sessions; absent on
    /// every row that has none, which leaves the CLI to its own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_compact_window: Option<u64>,
}

/// Whether an account nobody has put in or taken out of the rotation pool is in
/// it: a Claude OAuth token is, because every one of them is the same product
/// with its own quota; an env block usually is not — it is a gateway, a key
/// billed differently, often another vendor's models — and codex sessions do
/// not rotate at all.
pub fn default_rotation(provider: AccountProvider, kind: AccountKind) -> bool {
    (provider == AccountProvider::Claude && kind == AccountKind::OauthToken)
        || (provider == AccountProvider::Agy && kind == AccountKind::NativeLogin)
}

impl StoredAccount {
    fn to_public(&self) -> Account {
        Account {
            id: self.id.clone(),
            label: self.label.clone(),
            kind: self.kind,
            email: Optional(self.email.clone()),
            usage_enabled: self.usage_enabled,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            // Whether a check ran is not a property of the stored account; the
            // route that stored it is the only thing that knows.
            unverified: Optional(None),
            provider: self.provider,
            env_keys: Optional((self.kind == AccountKind::Env).then(|| self.env.iter().map(|var| var.key.clone()).collect())),
            // Not a property of the stored row either: the rests live in this
            // instance's database, and [`AccountsStore::with_rests`] adds them.
            rest: Vec::new(),
            rotation: self.in_pool(),
            auto_compact_window: Optional(self.auto_compact_window),
        }
    }

    /// Whether this account is in the rotation pool.
    fn in_pool(&self) -> bool {
        self.rotation.unwrap_or_else(|| default_rotation(self.provider, self.kind))
    }

    /// What this account puts into a spawn of its CLI.
    ///
    /// The launch says which CLI it is for, and a spawn refuses one that is not
    /// its own by that word ([`AccountLaunch::provider`]). So it is checked
    /// against the account's own CLI here rather than taken from the login: a
    /// login filed under the wrong CLI must not get to vouch for itself.
    ///
    /// The auto-compact window goes in last, as one more of the account's
    /// variables: a rotation swaps it with the rest of them, and a spawn that
    /// finds it set leaves it alone rather than filling in a window of its own.
    fn launch(&self, logins: &Logins, paths: &Paths) -> Result<AccountLaunch, AccountError> {
        let mut launch = logins
            .of(self.provider)
            .spawn_launch(paths, &self.id, self.kind, &self.secret, &self.env)?;
        if launch.provider != self.provider {
            return Err(AccountError::ProviderMismatch {
                account: self.provider,
                wanted: launch.provider,
            });
        }
        if let Some(window) = self.compact_window() {
            launch.env.push((CLAUDE_AUTO_COMPACT_WINDOW_ENV.to_string(), window.to_string()));
        }
        Ok(launch)
    }

    /// The auto-compact window [`Self::launch`] starts this account's sessions
    /// with, or `None` when it adds none.
    ///
    /// The setting, unless the block sets the variable itself: a block is handed
    /// over as typed, so its own value is the one the CLI would read anyway. And
    /// never more than the context window the block declares, because a
    /// gateway's model is usually one the CLI does not know, and it would measure
    /// the window against a size the gateway refuses long before — nor less than
    /// [`AUTO_COMPACT_WINDOW_RANGE`] takes, which the CLI would raise anyway,
    /// with a warning.
    fn compact_window(&self) -> Option<u64> {
        let window = self.auto_compact_window.filter(|_| self.provider == AccountProvider::Claude)?;
        let set = |key: &str| self.env.iter().find(|var| var.key == key).map(|var| var.value.as_str());
        if set(CLAUDE_AUTO_COMPACT_WINDOW_ENV).is_some() {
            return None;
        }
        let declared = set(CLAUDE_MAX_CONTEXT_TOKENS_ENV)
            .and_then(|declared| declared.trim().parse::<u64>().ok())
            .filter(|declared| *declared > 0);
        let window = declared.map_or(window, |declared| window.min(declared));
        Some(window.clamp(*AUTO_COMPACT_WINDOW_RANGE.start(), *AUTO_COMPACT_WINDOW_RANGE.end()))
    }

    /// Every value this account could see echoed back at it by a CLI.
    fn secrets(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.secret).chain(self.env.iter().map(|var| &var.value))
    }
}

/// The current accounts and per-provider defaults, read out of the store's tables.
#[derive(Debug, Clone, Default)]
struct AccountsSnapshot {
    default_account_id: Option<String>,
    accounts: Vec<StoredAccount>,
    default_codex_account_id: Option<String>,
    default_agy_account_id: Option<String>,
}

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

const MAX_SECRET_LENGTH: usize = 4096;
const MAX_LABEL_LENGTH: usize = 100;

use droppen_base::text::sha256_hex;

/// Whether `id` is a plain uuid. A directory is only ever named after one.
pub fn is_uuid(id: &str) -> bool {
    let groups = [8usize, 4, 4, 4, 12];
    let mut parts = id.split('-');
    for length in groups {
        let Some(part) = parts.next() else { return false };
        if part.len() != length || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
    }
    parts.next().is_none()
}

fn require_uuid(id: &str) -> Result<&str, AccountError> {
    if is_uuid(id) {
        Ok(id)
    } else {
        Err(AccountError::Invalid(format!("invalid account id: {id}")))
    }
}

/// `<data>/accounts/<id>`: machine-level, shared by every instance.
///
/// A free function beside [`AccountsStore::account_dir`] so the quota readings,
/// which live in this directory and are written from places that hold no store
/// (a session's driver), spell the layout the same way the store does.
pub fn account_dir_in(paths: &Paths, id: &str) -> Result<PathBuf, AccountError> {
    Ok(paths.data_dir().join("accounts").join(require_uuid(id)?))
}

/// `<data>/accounts/<id>/claude`: the account's usage login. See
/// [`AccountsStore::usage_config_dir`].
pub fn usage_config_dir_in(paths: &Paths, id: &str) -> Result<PathBuf, AccountError> {
    Ok(account_dir_in(paths, id)?.join("claude"))
}

/// `<data>/accounts/<id>/agy`: the account's isolated Antigravity home root
/// (containing `.gemini/`).
pub fn agy_home_dir_in(paths: &Paths, id: &str) -> Result<PathBuf, AccountError> {
    Ok(account_dir_in(paths, id)?.join("agy"))
}

/// `<data>/accounts/<id>/agy/.gemini`: the account's `--gemini-dir` passed to
/// `agy acp` so native file-backed OAuth tokens and per-account state stay
/// isolated from `~/.gemini` and from other AGY accounts.
pub fn agy_gemini_dir_in(paths: &Paths, id: &str) -> Result<PathBuf, AccountError> {
    Ok(agy_home_dir_in(paths, id)?.join(".gemini"))
}

/// A random v4 uuid, lowercase and hyphenated — the shape `randomUUID()` emits.
fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn normalize_secret(raw: &str) -> Result<String, AccountError> {
    let secret = raw.trim();
    if secret.is_empty() {
        return Err(AccountError::Invalid("the token is empty".into()));
    }
    if secret.len() > MAX_SECRET_LENGTH {
        return Err(AccountError::Invalid("the token is implausibly long".into()));
    }
    if secret.chars().any(char::is_whitespace) {
        return Err(AccountError::Invalid("the token contains whitespace".into()));
    }
    Ok(secret.to_string())
}

fn normalize_label(raw: &str) -> Result<String, AccountError> {
    let label = raw.trim();
    if label.is_empty() {
        return Err(AccountError::Invalid("the label is empty".into()));
    }
    Ok(label.chars().take(MAX_LABEL_LENGTH).collect())
}

/// A missing `kind` or `provider` is a row from before the field existed, and
/// reads as what that build could only have meant: a Claude OAuth token. A
/// field that is *present and unrecognised* is the opposite case and must not
/// take the same fallback — a row this build cannot read would otherwise be
/// handed to a spawn as an OAuth token it is not, which bills the wrong login
/// or 401s under a label that says everything is fine. It is dropped, loudly,
/// exactly as a row with no usable secret is.
fn sanitize_account(raw: &serde_json::Value, now: &str) -> Option<StoredAccount> {
    let object = raw.as_object()?;
    let id = object.get("id").and_then(|v| v.as_str()).filter(|id| is_uuid(id))?;
    let provider = match object.get("provider").and_then(|v| v.as_str()).map(str::trim) {
        None | Some("") | Some("claude") => AccountProvider::Claude,
        Some("codex") => AccountProvider::Codex,
        Some("agy") => AccountProvider::Agy,
        Some(other) => {
            tracing::warn!(account = %id, provider = %other, "an account for a CLI this build does not know is not an account");
            return None;
        }
    };
    let string = |key: &str| object.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let secret = string("secret").filter(|s| !s.is_empty());
    let raw_kind = object.get("kind").and_then(|v| v.as_str()).map(str::trim);

    let (kind, env) = match raw_kind {
        None | Some("") | Some("oauth_token") => (AccountKind::OauthToken, Vec::new()),
        Some("env") => (AccountKind::Env, read_env(object.get("env"))),
        Some("native_login") => (AccountKind::NativeLogin, Vec::new()),
        Some(other) => {
            tracing::warn!(account = %id, kind = %other, "an account whose kind this build does not know is not an account");
            return None;
        }
    };

    // A credential-shaped row with no credential in it is not an account: it
    // would hand a spawn nothing and let it fall through to whatever login the
    // machine has lying about, under a label that says otherwise.
    let secret = match kind {
        AccountKind::OauthToken => secret?,
        AccountKind::Env => {
            if env.is_empty() {
                tracing::warn!(account = %id, "an env account with no variables is not an account");
                return None;
            }
            String::new()
        }
        AccountKind::NativeLogin => String::new(),
    };
    if let Err(error) = validate_pairing(provider, kind) {
        tracing::warn!(account = %id, %error, "an account naming a credential its CLI cannot take is not an account");
        return None;
    }
    let hash = match kind {
        AccountKind::OauthToken => string("secretSha256").unwrap_or_else(|| sha256_hex(&secret)),
        // Never the stored hash for an env account: a converted v1 row's hash is
        // of the bare token, and the duplicate check now compares blocks.
        AccountKind::Env => block_sha256(&env),
        AccountKind::NativeLogin => string("secretSha256").unwrap_or_else(|| sha256_hex(&format!("native_login:{id}"))),
    };
    Some(StoredAccount {
        id: id.to_string(),
        label: string("label").filter(|l| !l.trim().is_empty()).unwrap_or_else(|| id.to_string()),
        kind,
        secret,
        secret_sha256: hash,
        usage_enabled: object.get("usageEnabled") == Some(&serde_json::Value::Bool(true)),
        created_at: string("createdAt").unwrap_or_else(|| now.to_string()),
        updated_at: string("updatedAt").unwrap_or_else(|| now.to_string()),
        email: string("email").filter(|e| !e.is_empty()),
        provider,
        env,
        rotation: object.get("rotation").and_then(|v| v.as_bool()),
        // Read back only where it could have been written: a claude account, in
        // range. Anything else is a hand edit, and reads as no window at all.
        auto_compact_window: object
            .get("autoCompactWindow")
            .and_then(|v| v.as_u64())
            .filter(|window| validate_auto_compact_window(provider, Some(*window)).is_ok()),
    })
}

/// The `env` array of a row this build wrote, dropping anything unusable.
fn read_env(raw: Option<&serde_json::Value>) -> Vec<EnvVar> {
    let Some(entries) = raw.and_then(|value| value.as_array()) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let object = entry.as_object()?;
            // The denylist again, on the way *in*: the payload column is also
            // hand-editable, and a row that named `CLAUDE_CONFIG_DIR` would
            // move where transcripts land.
            let key = object
                .get("key")
                .and_then(|v| v.as_str())
                .filter(|key| is_env_name(key) && !DENIED_ENV_KEYS.contains(key))?;
            let value = object.get("value").and_then(|v| v.as_str())?;
            Some(EnvVar {
                key: key.to_string(),
                value: value.to_string(),
            })
        })
        .collect()
}

impl AccountsStore {
    /// A store rooted at the given path set, over the machine-wide database,
    /// starting each CLI the way its login says.
    pub fn new(paths: Arc<Paths>, logins: Logins) -> Self {
        let db = db::at(paths.config_db());
        Self { paths, db, logins }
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

    /// The accounts and per-provider defaults, read from `accounts` and `kv`.
    fn snapshot(&self) -> AccountsSnapshot {
        let now = now_iso();
        self.db.read(|conn| load_snapshot(conn, &now)).unwrap_or_else(|error| {
            tracing::error!(database = %self.db.path().display(), %error, "cannot read the accounts out of the state database");
            AccountsSnapshot::default()
        })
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

    /// Fill in each account's active rests.
    fn with_rests(&self, mut accounts: Vec<Account>) -> Vec<Account> {
        if accounts.is_empty() {
            return accounts;
        }
        let mut rests = self.limit_log().active_rests(super::rest::now_ms());
        for account in &mut accounts {
            account.rest = rests.remove(&account.id).unwrap_or_default();
        }
        accounts
    }

    /// Every stored account, secrets stripped.
    pub async fn list(&self) -> Vec<Account> {
        self.with_rests(self.snapshot().accounts.iter().map(StoredAccount::to_public).collect())
    }

    /// One account, or `None`.
    pub async fn get(&self, id: &str) -> Option<Account> {
        let account = self.stored(id).as_ref().map(StoredAccount::to_public)?;
        self.with_rests(vec![account]).pop()
    }

    /// The account new sessions of this CLI follow, if one is configured.
    ///
    /// Per CLI because the two are not interchangeable: a codex thread cannot be
    /// started under an Anthropic token, so one machine-wide default would have
    /// to be ignored by whichever CLI it did not name — silently, on the spawn
    /// path, which is the worst place to be surprised.
    pub async fn default_account_id(&self, provider: AccountProvider) -> Option<String> {
        let file = self.snapshot();
        match provider {
            AccountProvider::Claude => file.default_account_id,
            AccountProvider::Codex => file.default_codex_account_id,
            AccountProvider::Agy => file.default_agy_account_id,
        }
    }

    /// Whether somebody chose the machine's own login as this CLI's default,
    /// rather than leaving the default unset (see [`LOCAL_DEFAULT`]).
    pub fn local_is_default(&self, provider: AccountProvider) -> bool {
        self.db
            .kv_get(SETTINGS_SCOPE, provider.default_key())
            .is_some_and(|value| value == LOCAL_DEFAULT)
    }

    /// The whole list plus all CLI defaults, as `GET /api/accounts` returns it.
    pub async fn account_list(&self) -> AccountList {
        let file = self.snapshot();
        AccountList {
            default_account_id: Nullable(file.default_account_id.clone()),
            accounts: self.with_rests(file.accounts.iter().map(StoredAccount::to_public).collect()),
            default_codex_account_id: Nullable(file.default_codex_account_id.clone()),
            default_agy_account_id: Nullable(file.default_agy_account_id.clone()),
            local: self.local_logins(),
        }
    }

    /// The machine's own logins, from this instance's rests and the machine's
    /// shared readings of the local logins. Small reads, no spawn.
    pub fn local_logins(&self) -> super::local_login::LocalLogins {
        let reading = super::quota::UsageLogin::Local
            .reading_file(&self.paths)
            .map(|path| super::quota::readings::load(&path))
            .unwrap_or_default();
        let agy_reading = super::quota::UsageLogin::AgyLocal
            .reading_file(&self.paths)
            .map(|path| super::quota::readings::load(&path))
            .unwrap_or_default();
        let mut logins = self.logins.local_logins(&self.limit_log(), &reading, &agy_reading, super::rest::now_ms());
        logins.claude.is_default = self.local_is_default(AccountProvider::Claude);
        logins.codex.is_default = self.local_is_default(AccountProvider::Codex);
        logins.agy.is_default = self.local_is_default(AccountProvider::Agy);
        logins
    }

    /// One row, as the store understands it, or nothing.
    ///
    /// A row whose payload will not survive [`sanitize_account`] is *not* an
    /// account with some fields missing; it is not an account. That is the same
    /// judgement the file's reader made, and it matters most for `secret`:
    /// keeping the row and treating an unreadable credential as an absent one
    /// would hand a spawn no token and let it fall through to whatever login the
    /// machine has lying about, under a label that says otherwise.
    fn stored(&self, id: &str) -> Option<StoredAccount> {
        let now = now_iso();
        self.db
            .read(|conn| {
                let raw: Option<String> = conn
                    .query_row("SELECT payload FROM accounts WHERE id = ?1", (id,), |row| row.get(0))
                    .optional()?;
                Ok(raw
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                    .and_then(|value| sanitize_account(&value, &now)))
            })
            .unwrap_or(None)
    }

    /// Store a new account.
    ///
    /// Adding one deliberately does not make it the default: that would silently
    /// move every new session off the local login before it has been verified.
    pub async fn create(&self, label: &str, provider: AccountProvider, credential: Credential) -> Result<Account, AccountError> {
        self.create_with(label, provider, credential, None).await
    }

    /// Normalize, verify spawnability, and hash an incoming credential.
    fn prepare_credential(
        &self,
        id: &str,
        provider: AccountProvider,
        credential: Credential,
    ) -> Result<(String, Vec<EnvVar>, String), AccountError> {
        let kind = credential.kind();
        let (secret, env) = match credential {
            Credential::Oauth(secret) => (normalize_secret(&secret)?, Vec::new()),
            Credential::Env(env) => (String::new(), env),
            Credential::NativeLogin => (String::new(), Vec::new()),
        };
        // Proved to be spawnable before it is stored: a codex block with no key
        // variable in it is a row nothing could ever start.
        self.logins.of(provider).spawn_launch(&self.paths, id, kind, &secret, &env)?;
        let hash = match kind {
            AccountKind::OauthToken => sha256_hex(&secret),
            AccountKind::Env => block_sha256(&env),
            AccountKind::NativeLogin => sha256_hex(&format!("native_login:{id}")),
        };
        Ok((secret, env, hash))
    }

    /// [`AccountsStore::create`], putting the account in or out of the rotation
    /// pool when `rotation` says; `None` leaves it at [`default_rotation`].
    pub async fn create_with(
        &self,
        label: &str,
        provider: AccountProvider,
        credential: Credential,
        rotation: Option<bool>,
    ) -> Result<Account, AccountError> {
        let kind = credential.kind();
        validate_pairing(provider, kind)?;
        let label = normalize_label(label)?;
        let id = new_uuid();
        let (secret, env, hash) = self.prepare_credential(&id, provider, credential)?;
        if kind == AccountKind::NativeLogin && provider == AccountProvider::Agy {
            if let Ok(gemini_dir) = agy_gemini_dir_in(&self.paths, &id) {
                if let Some(parent) = gemini_dir.parent() {
                    let _ = droppen_base::fsutil::ensure_private_dir(parent);
                }
                if let Err(error) = droppen_base::fsutil::ensure_private_dir(&gemini_dir) {
                    return Err(AccountError::Io(format!("cannot prepare account login directory: {error}")));
                }
            }
        }

        let now = now_iso();
        let account = StoredAccount {
            id,
            label,
            kind,
            secret,
            secret_sha256: hash.clone(),
            // Only the verify step (a real `claude auth status`) may turn this on.
            usage_enabled: false,
            created_at: now.clone(),
            updated_at: now,
            email: None,
            provider,
            env,
            rotation,
            auto_compact_window: None,
        };
        let public = account.to_public();
        self.db
            .write(|tx| {
                // Inside the transaction, so that the machine's other server
                // storing the same token at the same moment produces a duplicate
                // rather than two accounts sharing one credential.
                let now = now_iso();
                // Scoped to the provider, because one string can legitimately be
                // two credentials: a relay that fronts both vendors issues a
                // single key, and storing it once for claude must not make it
                // unstorable for codex. Within one CLI it is still a merge and
                // still refused.
                if let Some(clash) = load_accounts(tx, &now)?
                    .into_iter()
                    .find(|a| a.secret_sha256 == hash && a.provider == provider)
                {
                    return Ok(Err(AccountError::Duplicate {
                        existing_id: clash.id,
                        existing_label: clash.label,
                    }));
                }
                tx.execute("INSERT INTO accounts (id, payload) VALUES (?1, ?2)", (&account.id, payload_of(&account)))?;
                Ok(Ok(()))
            })
            .map_err(store_db)??;
        Ok(public)
    }

    /// Patch an account's label, email, usage flag, pool membership,
    /// auto-compact window or credential. `None` leaves a field alone.
    ///
    /// Replacing the credential is what re-authorization is: the id survives, and
    /// with it every `sessionAccounts` binding, so a session mid-conversation
    /// carries on under the same account with a token that works again.
    pub async fn update(&self, id: &str, patch: AccountPatch) -> Result<Option<Account>, AccountError> {
        let new_credential = patch.credential.is_some();
        let updated = self
            .db
            .write(|tx| {
                let now = now_iso();
                let accounts = load_accounts(tx, &now)?;
                let Some(mut account) = accounts.iter().find(|a| a.id == id).cloned() else {
                    return Ok(Ok(None));
                };
                // Normalized and checked for a clash before anything is written:
                // a credential another account already holds would make two
                // accounts one, and re-authorizing into the same token this
                // account already has is a no-op rather than a clash.
                if let Some(credential) = patch.credential {
                    if credential.kind() != account.kind {
                        return Ok(Err(AccountError::Invalid(match account.kind {
                            AccountKind::OauthToken => {
                                "this is an OAuth account: re-authorize it or paste a new token, not an environment block".to_string()
                            }
                            AccountKind::Env => "this is an env account: replace its environment block, not a token".to_string(),
                            AccountKind::NativeLogin => "this is a native-login account: sign in through its login wizard instead of pasting a credential".to_string(),
                        })));
                    }
                    let (secret, env, hash) = match self.prepare_credential(id, account.provider, credential) {
                        Ok(prepared) => prepared,
                        Err(error) => return Ok(Err(error)),
                    };
                    if let Some(clash) = accounts
                        .iter()
                        .find(|a| a.secret_sha256 == hash && a.id != id && a.provider == account.provider)
                    {
                        return Ok(Err(AccountError::Duplicate {
                            existing_id: clash.id.clone(),
                            existing_label: clash.label.clone(),
                        }));
                    }
                    account.secret = secret;
                    account.env = env;
                    account.secret_sha256 = hash;
                }
                if let Some(label) = patch.label {
                    account.label = match normalize_label(&label) {
                        Ok(label) => label,
                        Err(error) => return Ok(Err(error)),
                    };
                }
                if let Some(email) = patch.email {
                    let email = email.trim().to_string();
                    account.email = (!email.is_empty()).then_some(email);
                }
                if let Some(usage_enabled) = patch.usage_enabled {
                    account.usage_enabled = usage_enabled;
                }
                if let Some(rotation) = patch.rotation {
                    account.rotation = Some(rotation);
                }
                if let Some(window) = patch.auto_compact_window {
                    if let Err(error) = validate_auto_compact_window(account.provider, window) {
                        return Ok(Err(error));
                    }
                    account.auto_compact_window = window;
                }
                account.updated_at = now;
                tx.execute("UPDATE accounts SET payload = ?2 WHERE id = ?1", (id, payload_of(&account)))?;
                Ok(Ok(Some(account.to_public())))
            })
            .map_err(store_db)??;
        let Some(account) = updated else { return Ok(None) };
        // A refused credential rests the account until somebody changes it, and
        // this is somebody changing it. Only the `auth` rest goes: a new token
        // does not refill a spent quota.
        if new_credential {
            if let Err(error) = self.limit_log().clear_class(id, LimitClass::Auth) {
                tracing::warn!(account = %id, %error, "cannot clear the auth rest of a re-authorized account");
            }
        }
        Ok(self.with_rests(vec![account]).pop())
    }

    /// Remove an account, its bindings, its default status and its probe login.
    ///
    /// `Ok(false)` means there was no such account; a failed write is an error,
    /// not a "not found".
    pub async fn delete(&self, id: &str) -> Result<bool, AccountError> {
        // Three tables, one transaction: an account cannot survive as the thing
        // a session is still bound to, and a binding cannot outlive the
        // credential it names, however the process dies in between.
        let removed = self
            .db
            .write(|tx| {
                if tx.execute("DELETE FROM accounts WHERE id = ?1", (id,))? == 0 {
                    return Ok(false);
                }
                tx.execute("DELETE FROM session_accounts WHERE account_id = ?1", (id,))?;
                tx.execute(
                    "DELETE FROM kv WHERE scope = ?1 AND key IN (?2, ?3, ?4) AND value = ?5",
                    (SETTINGS_SCOPE, DEFAULT_KEY, DEFAULT_CODEX_KEY, DEFAULT_AGY_KEY, id),
                )?;
                Ok(true)
            })
            .map_err(store_db)?;
        if !removed {
            return Ok(false);
        }
        // Its rests name an account that no longer exists. The log keeps its
        // events: they are history, and history does not stop being true.
        if let Err(error) = self.limit_log().clear(id, None) {
            tracing::warn!(account = %id, %error, "cannot clear the rests of a deleted account");
        }
        // The probe login lives outside the store; drop it with the account.
        if let Ok(dir) = self.account_dir(id) {
            let _ = tokio::fs::remove_dir_all(dir).await;
        }
        Ok(true)
    }

    /// Point new sessions of one CLI at an account, or back at the local login
    /// with `None`.
    ///
    /// `None` is written down as a choice ([`LOCAL_DEFAULT`]), not as the
    /// absence of one: somebody who picked their own login keeps it even when
    /// it is signed out, where an unset default would start on a stand-in.
    ///
    /// `Ok(false)` means there was no such account; an account belonging to the
    /// *other* CLI is refused rather than stored, because a default nothing can
    /// spawn under is a setting that only fails later.
    pub async fn set_default(&self, id: Option<&str>, provider: AccountProvider) -> Result<bool, AccountError> {
        let key = provider.default_key();
        let known = self
            .db
            .write(|tx| match id {
                None => {
                    droppen_instance::db::kv_set_in(tx, SETTINGS_SCOPE, key, LOCAL_DEFAULT)?;
                    Ok(Ok(true))
                }
                Some(id) => {
                    let now = now_iso();
                    let Some(account) = load_accounts(tx, &now)?.into_iter().find(|account| account.id == id) else {
                        return Ok(Ok(false));
                    };
                    if account.provider != provider {
                        return Ok(Err(AccountError::Invalid(format!(
                            "\"{}\" is a {} account, so it cannot be the default for {} sessions",
                            account.label,
                            account.provider.label(),
                            provider.label()
                        ))));
                    }
                    droppen_instance::db::kv_set_in(tx, SETTINGS_SCOPE, key, id)?;
                    Ok(Ok(true))
                }
            })
            .map_err(store_db)??;
        Ok(known)
    }

    /// Leave one CLI with no default at all — neither an account nor a chosen
    /// local login — as a fresh install has: new sessions then start on the
    /// local login, or on a stand-in while it is signed out
    /// ([`super::rotation::start_choice`]).
    pub async fn clear_default(&self, provider: AccountProvider) -> Result<(), AccountError> {
        self.db
            .write(|tx| droppen_instance::db::kv_remove_in(tx, SETTINGS_SCOPE, provider.default_key()))
            .map_err(store_db)?;
        Ok(())
    }

    /// The account a claude session is pinned to.
    ///
    /// The join is the rule the file's reader applied by hand: a binding that
    /// names an account nobody has any more is not a binding.
    pub async fn session_account_id(&self, session_id: &str) -> Option<String> {
        self.db
            .read(|conn| {
                conn.query_row(
                    "SELECT b.account_id
                       FROM session_accounts b
                       JOIN accounts a ON a.id = b.account_id
                      WHERE b.session_id = ?1",
                    (session_id,),
                    |row| row.get::<_, String>(0),
                )
                .optional()
            })
            .unwrap_or(None)
    }

    /// The account a session is pinned to, when it belongs to this CLI.
    ///
    /// One binding table serves both CLIs, so "there is a row for this id" is
    /// not on its own evidence that *this* CLI knows the session: ids are
    /// uuids, and a codex thread id posted to the claude route names a row
    /// that has nothing to do with claude. Every caller that treats a binding
    /// as proof of ownership has to ask this question instead of the one
    /// above.
    pub async fn session_account_id_for(&self, session_id: &str, provider: AccountProvider) -> Option<String> {
        let bound = self.session_account_id(session_id).await?;
        let account = self.stored(&bound)?;
        (account.provider == provider).then_some(bound)
    }

    /// That binding resolved to a name, as the session payloads carry it.
    pub async fn session_account_ref(&self, session_id: &str) -> Option<AccountRef> {
        let account = self.stored(&self.session_account_id(session_id).await?)?;
        Some(AccountRef {
            id: account.id,
            label: account.label,
        })
    }

    /// Every claude session id that is pinned to an account.
    ///
    /// The join rather than a whole snapshot: the session feed asks for this
    /// every couple of seconds per open session, and it has no use for the
    /// payloads — which is exactly the sort of question the file could not be
    /// asked without reading all of it.
    pub async fn session_account_map(&self) -> BTreeMap<String, String> {
        self.db
            .read(|conn| {
                let mut statement = conn.prepare_cached(
                    "SELECT b.session_id, b.account_id
                       FROM session_accounts b
                       JOIN accounts a ON a.id = b.account_id",
                )?;
                let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
                Ok(rows.filter_map(Result::ok).collect())
            })
            .unwrap_or_default()
    }

    /// Pin a session to an account, or unpin it with `None`.
    ///
    /// One row of two short strings. This is the write that used to re-encode
    /// and re-`fsync` every account's OAuth token, and it happened every time a
    /// session was started under an account.
    pub async fn bind_session_account(&self, session_id: &str, account_id: Option<&str>, expect: AccountProvider) -> Result<(), AccountError> {
        self.db
            .write(|tx| {
                let Some(account_id) = account_id else {
                    tx.execute("DELETE FROM session_accounts WHERE session_id = ?1", (session_id,))?;
                    return Ok(Ok(()));
                };
                let now = now_iso();
                let Some(account) = load_accounts(tx, &now)?.into_iter().find(|account| account.id == account_id) else {
                    return Ok(Err(AccountError::NotFound(account_id.to_string())));
                };
                // One binding table for both CLIs, so the pairing is checked
                // here rather than implied by which route wrote the row.
                if account.provider != expect {
                    return Ok(Err(AccountError::ProviderMismatch {
                        account: account.provider,
                        wanted: expect,
                    }));
                }
                tx.execute(
                    "INSERT INTO session_accounts (session_id, account_id) VALUES (?1, ?2)
                     ON CONFLICT (session_id) DO UPDATE SET account_id = excluded.account_id",
                    (session_id, account_id),
                )?;
                Ok(Ok(()))
            })
            .map_err(store_db)??;
        Ok(())
    }

    /// Take every stored credential out of a piece of text.
    ///
    /// The other half of [`droppen_base::process_env::redact_secrets`], and the half
    /// that does not have to guess. A pattern can only catch credentials that
    /// *look* like credentials, and two of the three kinds this store now holds
    /// look like nothing at all: an `auth_token` for somebody's gateway and a
    /// relay's codex key are arbitrary strings. A CLI handed one and refused
    /// quotes it back, and that line travels through `injection.error` into
    /// `GET /api/sessions/{source}/{id}` — so the exact values are matched here,
    /// where they are known, and the pattern stays as the second layer for the
    /// credentials this server never stored (the user's own `~/.claude` login,
    /// a key in a prompt).
    ///
    /// Longest first, so a credential that contains another is not left as a
    /// readable tail. One database read, on a path that only runs when a CLI
    /// has already failed.
    pub fn redact_known_secrets(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        // Every value of every block, not just the one field that used to hold
        // a token: a block is a credential in as many pieces as the user typed,
        // and a CLI refused by one of them quotes that one back. Keys are left
        // alone — a variable *name* is not a secret, and blanking it would make
        // the complaint unreadable. The longest-first rule lives with the
        // helper, so this layer and the probe's cannot drift.
        let secrets = self.known_secrets();
        droppen_base::process_env::redact_values(text, secrets.iter().map(String::as_str))
    }

    /// Every secret value currently stored across all accounts, for exact-value
    /// redaction alongside other secret stores.
    pub fn known_secrets(&self) -> Vec<String> {
        self.snapshot().accounts.iter().flat_map(StoredAccount::secrets).cloned().collect()
    }

    /// The one place a stored secret is read for a spawn.
    ///
    /// Everything the API lists goes through [`Account`], which has no field
    /// for it. The one other caller that reads the block itself is
    /// [`Self::env_block`], which hands it back to the person editing it.
    pub async fn account_env(&self, id: &str) -> Result<AccountLaunch, AccountError> {
        self.stored(id)
            .ok_or_else(|| AccountError::NotFound(id.to_string()))?
            .launch(&self.logins, &self.paths)
    }

    /// An env account's whole block, as the text it was typed as.
    ///
    /// The account list names only the variables ([`Account::env_keys`]); this
    /// is how the settings page opens its editor on what is stored instead of
    /// on an empty box. It is deliberately a route of its own rather than a
    /// field on [`Account`]: reading a credential back is an act, and only the
    /// editor asks for it.
    ///
    /// Values are rendered as they were stored, with quotes around the ones
    /// whose leading or trailing spaces would otherwise be trimmed on the way
    /// back in, so this text parses to the same block.
    pub async fn env_block(&self, id: &str) -> Result<String, AccountError> {
        let account = self.stored(id).ok_or_else(|| AccountError::NotFound(id.to_string()))?;
        if account.kind != AccountKind::Env {
            return Err(AccountError::Invalid("this account has no environment block".to_string()));
        }
        Ok(account.env.iter().map(EnvVar::render).collect::<Vec<_>>().join("\n"))
    }

    /// The values of a few *named* variables of an env account's block.
    ///
    /// Deliberately not "the block": the caller says which keys it wants and
    /// gets nothing else. What this exists for is the handful of variables
    /// that are configuration rather than credential — `ANTHROPIC_MODEL` and
    /// the alias overrides beside it, which decide what the model picker may
    /// honestly offer for this account.
    ///
    /// Whether a named key is a secret is the caller's business and not
    /// knowable here: a block is free-form, and `ANTHROPIC_MODEL` is a model
    /// name for everyone who sets it. The rule for a caller is the obvious one
    /// — ask for keys whose values may be shown, and nothing else.
    ///
    /// An OAuth account has no block, and answers with nothing.
    pub async fn env_values(&self, id: &str, wanted: &[&str]) -> BTreeMap<String, String> {
        let Some(account) = self.stored(id).filter(|account| account.kind == AccountKind::Env) else {
            return BTreeMap::new();
        };
        account
            .env
            .into_iter()
            .filter(|var| wanted.contains(&var.key.as_str()))
            .map(|var| (var.key, var.value))
            .collect()
    }

    /// A name for *which* credential this account currently holds.
    ///
    /// The hash the duplicate check already compares — of the token, or of the
    /// canonical block — and not a secret: it is what the store publishes about
    /// a credential when the credential itself must stay here.
    ///
    /// It exists because an account id says who is billed and nothing about
    /// what is in the environment. A resident claude process is started once
    /// and then fed messages for hours; re-authorizing its account, or fixing a
    /// wrong `ANTHROPIC_BASE_URL` in its block, changes nothing about the
    /// process already running. Carrying this in the resident's fingerprint is
    /// what makes the next message retire it.
    pub async fn credential_hash(&self, id: &str) -> Option<String> {
        self.stored(id).map(|account| account.secret_sha256)
    }

    /// The auto-compact window this account's spawns start with right now, as
    /// [`Self::account_env`] puts it in their environment; `None` when it puts
    /// none there.
    ///
    /// Beside [`Self::credential_hash`] for the same reason: the CLI reads the
    /// window once, when it starts, so a window changed in the settings reaches
    /// a resident that is already running only if its fingerprint names the
    /// window it was started with.
    pub async fn auto_compact_window(&self, id: &str) -> Option<u64> {
        self.stored(id).and_then(|account| account.compact_window())
    }
}

/// The current accounts and per-provider defaults, read from `accounts` and `kv`.
fn load_snapshot(conn: &Connection, now: &str) -> rusqlite::Result<AccountsSnapshot> {
    let accounts = load_accounts(conn, now)?;
    let ids: HashSet<&str> = accounts.iter().map(|account| account.id.as_str()).collect();
    // A default naming nothing is not a default: a row that disagrees with the
    // accounts table is not a truth.
    let default_of = |key: &str| -> rusqlite::Result<Option<String>> {
        Ok(conn
            .query_row("SELECT value FROM kv WHERE scope = ?1 AND key = ?2", (SETTINGS_SCOPE, key), |row| {
                row.get::<_, String>(0)
            })
            .optional()?
            .filter(|id| ids.contains(id.as_str())))
    };
    let default_account_id = default_of(DEFAULT_KEY)?;
    let default_codex_account_id = default_of(DEFAULT_CODEX_KEY)?;
    let default_agy_account_id = default_of(DEFAULT_AGY_KEY)?;
    Ok(AccountsSnapshot {
        default_account_id,
        accounts,
        default_codex_account_id,
        default_agy_account_id,
    })
}

/// Every account row, in the order they were stored.
///
/// `ORDER BY rowid` because that is the order the file's array had — the order
/// they were created in, which the list route hands to the client — and an
/// `UPDATE` keeps its rowid, so re-authorizing an
/// account leaves it where it was in the list. Each payload goes back through
/// [`sanitize_account`], so a row a person has edited by hand degrades in
/// exactly the way an entry in the file did.
fn load_accounts(conn: &Connection, now: &str) -> rusqlite::Result<Vec<StoredAccount>> {
    let mut statement = conn.prepare_cached("SELECT payload FROM accounts ORDER BY rowid")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows
        .filter_map(Result::ok)
        .filter_map(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .filter_map(|value| sanitize_account(&value, now))
        .collect())
}

/// One account as the row holds it: the same JSON the file held, minus the array
/// around it.
fn payload_of(account: &StoredAccount) -> String {
    serde_json::to_string(account).unwrap_or_default()
}

/// The fields [`AccountsStore::update`] may change; `None` means "leave it".
#[derive(Debug, Clone, Default)]
pub struct AccountPatch {
    /// New display name.
    pub label: Option<String>,
    /// New address; an empty string clears it.
    pub email: Option<String>,
    /// Whether the quota panel should probe this account.
    pub usage_enabled: Option<bool>,
    /// Put the account in or take it out of the rotation pool.
    pub rotation: Option<bool>,
    /// Set (`Some(Some(_))`) or clear (`Some(None)`) the auto-compact window;
    /// refused for anything but a claude account, and outside
    /// [`AUTO_COMPACT_WINDOW_RANGE`].
    pub auto_compact_window: Option<Option<u64>>,
    /// A replacement credential, from a re-authorization or a re-typed block.
    ///
    /// Has to match the account's own kind: an env block is not a re-authorized
    /// OAuth token and swapping one for the other silently would change what
    /// the account *is* under a label that says otherwise.
    pub credential: Option<Credential>,
}

/// A credential as it arrives, before it belongs to an account.
///
/// One type for the two shapes so that "which kind is this" is answered once,
/// by the thing holding the value, rather than by every caller comparing a
/// `kind` against which of two `Option`s happens to be set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    /// A `claude setup-token` token.
    Oauth(String),
    /// A parsed `KEY=VALUE` block.
    Env(Vec<EnvVar>),
    /// An isolated native CLI login directory managed on disk.
    NativeLogin,
}

impl Credential {
    /// The kind of account this credential makes.
    pub fn kind(&self) -> AccountKind {
        match self {
            Credential::Oauth(_) => AccountKind::OauthToken,
            Credential::Env(_) => AccountKind::Env,
            Credential::NativeLogin => AccountKind::NativeLogin,
        }
    }

    /// Every value a CLI could echo back, for the probe's own redaction.
    pub fn values(&self) -> Vec<&str> {
        match self {
            Credential::Oauth(secret) => vec![secret.as_str()],
            Credential::Env(env) => env.iter().map(|var| var.value.as_str()).collect(),
            Credential::NativeLogin => Vec::new(),
        }
    }
}

fn store_db(error: rusqlite::Error) -> AccountError {
    AccountError::Io(error.to_string())
}

fn now_iso() -> String {
    iso8601(std::time::SystemTime::now())
}

#[cfg(test)]
mod tests;
