//! SQLite persistence for accounts and per-provider defaults: row sanitization, snapshots, and CRUD mutations.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension};

use super::model::{
    agy_gemini_dir_in, block_sha256, is_uuid, new_uuid, normalize_label, normalize_secret, validate_auto_compact_window, validate_pairing, Account,
    AccountError, AccountKind, AccountList, AccountPatch, AccountProvider, AccountsSnapshot, Credential, StoredAccount,
};
use super::AccountsStore;
use crate::local_login::{LocalLogin, LocalLogins};
use crate::quota::{self, UsageLogin};
use crate::rest;
use droppen_base::env_block::{is_env_name, EnvVar, DENIED_ENV_KEYS};
use droppen_base::text::sha256_hex;
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Nullable;
use droppen_sessions::account::LimitClass;

/// Where the one setting in this store that is not a row lives.
///
/// `defaultAccountId` is a single machine-wide scalar — "which login do new
/// sessions follow" — and a scalar is what `kv` is for. It keeps its own row so
/// that changing it does not rewrite an account, which is the same reason the
/// bindings got a table.
pub(super) const SETTINGS_SCOPE: &str = "accounts";
const DEFAULT_KEY: &str = "default-account-id";
/// The same scalar for the other CLI. A second key rather than a second column
/// on one row: "which login do new codex threads follow" is its own question,
/// and answering it must not rewrite the claude answer beside it.
const DEFAULT_CODEX_KEY: &str = "default-codex-account-id";
/// The same scalar for Antigravity (`agy`).
const DEFAULT_AGY_KEY: &str = "default-agy-account-id";

impl AccountProvider {
    /// What this provider's default account is filed under in `kv`.
    pub(super) fn default_key(self) -> &'static str {
        match self {
            AccountProvider::Claude => DEFAULT_KEY,
            AccountProvider::Codex => DEFAULT_CODEX_KEY,
            AccountProvider::Agy => DEFAULT_AGY_KEY,
        }
    }
}

