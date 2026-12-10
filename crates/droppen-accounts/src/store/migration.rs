//! One-time, idempotent migration flattening legacy local logins into regular
//! [`AccountKind::Local`] rows.
//!
//! Split deliberately across the two databases:
//!
//! * **Machine-wide (`config_db`, flag `accounts/local-flattened-v1`)**: creates
//!   at most one [`AccountKind::Local`] account per provider **only when
//!   positive evidence exists** (explicit `"local"` default, on-disk CLI
//!   credentials, a valid legacy quota reading, or historical sessions — never
//!   from a bare 0-account state), rewrites legacy `"local"` default keys to
//!   the created UUID, respects `NotLoggedIn` when another pool account is
//!   usable, and copies Claude/AGY legacy reading files into
//!   `<data>/accounts/<id>/usage.json` (never for Codex).
//! * **Per-instance (`instance_db`, flag `accounts/local-rests-flattened-v1`)**:
//!   migrates any `local:claude` / `local:codex` / `local:agy` rows in
//!   `account_rest` to the corresponding `Local` account UUID so every sibling
//!   instance on the machine migrates its own rests independently.

use std::path::Path;

use rusqlite::OptionalExtension;

use super::model::{
    account_dir_in, default_rotation, new_uuid, AccountKind, AccountProvider, StoredAccount,
};
use super::persistence::{load_accounts, now_iso, payload_of, SETTINGS_SCOPE};
use super::AccountsStore;
use crate::local_login::LocalLoginState;
use crate::login::Logins;
use crate::quota::readings::{self, UsageLogin};
use crate::rest::{self, LimitLog, LOCAL_AGY, LOCAL_CLAUDE, LOCAL_CODEX};
use droppen_base::text::sha256_hex;
use droppen_instance::db::{self, Db};
use droppen_instance::paths::{ClaudeRoot, Paths};
use droppen_sessions::account::LimitClass;

const CONFIG_MIGRATION_KEY: &str = "local-flattened-v1";
const INSTANCE_MIGRATION_KEY: &str = "local-rests-flattened-v1";
const LEGACY_LOCAL_DEFAULT: &str = "local";
const DEFAULT_LOCAL_LABEL: &str = "Local login";

const ALL_PROVIDERS: [AccountProvider; 3] = [
    AccountProvider::Claude,
    AccountProvider::Codex,
    AccountProvider::Agy,
];

fn legacy_rest_sentinel(provider: AccountProvider) -> &'static str {
    match provider {
        AccountProvider::Claude => LOCAL_CLAUDE,
        AccountProvider::Codex => LOCAL_CODEX,
        AccountProvider::Agy => LOCAL_AGY,
    }
}

fn legacy_reading_login(provider: AccountProvider) -> Option<UsageLogin> {
    match provider {
        AccountProvider::Claude => Some(UsageLogin::Local),
        AccountProvider::Agy => Some(UsageLogin::AgyLocal),
        AccountProvider::Codex => None,
    }
}

fn has_claude_local_credentials(paths: &Paths) -> bool {
    if paths.claude_root(ClaudeRoot::Local).join(".credentials.json").is_file() {
        return true;
    }
    let claude_json = paths.home.join(".claude.json");
    if let Ok(raw) = std::fs::read_to_string(claude_json) {
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&raw) {
            if map.get("oauthAccount").is_some_and(|v| v.is_object()) {
                return true;
            }
        }
    }
    false
}

fn has_codex_local_credentials(paths: &Paths) -> bool {
    let codex_home = paths
        .codex_sessions()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| paths.home.join(".codex"));
    codex_home.join("auth.json").is_file()
}

fn has_agy_local_credentials(paths: &Paths) -> bool {
    let gemini = paths.home.join(".gemini");
    [
        gemini.join("antigravity-cli").join("antigravity-oauth-token"),
        gemini.join("antigravity").join("antigravity_state.pbtxt"),
        gemini.join("oauth_creds.json"),
        gemini.join("google_accounts.json"),
    ]
    .iter()
    .any(|path| path.is_file())
}

fn dir_has_entry(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .ok()
        .and_then(|mut entries| entries.next())
        .is_some()
}

fn dir_has_jsonl_nested(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            return true;
        }
        if path.is_dir() && dir_has_jsonl_flat(&path) {
            return true;
        }
    }
    false
}

fn dir_has_jsonl_flat(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
}

fn has_owned_sessions(instance_db: &Db, source: &str) -> bool {
    instance_db
        .read(|conn| {
            conn.query_row(
                "SELECT 1 FROM owned_sessions WHERE source = ?1 LIMIT 1",
                (source,),
                |row| row.get::<_, i64>(0),
            )
            .optional()
        })
        .ok()
        .flatten()
        .is_some()
}

fn has_non_auth_local_rest(instance_db: &Db, sentinel: &str, now_ms: i64) -> bool {
    instance_db
        .read(|conn| {
            conn.query_row(
                "SELECT 1 FROM account_rest
                  WHERE account_id = ?1 AND class != 'auth' AND (until_ms IS NULL OR until_ms > ?2)
                  LIMIT 1",
                (sentinel, now_ms),
                |row| row.get::<_, i64>(0),
            )
            .optional()
        })
        .ok()
        .flatten()
        .is_some()
}

