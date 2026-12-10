//! Account domain types, credential validation, stored record model, and per-account directory layout.

use std::path::PathBuf;

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use crate::local_login::LocalLogins;
use crate::rest::AccountRest;
use droppen_base::env_block::{EnvVar, InvalidEnvBlock};
use droppen_base::text::sha256_hex;
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_instance::paths::Paths;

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
    /// The machine's own local CLI login (`~/.claude`, `~/.codex`, or `~/.gemini`).
    Local,
}

impl AccountKind {
    /// The variables a credential of this kind is, as it stands: the token
    /// under the variable an OAuth account is handed over in, or the block as
    /// it was typed. What every CLI's [`crate::login::Login`] starts from.
    pub fn vars(self, secret: &str, env: &[EnvVar]) -> Vec<(String, String)> {
        match self {
            AccountKind::OauthToken => vec![(CLAUDE_OAUTH_ENV.to_string(), secret.to_string())],
            AccountKind::Env => env.iter().map(|var| (var.key.clone(), var.value.clone())).collect(),
            AccountKind::NativeLogin | AccountKind::Local => Vec::new(),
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
pub(super) fn block_sha256(env: &[EnvVar]) -> String {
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
        (AccountProvider::Claude, AccountKind::OauthToken | AccountKind::Env | AccountKind::Local)
        | (AccountProvider::Codex, AccountKind::Env | AccountKind::Local)
        | (AccountProvider::Agy, AccountKind::NativeLogin | AccountKind::Env | AccountKind::Local) => Ok(()),
        (AccountProvider::Codex, AccountKind::OauthToken) => Err(AccountError::Invalid(
            "a codex account is a local login or a block of environment variables: codex reads no OAuth token Droppen could inject".to_string(),
        )),
        (AccountProvider::Agy, AccountKind::OauthToken) => Err(AccountError::Invalid(
            "an Antigravity account uses local login, native login, or an environment block, not a Claude OAuth token".to_string(),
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
    pub local: LocalLogins,
}

/// Everything one account contributes to a spawn, as its CLI's
/// [`crate::login::Login`] builds it.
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
pub(super) struct StoredAccount {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) kind: AccountKind,
    /// The OAuth token, for an `oauth_token` account; empty for an env one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) secret: String,
    /// What the duplicate check compares: the token's hash, or the block's.
    pub(super) secret_sha256: String,
    pub(super) usage_enabled: bool,
    pub(super) created_at: String,
    pub(super) updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) email: Option<String>,
    /// Absent on every row written before there was a second CLI to choose.
    #[serde(default)]
    pub(super) provider: AccountProvider,
    /// The block, for an `env` account; empty for an OAuth one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) env: Vec<EnvVar>,
    /// Whether it is in the rotation pool, when somebody said; absent on every
    /// row written before there was a pool, which reads as [`default_rotation`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) rotation: Option<bool>,
    /// The auto-compact window somebody set for its claude sessions; absent on
    /// every row that has none, which leaves the CLI to its own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) auto_compact_window: Option<u64>,
}

/// Whether an account nobody has put in or taken out of the rotation pool is in
/// it: a Claude OAuth or local-login account is, and an Antigravity native-login
/// or local-login account is, because they share the same product with separate
/// quotas; an env block usually is not — it is a gateway, a key billed
/// differently, often another vendor's models — and codex sessions do not rotate
/// at all.
pub fn default_rotation(provider: AccountProvider, kind: AccountKind) -> bool {
    (provider == AccountProvider::Claude && matches!(kind, AccountKind::OauthToken | AccountKind::Local))
        || (provider == AccountProvider::Agy && matches!(kind, AccountKind::NativeLogin | AccountKind::Local))
}

impl StoredAccount {
    pub(super) fn to_public(&self) -> Account {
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
            // instance's database, and [`super::AccountsStore::with_rests`] adds them.
            rest: Vec::new(),
            rotation: self.in_pool(),
            auto_compact_window: Optional(self.auto_compact_window),
        }
    }

    /// Whether this account is in the rotation pool.
    pub(super) fn in_pool(&self) -> bool {
        self.rotation.unwrap_or_else(|| default_rotation(self.provider, self.kind))
    }
}

/// The current accounts and per-provider defaults, read out of the store's tables.
#[derive(Debug, Clone, Default)]
pub(super) struct AccountsSnapshot {
    pub(super) default_account_id: Option<String>,
    pub(super) accounts: Vec<StoredAccount>,
    pub(super) default_codex_account_id: Option<String>,
    pub(super) default_agy_account_id: Option<String>,
}

const MAX_SECRET_LENGTH: usize = 4096;
const MAX_LABEL_LENGTH: usize = 100;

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
/// A free function beside [`super::AccountsStore::account_dir`] so the quota readings,
/// which live in this directory and are written from places that hold no store
/// (a session's driver), spell the layout the same way the store does.
pub fn account_dir_in(paths: &Paths, id: &str) -> Result<PathBuf, AccountError> {
    Ok(paths.data_dir().join("accounts").join(require_uuid(id)?))
}

/// `<data>/accounts/<id>/claude`: the account's usage login. See
/// [`super::AccountsStore::usage_config_dir`].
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
pub(super) fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(super) fn normalize_secret(raw: &str) -> Result<String, AccountError> {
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

pub(super) fn normalize_label(raw: &str) -> Result<String, AccountError> {
    let label = raw.trim();
    if label.is_empty() {
        return Err(AccountError::Invalid("the label is empty".into()));
    }
    Ok(label.chars().take(MAX_LABEL_LENGTH).collect())
}

/// The fields [`super::AccountsStore::update`] may change; `None` means "leave it".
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
    /// The machine's own local CLI login (`~/.claude`, `~/.codex`, or `~/.gemini`).
    Local,
}

impl Credential {
    /// The kind of account this credential makes.
    pub fn kind(&self) -> AccountKind {
        match self {
            Credential::Oauth(_) => AccountKind::OauthToken,
            Credential::Env(_) => AccountKind::Env,
            Credential::NativeLogin => AccountKind::NativeLogin,
            Credential::Local => AccountKind::Local,
        }
    }

    /// Every value a CLI could echo back, for the probe's own redaction.
    pub fn values(&self) -> Vec<&str> {
        match self {
            Credential::Oauth(secret) => vec![secret.as_str()],
            Credential::Env(env) => env.iter().map(|var| var.value.as_str()).collect(),
            Credential::NativeLogin | Credential::Local => Vec::new(),
        }
    }
}