/// A missing `kind` or `provider` is a row from before the field existed, and
/// reads as what that build could only have meant: a Claude OAuth token. A
/// field that is *present and unrecognised* is the opposite case and must not
/// take the same fallback — a row this build cannot read would otherwise be
/// handed to a spawn as an OAuth token it is not, which bills the wrong login
/// or 401s under a label that says everything is fine. It is dropped, loudly,
/// exactly as a row with no usable secret is.
pub(super) fn sanitize_account(raw: &serde_json::Value, now: &str) -> Option<StoredAccount> {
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
        Some("local") => (AccountKind::Local, Vec::new()),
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
        AccountKind::NativeLogin | AccountKind::Local => String::new(),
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
        AccountKind::Local => sha256_hex(&format!("local:{}", provider.label())),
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
    /// The accounts and per-provider defaults, read from `accounts` and `kv`.
    pub(super) fn snapshot(&self) -> AccountsSnapshot {
        let now = now_iso();
        self.db.read(|conn| load_snapshot(conn, &now)).unwrap_or_else(|error| {
            tracing::error!(database = %self.db.path().display(), %error, "cannot read the accounts out of the state database");
            AccountsSnapshot::default()
        })
    }

    /// Fill in each account's active rests.
    fn with_rests(&self, mut accounts: Vec<Account>) -> Vec<Account> {
        if accounts.is_empty() {
            return accounts;
        }
        let mut rests = self.limit_log().active_rests(rest::now_ms());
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

    /// The stored `kind == Local` account id for `provider`, if one has been added.
    pub async fn local_account_id(&self, provider: AccountProvider) -> Option<String> {
        self.snapshot()
            .accounts
            .into_iter()
            .find(|account| account.provider == provider && account.kind == AccountKind::Local)
            .map(|account| account.id)
    }

    /// Whether the provider's default account currently points at its `Local` account.
    pub fn local_is_default(&self, provider: AccountProvider) -> bool {
        let snapshot = self.snapshot();
        let default_id = match provider {
            AccountProvider::Claude => snapshot.default_account_id.as_deref(),
            AccountProvider::Codex => snapshot.default_codex_account_id.as_deref(),
            AccountProvider::Agy => snapshot.default_agy_account_id.as_deref(),
        };
        let Some(default_id) = default_id else {
            return false;
        };
        snapshot
            .accounts
            .iter()
            .any(|account| account.provider == provider && account.kind == AccountKind::Local && account.id == default_id)
    }

    /// The whole list plus all CLI defaults, as `GET /api/accounts` returns it.
    pub async fn account_list(&self) -> AccountList {
        let file = self.snapshot();
        let local = self.local_logins_from(&file);
        AccountList {
            default_account_id: Nullable(file.default_account_id.clone()),
            accounts: self.with_rests(file.accounts.iter().map(StoredAccount::to_public).collect()),
            default_codex_account_id: Nullable(file.default_codex_account_id.clone()),
            default_agy_account_id: Nullable(file.default_agy_account_id.clone()),
            local,
        }
    }

    /// Transitional mirror of each CLI's local login, derived from its stored
    /// [`AccountKind::Local`] row (if present). Small reads, no spawn.
    pub fn local_logins(&self) -> LocalLogins {
        self.local_logins_from(&self.snapshot())
    }

    fn local_logins_from(&self, snapshot: &AccountsSnapshot) -> LocalLogins {
        let now = rest::now_ms();
        let log = self.limit_log();
        let mut rests = log.active_rests(now);
        let build = |provider: AccountProvider, default_id: Option<&str>, rests: &mut std::collections::BTreeMap<String, Vec<rest::AccountRest>>| {
            let Some(account) = snapshot
                .accounts
                .iter()
                .find(|a| a.provider == provider && a.kind == AccountKind::Local)
            else {
                return LocalLogin::default();
            };
            let reading = if provider == AccountProvider::Codex {
                quota::readings::SharedReading::default()
            } else {
                UsageLogin::Account(account.id.clone())
                    .reading_file(&self.paths)
                    .map(|path| quota::readings::load(&path))
                    .unwrap_or_default()
            };
            let refused_at = log.active_observed_ms(&account.id, LimitClass::Auth, now);
            LocalLogin {
                state: self.logins.of(provider).local_state(refused_at, &reading),
                rest: rests.remove(&account.id).unwrap_or_default(),
                is_default: default_id == Some(account.id.as_str()),
            }
        };
        LocalLogins {
            claude: build(AccountProvider::Claude, snapshot.default_account_id.as_deref(), &mut rests),
            codex: build(AccountProvider::Codex, snapshot.default_codex_account_id.as_deref(), &mut rests),
            agy: build(AccountProvider::Agy, snapshot.default_agy_account_id.as_deref(), &mut rests),
        }
    }

    /// One row, as the store understands it, or nothing.
    ///
    /// A row whose payload will not survive [`sanitize_account`] is *not* an
    /// account with some fields missing; it is not an account. That is the same
    /// judgement the file's reader made, and it matters most for `secret`:
    /// keeping the row and treating an unreadable credential as an absent one
    /// would hand a spawn no token and let it fall through to whatever login the
    /// machine has lying about, under a label that says otherwise.
    pub(super) fn stored(&self, id: &str) -> Option<StoredAccount> {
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
    fn prepare_credential(&self, id: &str, provider: AccountProvider, credential: Credential) -> Result<(String, Vec<EnvVar>, String), AccountError> {
        let kind = credential.kind();
        let (secret, env) = match credential {
            Credential::Oauth(secret) => (normalize_secret(&secret)?, Vec::new()),
            Credential::Env(env) => (String::new(), env),
            Credential::NativeLogin | Credential::Local => (String::new(), Vec::new()),
        };
        // Proved to be spawnable before it is stored: a codex block with no key
        // variable in it is a row nothing could ever start.
        self.logins.of(provider).spawn_launch(&self.paths, id, kind, &secret, &env)?;
        let hash = match kind {
            AccountKind::OauthToken => sha256_hex(&secret),
            AccountKind::Env => block_sha256(&env),
            AccountKind::NativeLogin => sha256_hex(&format!("native_login:{id}")),
            AccountKind::Local => sha256_hex(&format!("local:{}", provider.label())),
        };
        Ok((secret, env, hash))
    }

    /// [`AccountsStore::create`], putting the account in or out of the rotation
    /// pool when `rotation` says; `None` leaves it at [`super::default_rotation`].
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
            // Local-login accounts read quota against the machine's own CLI
            // login out of the box; OAuth and native-login accounts turn this
            // on once their interactive verify step confirms a live login.
            usage_enabled: kind == AccountKind::Local,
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
                if let Some(clash) = load_accounts(tx, &now)?.into_iter().find(|a| {
                    a.provider == provider
                        && (a.secret_sha256 == hash || (kind == AccountKind::Local && a.kind == AccountKind::Local))
                }) {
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
                            AccountKind::NativeLogin => {
                                "this is a native-login account: sign in through its login wizard instead of pasting a credential".to_string()
                            }
                            AccountKind::Local => {
                                "this is a local-login account: sign in through the CLI in a terminal instead of pasting a credential".to_string()
                            }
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

    /// Point new sessions of one CLI at a specific stored account (including a
    /// [`AccountKind::Local`] account), or clear the default with `None` so new
    /// sessions choose automatically from the pool.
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
                    droppen_instance::db::kv_remove_in(tx, SETTINGS_SCOPE, key)?;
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

    /// Clear one CLI's default account so new sessions choose automatically
    /// from its pool ([`crate::rotation::start_choice`]).
    pub async fn clear_default(&self, provider: AccountProvider) -> Result<(), AccountError> {
        self.db
            .write(|tx| droppen_instance::db::kv_remove_in(tx, SETTINGS_SCOPE, provider.default_key()))
            .map_err(store_db)?;
        Ok(())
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
pub(super) fn load_accounts(conn: &Connection, now: &str) -> rusqlite::Result<Vec<StoredAccount>> {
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
pub(super) fn payload_of(account: &StoredAccount) -> String {
    serde_json::to_string(account).unwrap_or_default()
}

pub(super) fn store_db(error: rusqlite::Error) -> AccountError {
    AccountError::Io(error.to_string())
}

pub(super) fn now_iso() -> String {
    iso8601(std::time::SystemTime::now())
}