fn has_positive_evidence(paths: &Paths, instance_db: &Db, provider: AccountProvider, raw_default: Option<&str>, now_ms: i64) -> bool {
    if raw_default == Some(LEGACY_LOCAL_DEFAULT) {
        return true;
    }
    let has_creds = match provider {
        AccountProvider::Claude => has_claude_local_credentials(paths),
        AccountProvider::Codex => has_codex_local_credentials(paths),
        AccountProvider::Agy => has_agy_local_credentials(paths),
    };
    if has_creds {
        return true;
    }
    if let Some(login) = legacy_reading_login(provider) {
        if let Some(file) = login.reading_file(paths) {
            if file.is_file() && !readings::load(&file).windows.is_empty() {
                return true;
            }
        }
    }
    let has_sessions = match provider {
        AccountProvider::Claude => {
            dir_has_jsonl_nested(&paths.claude_root(ClaudeRoot::Local).join("projects"))
                || has_owned_sessions(instance_db, "claude")
        }
        AccountProvider::Codex => {
            dir_has_entry(&paths.codex_sessions()) || has_owned_sessions(instance_db, "codex")
        }
        AccountProvider::Agy => {
            dir_has_jsonl_flat(&paths.instance_dir().join("agy-sessions"))
                || has_owned_sessions(instance_db, "agy")
        }
    };
    if has_sessions {
        return true;
    }
    has_non_auth_local_rest(instance_db, legacy_rest_sentinel(provider), now_ms)
}

fn is_local_signed_out(paths: &Paths, limit_log: &LimitLog, logins: &Logins, provider: AccountProvider, now_ms: i64) -> bool {
    let sentinel = legacy_rest_sentinel(provider);
    let refused_at = limit_log.active_observed_ms(sentinel, LimitClass::Auth, now_ms);
    let reading = legacy_reading_login(provider)
        .and_then(|login| login.reading_file(paths))
        .map(|path| readings::load(&path))
        .unwrap_or_default();
    reading.is_unhealed_not_logged_in()
        || logins.of(provider).local_state(refused_at, &reading) == LocalLoginState::SignedOut
}

fn has_usable_pool_account(accounts: &[StoredAccount], limit_log: &LimitLog, provider: AccountProvider, now_ms: i64) -> bool {
    let rests = limit_log.active_rests(now_ms);
    accounts.iter().any(|account| {
        account.provider == provider
            && account.kind != AccountKind::Local
            && account.in_pool()
            && !rests
                .get(&account.id)
                .is_some_and(|list| list.iter().any(|r| r.class == LimitClass::Auth))
    })
}

/// Copy a legacy `local-usage.json` or `local-agy-usage.json` reading file into
/// `<data>/accounts/<id>/usage.json`. Never called for Codex.
fn copy_legacy_reading(paths: &Paths, provider: AccountProvider, account_id: &str) {
    let Some(legacy_login) = legacy_reading_login(provider) else {
        return;
    };
    let Some(src) = legacy_login.reading_file(paths) else {
        return;
    };
    if !src.is_file() {
        return;
    }
    let Ok(dest_dir) = account_dir_in(paths, account_id) else {
        return;
    };
    let dest = dest_dir.join("usage.json");
    if dest.exists() {
        return;
    }
    if let Err(error) = std::fs::create_dir_all(&dest_dir).and_then(|()| std::fs::copy(&src, &dest).map(|_| ())) {
        tracing::warn!(
            provider = provider.label(),
            src = %src.display(),
            dest = %dest.display(),
            %error,
            "cannot copy legacy local quota reading into flattened local account directory"
        );
    }
}

impl AccountsStore {
    /// Run the machine-wide `config_db` flattening migration and the
    /// per-instance `instance_db` rest-key migration. Both are idempotent and
    /// fail-soft on unwritable paths (such as synthetic test paths).
    pub(super) fn migrate_flattened_local(&self) {
        self.migrate_config_local_accounts();
        self.migrate_instance_local_rests();
    }

