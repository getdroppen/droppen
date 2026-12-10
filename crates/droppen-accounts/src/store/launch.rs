//! Session-to-account bindings, spawn launch material, credential/env accessors, and secret redaction.

use std::collections::BTreeMap;

use rusqlite::OptionalExtension;

use super::model::{
    AccountError, AccountKind, AccountLaunch, AccountProvider, StoredAccount, AUTO_COMPACT_WINDOW_RANGE, CLAUDE_AUTO_COMPACT_WINDOW_ENV,
    CLAUDE_MAX_CONTEXT_TOKENS_ENV,
};
use super::persistence::{load_accounts, now_iso, store_db};
use super::AccountsStore;
use crate::login::Logins;
use droppen_base::env_block::EnvVar;
use droppen_instance::paths::Paths;
use droppen_sessions::account::AccountRef;

impl StoredAccount {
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

impl AccountsStore {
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
    /// Everything the API lists goes through [`super::Account`], which has no field
    /// for it. The one other caller that reads the block itself is
    /// [`Self::env_block`], which hands it back to the person editing it.
    pub async fn account_env(&self, id: &str) -> Result<AccountLaunch, AccountError> {
        self.stored(id)
            .ok_or_else(|| AccountError::NotFound(id.to_string()))?
            .launch(&self.logins, &self.paths)
    }

    /// An env account's whole block, as the text it was typed as.
    ///
    /// The account list names only the variables ([`super::Account::env_keys`]); this
    /// is how the settings page opens its editor on what is stored instead of
    /// on an empty box. It is deliberately a route of its own rather than a
    /// field on [`super::Account`]: reading a credential back is an act, and only the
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