    fn migrate_config_local_accounts(&self) {
        if self.db.kv_get(SETTINGS_SCOPE, CONFIG_MIGRATION_KEY).as_deref() == Some("1") {
            return;
        }
        let instance_db = db::at(self.paths.instance_db());
        let limit_log = LimitLog::new(instance_db.clone());
        let now_ms = rest::now_ms();
        let mut readings_to_copy: Vec<(AccountProvider, String)> = Vec::new();

        let result = self.db.write(|tx| {
            let already: Option<String> = tx
                .query_row(
                    "SELECT value FROM kv WHERE scope = ?1 AND key = ?2",
                    (SETTINGS_SCOPE, CONFIG_MIGRATION_KEY),
                    |row| row.get(0),
                )
                .optional()?;
            if already.as_deref() == Some("1") {
                return Ok(());
            }

            let now = now_iso();
            let accounts = load_accounts(tx, &now)?;

            for provider in ALL_PROVIDERS {
                let default_key = provider.default_key();
                let raw_default: Option<String> = tx
                    .query_row(
                        "SELECT value FROM kv WHERE scope = ?1 AND key = ?2",
                        (SETTINGS_SCOPE, default_key),
                        |row| row.get(0),
                    )
                    .optional()?;

                if let Some(existing_local) = accounts
                    .iter()
                    .find(|a| a.provider == provider && a.kind == AccountKind::Local)
                {
                    if raw_default.as_deref() == Some(LEGACY_LOCAL_DEFAULT) {
                        db::kv_set_in(tx, SETTINGS_SCOPE, default_key, &existing_local.id)?;
                    }
                    continue;
                }

                if !has_positive_evidence(&self.paths, &instance_db, provider, raw_default.as_deref(), now_ms) {
                    continue;
                }

                let existing_named_default = raw_default.as_deref().and_then(|id| {
                    accounts
                        .iter()
                        .find(|a| a.id == id && a.provider == provider)
                        .map(|a| a.id.as_str())
                });
                let pinned_local = raw_default.as_deref() == Some(LEGACY_LOCAL_DEFAULT);
                let rotation = if pinned_local || existing_named_default.is_some() {
                    Some(false)
                } else {
                    Some(default_rotation(provider, AccountKind::Local))
                };

                let id = new_uuid();
                let account = StoredAccount {
                    id: id.clone(),
                    label: DEFAULT_LOCAL_LABEL.to_string(),
                    kind: AccountKind::Local,
                    secret: String::new(),
                    secret_sha256: sha256_hex(&format!("local:{}", provider.label())),
                    usage_enabled: true,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                    email: None,
                    provider,
                    env: Vec::new(),
                    rotation,
                    auto_compact_window: None,
                };
                tx.execute(
                    "INSERT INTO accounts (id, payload) VALUES (?1, ?2)",
                    (&account.id, payload_of(&account)),
                )?;

                if pinned_local {
                    db::kv_set_in(tx, SETTINGS_SCOPE, default_key, &id)?;
                } else if existing_named_default.is_none() {
                    let signed_out = is_local_signed_out(&self.paths, &limit_log, &self.logins, provider, now_ms);
                    let other_usable = has_usable_pool_account(&accounts, &limit_log, provider, now_ms);
                    if !signed_out {
                        db::kv_set_in(tx, SETTINGS_SCOPE, default_key, &id)?;
                    } else if !other_usable {
                        // Local is signed out and no other pool account exists;
                        // leave default unset so auto-rotate picks any account
                        // added later without sticking to a broken local login.
                    }
                }

                if provider != AccountProvider::Codex {
                    readings_to_copy.push((provider, id));
                }
            }

            db::kv_set_in(tx, SETTINGS_SCOPE, CONFIG_MIGRATION_KEY, "1")
        });

        match result {
            Ok(()) => {
                for (provider, id) in readings_to_copy {
                    copy_legacy_reading(&self.paths, provider, &id);
                }
            }
            Err(error) => {
                tracing::debug!(database = %self.db.path().display(), %error, "skipping local account flattening migration");
            }
        }
    }

    fn migrate_instance_local_rests(&self) {
        let instance_db = db::at(self.paths.instance_db());
        if instance_db.kv_get(SETTINGS_SCOPE, INSTANCE_MIGRATION_KEY).as_deref() == Some("1") {
            return;
        }
        let snapshot = self.snapshot();
        let mappings: Vec<(&'static str, String)> = ALL_PROVIDERS
            .into_iter()
            .filter_map(|provider| {
                snapshot
                    .accounts
                    .iter()
                    .find(|a| a.provider == provider && a.kind == AccountKind::Local)
                    .map(|a| (legacy_rest_sentinel(provider), a.id.clone()))
            })
            .collect();

        let result = instance_db.write(|tx| {
            let already: Option<String> = tx
                .query_row(
                    "SELECT value FROM kv WHERE scope = ?1 AND key = ?2",
                    (SETTINGS_SCOPE, INSTANCE_MIGRATION_KEY),
                    |row| row.get(0),
                )
                .optional()?;
            if already.as_deref() == Some("1") {
                return Ok(());
            }

            for (sentinel, uuid) in &mappings {
                tx.execute(
                    "INSERT OR IGNORE INTO account_rest
                         (account_id, scope, class, until_ms, reason, session_id, source, observed_ms)
                     SELECT ?2, scope, class, until_ms, reason, session_id, source, observed_ms
                       FROM account_rest
                      WHERE account_id = ?1",
                    (*sentinel, uuid.as_str()),
                )?;
                tx.execute("DELETE FROM account_rest WHERE account_id = ?1", (*sentinel,))?;
            }

            db::kv_set_in(tx, SETTINGS_SCOPE, INSTANCE_MIGRATION_KEY, "1")
        });

        if let Err(error) = result {
            tracing::debug!(database = %instance_db.path().display(), %error, "skipping instance local-rest migration");
        }
    }
}
