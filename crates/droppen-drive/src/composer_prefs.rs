//! Composer model / effort / permission choices, shared across devices.
//!
//! Port of the former TypeScript server's `composer-prefs.ts`. A choice is
//! merged into the source's default (so new sessions inherit the latest pick)
//! and, when a session is named, into that session's entry too. Every
//! existing session's row is kept durably in SQLite until the session is
//! deleted or purged (`droppen_sessions::purge::forget_settled`) or swept by
//! boot orphan pruning once its transcript is gone. The bulk
//! `GET /api/composer-prefs` wire snapshot is trimmed to the newest
//! [`MAX_SESSION_ENTRIES`] rows; per-session lookups read a single row via
//! `GET /api/composer-prefs/{source}/{id}` or [`ComposerPrefsStore::session`].
//!
//! The values are bounded by the same regexes the send routes accept, because
//! they are handed to a CLI as flag values later: a stored `--dangerously-…`
//! would otherwise read as a flag rather than as a model name.
//!
//! # Where it lives
//!
//! In the machine-wide state database ([`droppen_instance::db`]) under [`scope::COMPOSER`],
//! split the way the document was: [`DEFAULTS_KEY`] holds the per-source
//! defaults as one row, and every session gets a row of its own keyed
//! `"<source>/<sessionId>"`. Session rows are separate because there are
//! hundreds of them and each pick touches exactly one — picking a model in two
//! sessions at once can no longer cost one of the picks, which is what rewriting
//! the whole document did. The defaults stay together because there are two of
//! them, claude and codex, and they are the same row the same pick writes.
//!
//! `composer-prefs.json` used to be written in place, so a crash mid-write cost
//! every remembered pick on the machine at once. It was a mirror for one
//! version, so a `.prev` binary that had never heard of this database would
//! still find the picks; the rollback floor has since risen to a build that
//! reads the database. Nothing reads the file any more.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_instance::db::{scope, Db};
use droppen_http::openapi_ext::Optional;
use droppen_instance::paths::Paths;
use droppen_sessions::reference::local_key;
use droppen_provider::models::ModelRule;
use droppen_sessions::Source;
use droppen_base::time::iso8601;

/// Maximum number of per-session entries returned in the bulk
/// `GET /api/composer-prefs` snapshot (newest `updatedAt` first).
///
/// Every existing session's own row is kept durably in SQLite `scope::COMPOSER`
/// while its transcript exists on disk (removed by
/// `droppen_sessions::purge::forget_settled` and by boot orphan pruning once a
/// transcript is gone), so per-session lookups ([`ComposerPrefsStore::session`]
/// and `GET /api/composer-prefs/{source}/{id}`) never lose an active or
/// archived session's `model`, `effort` or `permission` even when more than
/// `MAX_SESSION_ENTRIES` sessions exist on the machine. Only the bulk wire
/// response is trimmed to bound payload size.
pub const MAX_SESSION_ENTRIES: usize = 300;

/// Whether `permission` drops a CLI's guard rails
/// ([`droppen_provider::models::DANGEROUS_PERMISSIONS`]).
///
/// Kept in step with `DANGER_PERMISSIONS` in
/// `web/src/features/sessions/composer-controls.tsx`: the composer draws these
/// in the danger colour and will not adopt one for a session that did not pick
/// it, and a message must not quietly make one a session's stored choice.
pub(crate) fn is_dangerous(permission: &str) -> bool {
    droppen_provider::models::is_dangerous_permission(permission)
}

/// The row the per-source defaults live in.
///
/// It cannot collide with a session's row: every one of those is
/// `format!("{source}/{session_id}")` and therefore contains a `/`, and this
/// does not.
const DEFAULTS_KEY: &str = "defaults";

/// One remembered set of composer choices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ComposerChoice {
    /// Model id, as the CLI's `--model` takes it.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub model: Optional<String>,
    /// Reasoning effort.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub effort: Optional<String>,
    /// `--permission-mode` (claude) or `--sandbox` (codex) value.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub permission: Optional<String>,
    /// When this entry was last written, ISO-8601.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub updated_at: Optional<String>,
}

/// Every remembered choice.
#[derive(Debug, Clone, Default, Serialize, Deserialize, Schematic)]
pub struct ComposerPrefs {
    /// Per-source fallback used for new sessions and sessions without an entry.
    pub defaults: std::collections::HashMap<String, ComposerChoice>,
    /// Keyed `source/sessionId`; the bulk snapshot includes up to
    /// [`MAX_SESSION_ENTRIES`] newest entries. Older existing sessions remain
    /// stored on disk and are fetched per session.
    pub sessions: std::collections::HashMap<String, ComposerChoice>,
}

/// A value that would be unsafe or meaningless to hand a CLI.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct ComposerPrefsError(pub String);

/// The bounds `ComposerChoiceSchema` puts on each field: the send routes' own
/// ([`crate::routes::validate_flags`]), so a choice the composer keeps
/// is one a message can be sent with.
fn validate(rule: ModelRule, choice: &ComposerChoice) -> Result<(), ComposerPrefsError> {
    crate::routes::validate_flags(rule, choice.model.as_deref(), choice.effort.as_deref(), choice.permission.as_deref()).map_err(ComposerPrefsError)
}

/// The composer preferences, over the machine-wide state database.
#[derive(Clone)]
pub struct ComposerPrefsStore {
    paths: Arc<Paths>,
    /// All mutations funnel through this so concurrent writes cannot interleave
    /// their read-modify-write cycles.
    ///
    /// Uses a synchronous mutex because every database call is synchronous
    /// SQLite I/O and no lock is ever held across an `.await`. That also lets
    /// driver callbacks ([`droppen_provider::PermissionPicks`]) persist
    /// synchronously without a fire-and-forget spawn racing the next send.
    write_lock: Arc<Mutex<()>>,
    /// Session keys (`<source>/<id>`) whose transcripts were already probed
    /// for safe permission backfill, avoiding repeated tail reads when a
    /// transcript carries no permission mode.
    permission_backfill_checked: Arc<Mutex<HashSet<String>>>,
}

/// The document shape, which is how the rows are read and written: the two
/// buckets, sorted, so a snapshot of the store is deterministic.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredPrefs {
    defaults: BTreeMap<String, ComposerChoice>,
    sessions: BTreeMap<String, ComposerChoice>,
}

impl StoredPrefs {
    fn to_public(&self) -> ComposerPrefs {
        let mut sessions = self.sessions.clone();
        evict_oldest(&mut sessions);
        ComposerPrefs {
            defaults: self.defaults.clone().into_iter().collect(),
            sessions: sessions.into_iter().collect(),
        }
    }
}

/// One choice out of arbitrary JSON, keeping only string-valued fields.
///
/// The single tolerant reader this module has: every row is parsed through it,
/// and it is the reason a hand-edited value costs its own field rather than the
/// store.
fn choice_from_value(raw: &serde_json::Value) -> Option<ComposerChoice> {
    let value = raw.as_object()?;
    let string = |name: &str| value.get(name).and_then(|v| v.as_str()).map(str::to_owned);
    Some(ComposerChoice {
        model: Optional(string("model")),
        effort: Optional(string("effort")),
        permission: Optional(string("permission")),
        updated_at: Optional(string("updatedAt")),
    })
}

/// A whole bucket of choices — the defaults row, as it was one of the file's
/// two maps.
fn choices_from_value(raw: &serde_json::Value) -> BTreeMap<String, ComposerChoice> {
    let Some(entries) = raw.as_object() else {
        return BTreeMap::new();
    };
    entries
        .iter()
        .filter_map(|(key, value)| Some((key.clone(), choice_from_value(value)?)))
        .collect()
}

/// Merge `patch` over `base`, field by field, as the TypeScript spread does.
fn merge(base: Option<&ComposerChoice>, patch: &ComposerChoice, stamp: &str) -> ComposerChoice {
    let base = base.cloned().unwrap_or_default();
    ComposerChoice {
        model: Optional(patch.model.0.clone().or(base.model.0)),
        effort: Optional(patch.effort.0.clone().or(base.effort.0)),
        permission: Optional(patch.permission.0.clone().or(base.permission.0)),
        updated_at: Optional(Some(stamp.to_string())),
    }
}

impl ComposerPrefsStore {
    /// A store rooted at the given path set.
    pub fn new(paths: Arc<Paths>) -> Self {
        Self {
            paths,
            write_lock: Arc::new(Mutex::new(())),
            permission_backfill_checked: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// The machine-wide database the picks live in.
    fn db(&self) -> Arc<Db> {
        droppen_instance::db::at(self.paths.config_db())
    }

    fn read_stored(&self) -> StoredPrefs {
        let mut prefs = StoredPrefs::default();
        for (key, encoded) in self.db().kv_scope(scope::COMPOSER) {
            // A row that will not parse is skipped, not fatal — one row at a
            // time, so a hand edit costs its own pick.
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&encoded) else {
                continue;
            };
            if key == DEFAULTS_KEY {
                prefs.defaults = choices_from_value(&value);
            } else if let Some(choice) = choice_from_value(&value) {
                prefs.sessions.insert(key, choice);
            }
        }
        prefs
    }

    /// Every remembered choice, as `GET /api/composer-prefs` returns it.
    pub async fn read(&self) -> ComposerPrefs {
        self.read_stored().to_public()
    }

    /// One session's remembered choice, read as its one row rather than with
    /// every other: for a reader that asks on every look at a session.
    pub fn session(&self, source: Source, session_id: &str) -> Option<ComposerChoice> {
        let encoded = self.db().kv_get(scope::COMPOSER, &local_key(source, session_id))?;
        choice_from_value(&serde_json::from_str(&encoded).ok()?)
    }

    /// Merge a choice into the source default and, when named, the session entry.
    ///
    /// The validation happens before anything is opened or written, so a value
    /// that could read as a flag leaves no trace at all — not a row, not a file,
    /// not a database where there was none.
    ///
    /// Turbo is never a default: the default keeps the permission it had. Turbo
    /// is offered on every ACP agent and the `acp` default is shared by all of
    /// them, so a Turbo default would start every agent's next session in it.
    /// Picked in a session it is that session's; picked on the new-session
    /// screen it is the session that screen starts
    /// ([`Self::record_start_permission`]), and nobody else's.
    pub async fn update(&self, source: Source, rule: ModelRule, session_id: Option<&str>, patch: &ComposerChoice) -> Result<ComposerPrefs, ComposerPrefsError> {
        validate(rule, patch)?;
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let db = self.db();
        let mut prefs = self.read_stored();
        let stamp = iso8601(std::time::SystemTime::now());

        let for_default = ComposerChoice {
            permission: Optional(patch.permission.0.clone().filter(|permission| permission != droppen_provider::models::TURBO_PERMISSION)),
            ..patch.clone()
        };
        let merged = merge(prefs.defaults.get(source.as_str()), &for_default, &stamp);
        prefs.defaults.insert(source.as_str().to_string(), merged);
        write_row(&db, DEFAULTS_KEY, &prefs.defaults);

        if let Some(session_id) = session_id {
            // Server-free: which model and effort a person picked for a session
            // is theirs, not one server's, and these rows are already set on
            // both servers sharing this machine's state database.
            // Rows survive while the session exists (deleted on purge or boot
            // orphan pruning); only the bulk `to_public()` snapshot is trimmed
            // to `MAX_SESSION_ENTRIES`.
            let key = local_key(source, session_id);
            let merged = merge(prefs.sessions.get(&key), patch, &stamp);
            write_row(&db, &key, &merged);
            prefs.sessions.insert(key, merged);
        }

        Ok(prefs.to_public())
    }

    /// Fill a session's missing permission from a message that was just sent.
    ///
    /// This is not a pick: the request may carry a value inherited from an
    /// older client's source default or from a stale cache, so it must not be
    /// able to change a session's stored choice. A row that already names a
    /// permission — an explicit pick or the mode the session started with — is
    /// left alone, and a dangerous mode is never stored this way at all. Only
    /// [`Self::update`] (an explicit pick in that session) may change a
    /// permission or store a dangerous one; [`Self::record_start_choice`]
    /// stores the explicit choice a new session was started with.
    ///
    /// The default row is deliberately untouched — this records a run, it is
    /// not a pick, and a message must not change what the next brand-new
    /// session starts from. A row created here has no earlier pick of its own,
    /// so it is stamped with the moment it first appears.
    pub async fn pin_permission(&self, source: Source, rule: ModelRule, session_id: &str, permission: &str) -> Result<(), ComposerPrefsError> {
        self.pin_sent_choice(source, rule, session_id, None, None, Some(permission)).await
    }

    /// Record the model, effort and (safe, missing) permission a message just
    /// ran under so a subsequent cold `--resume` reproduces the exact settings.
    ///
    /// Preserves all `#563` permission guarantees:
    /// * a dangerous permission carried by a send is ignored (never stored);
    /// * an existing permission on the session is never overwritten;
    /// * `model` and `effort` explicitly carried on the send update the session's
    ///   remembered values because the CLI actually ran under them;
    /// * the source `defaults` row is never touched, and an existing row's
    ///   `updatedAt` pick timestamp is preserved.
    pub async fn pin_sent_choice(
        &self,
        source: Source,
        rule: ModelRule,
        session_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
        permission: Option<&str>,
    ) -> Result<(), ComposerPrefsError> {
        let raw_patch = ComposerChoice {
            model: Optional(model.map(str::to_owned)),
            effort: Optional(effort.map(str::to_owned)),
            permission: Optional(permission.map(str::to_owned)),
            ..Default::default()
        };
        if raw_patch.model.0.is_none() && raw_patch.effort.0.is_none() && raw_patch.permission.0.is_none() {
            return Ok(());
        }
        validate(rule, &raw_patch)?;
        // A dangerous mode this session did not pick may be the very escalation
        // #563 caused; it never becomes the session's choice via a send.
        let safe_permission = raw_patch.permission.0.filter(|p| !is_dangerous(p));
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let existing = self.session(source, session_id);
        let next_permission = existing
            .as_ref()
            .and_then(|c| c.permission.0.clone())
            .or(safe_permission);
        let next_model = raw_patch
            .model
            .0
            .or_else(|| existing.as_ref().and_then(|c| c.model.0.clone()));
        let next_effort = raw_patch
            .effort
            .0
            .or_else(|| existing.as_ref().and_then(|c| c.effort.0.clone()));
        if next_model.is_none() && next_effort.is_none() && next_permission.is_none() {
            return Ok(());
        }
        let stamp = existing
            .as_ref()
            .and_then(|c| c.updated_at.0.clone())
            .unwrap_or_else(|| iso8601(std::time::SystemTime::now()));
        let merged = ComposerChoice {
            model: Optional(next_model),
            effort: Optional(next_effort),
            permission: Optional(next_permission),
            updated_at: Optional(Some(stamp)),
        };
        if existing.as_ref() == Some(&merged) {
            return Ok(());
        }
        write_row(&self.db(), &local_key(source, session_id), &merged);
        Ok(())
    }

    /// Record the permission a new session was explicitly started with.
    pub async fn record_start_permission(&self, source: Source, rule: ModelRule, session_id: &str, permission: &str) -> Result<(), ComposerPrefsError> {
        self.record_start_choice(source, rule, session_id, None, None, Some(permission)).await
    }

    /// Record the model, effort and permission a new session was explicitly
    /// started with (UI New Session, MCP `start_session`, or scheduled task).
    ///
    /// Every field is filled only when the session does not already hold one
    /// (so a driver's [`Self::fall_back_permission`] that raced ahead of this
    /// write is preserved). Because a start's permission is an explicit choice,
    /// dangerous modes are stored as such. The source `defaults` row is never
    /// modified.
    pub async fn record_start_choice(
        &self,
        source: Source,
        rule: ModelRule,
        session_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
        permission: Option<&str>,
    ) -> Result<(), ComposerPrefsError> {
        let patch = ComposerChoice {
            model: Optional(model.map(str::to_owned)),
            effort: Optional(effort.map(str::to_owned)),
            permission: Optional(permission.map(str::to_owned)),
            ..Default::default()
        };
        if patch.model.0.is_none() && patch.effort.0.is_none() && patch.permission.0.is_none() {
            return Ok(());
        }
        validate(rule, &patch)?;
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let existing = self.session(source, session_id);
        let next_model = existing
            .as_ref()
            .and_then(|c| c.model.0.clone())
            .or(patch.model.0);
        let next_effort = existing
            .as_ref()
            .and_then(|c| c.effort.0.clone())
            .or(patch.effort.0);
        let next_permission = existing
            .as_ref()
            .and_then(|c| c.permission.0.clone())
            .or(patch.permission.0);
        let stamp = existing
            .as_ref()
            .and_then(|c| c.updated_at.0.clone())
            .unwrap_or_else(|| iso8601(std::time::SystemTime::now()));
        let merged = ComposerChoice {
            model: Optional(next_model),
            effort: Optional(next_effort),
            permission: Optional(next_permission),
            updated_at: Optional(Some(stamp)),
        };
        if existing.as_ref() == Some(&merged) {
            return Ok(());
        }
        write_row(&self.db(), &local_key(source, session_id), &merged);
        Ok(())
    }

    /// Put a session's stored permission back to the mode it runs in: its
    /// picked mode could not be run (an ACP session whose Turbo would not
    /// start, [`droppen_provider::PermissionPicks`]). The row's other fields and
    /// pick time are kept, and no default is touched.
    pub async fn fall_back_permission(&self, source: Source, session_id: &str, permission: &str) -> Result<(), ComposerPrefsError> {
        self.fall_back_permission_sync(source, session_id, permission)
    }

    /// Synchronous implementation of [`Self::fall_back_permission`].
    pub fn fall_back_permission_sync(&self, source: Source, session_id: &str, permission: &str) -> Result<(), ComposerPrefsError> {
        let patch = ComposerChoice {
            permission: Optional(Some(permission.to_string())),
            ..Default::default()
        };
        validate(ModelRule::NAMED, &patch)?;
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let existing = self.session(source, session_id);
        self.write_permission(&local_key(source, session_id), existing, &patch);
        Ok(())
    }

    /// Clear any **dangerous** stored permission pick (`bypassPermissions`,
    /// `full-access`, `danger-full-access`, `bypass-all`, `yolo`, `turbo`) for
    /// session `session_id` of `source`, while preserving `model`, `effort`,
    /// `updatedAt`, and any **safe** permission pick (`plan`, `auto`,
    /// `read-only`, `accept-edits`, `default`, etc.). Never touches source
    /// defaults.
    ///
    /// Also marks transcript permission backfill as checked when a dangerous
    /// permission is cleared so unarchiving and sending a follow-up message
    /// never re-adopts a pre-archive dangerous permission from the transcript.
    pub fn clear_permission_sync(&self, source: Source, session_id: &str) {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let key = local_key(source, session_id);
        let Some(mut existing) = self.session(source, session_id) else {
            return;
        };
        let Some(perm) = existing.permission.0.as_deref() else {
            return;
        };
        if !is_dangerous(perm) {
            return;
        }
        self.mark_permission_backfill_checked(key.clone());
        existing.permission = Optional(None);
        if existing.model.0.is_none() && existing.effort.0.is_none() {
            let _ = self.db().write(|tx| {
                tx.execute(
                    "DELETE FROM kv WHERE scope = ?1 AND key = ?2",
                    (scope::COMPOSER, &key),
                )?;
                Ok(())
            });
        } else {
            write_row(&self.db(), &key, &existing);
        }
    }

    /// Update a session's stored model after a CLI-confirmed in-session switch
    /// (such as Claude Code's `/model` command), preserving effort, permission
    /// and pick timestamp without touching source defaults.
    pub async fn record_switched_model(&self, source: Source, session_id: &str, model: &str) -> Result<(), ComposerPrefsError> {
        self.record_switched_model_sync(source, session_id, model)
    }

    /// Synchronous implementation of [`Self::record_switched_model`], avoiding
    /// a fire-and-forget spawn racing the next send or process exit.
    pub fn record_switched_model_sync(&self, source: Source, session_id: &str, model: &str) -> Result<(), ComposerPrefsError> {
        let patch = ComposerChoice {
            model: Optional(Some(model.to_string())),
            ..Default::default()
        };
        validate(ModelRule::NAMED, &patch)?;
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let existing = self.session(source, session_id);
        let stamp = existing
            .as_ref()
            .and_then(|c| c.updated_at.0.clone())
            .unwrap_or_else(|| iso8601(std::time::SystemTime::now()));
        let merged = merge(existing.as_ref(), &patch, &stamp);
        if existing.as_ref() == Some(&merged) {
            return Ok(());
        }
        write_row(&self.db(), &local_key(source, session_id), &merged);
        Ok(())
    }

    /// Fill any missing `model`, `effort` or safe `permission` fields on a
    /// session's stored choice from live runtime state (such as a pre-upgrade
    /// resident's `Fingerprint`) or from its transcript.
    ///
    /// Strictly additive and tolerant per field:
    /// * existing stored fields are never overwritten;
    /// * dangerous permissions are always ignored (`#563`);
    /// * invalid values (such as Claude's `"<synthetic>"` placeholder) are
    ///   silently ignored per field without discarding other valid fields;
    /// * source defaults are never touched, and an existing `updatedAt`
    ///   timestamp is preserved.
    pub fn backfill_missing_sync(
        &self,
        source: Source,
        rule: ModelRule,
        session_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
        permission: Option<&str>,
    ) -> ComposerChoice {
        let valid_model = model
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .filter(|v| crate::routes::validate_flags(rule, Some(v), None, None).is_ok())
            .map(str::to_owned);
        let valid_effort = effort
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .filter(|v| crate::routes::validate_flags(rule, None, Some(v), None).is_ok())
            .map(str::to_owned);
        let valid_permission = permission
            .map(str::trim)
            .filter(|v| !v.is_empty() && !is_dangerous(v))
            .filter(|v| crate::routes::validate_flags(rule, None, None, Some(v)).is_ok())
            .map(str::to_owned);

        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let existing = self.session(source, session_id);
        let next_model = existing
            .as_ref()
            .and_then(|c| c.model.0.clone())
            .or(valid_model);
        let next_effort = existing
            .as_ref()
            .and_then(|c| c.effort.0.clone())
            .or(valid_effort);
        let next_permission = existing
            .as_ref()
            .and_then(|c| c.permission.0.clone())
            .or(valid_permission);
        if next_model.is_none() && next_effort.is_none() && next_permission.is_none() {
            return existing.unwrap_or_default();
        }
        let stamp = existing
            .as_ref()
            .and_then(|c| c.updated_at.0.clone())
            .unwrap_or_else(|| iso8601(std::time::SystemTime::now()));
        let merged = ComposerChoice {
            model: Optional(next_model),
            effort: Optional(next_effort),
            permission: Optional(next_permission),
            updated_at: Optional(Some(stamp)),
        };
        if existing.as_ref() != Some(&merged) {
            write_row(&self.db(), &local_key(source, session_id), &merged);
        }
        merged
    }

    /// Clear specific stale stored fields (`model`, `effort`, `permission`)
    /// from session `(source, session_id)` once cold resume has skipped them
    /// and surfaced a notice, so subsequent cold resumes do not repeat the
    /// same skip/notice (N6). Never touches source defaults.
    pub fn clear_stale_picks_sync(
        &self,
        source: Source,
        session_id: &str,
        clear_model: bool,
        clear_effort: bool,
        clear_permission: bool,
    ) {
        if !clear_model && !clear_effort && !clear_permission {
            return;
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let key = local_key(source, session_id);
        let Some(mut existing) = self.session(source, session_id) else {
            return;
        };
        let mut changed = false;
        if clear_model && existing.model.0.take().is_some() {
            changed = true;
        }
        if clear_effort && existing.effort.0.take().is_some() {
            changed = true;
        }
        if clear_permission && existing.permission.0.take().is_some() {
            changed = true;
        }
        if !changed {
            return;
        }
        let db = self.db();
        if existing.model.0.is_none() && existing.effort.0.is_none() && existing.permission.0.is_none() {
            let _ = db.write(|tx| {
                tx.execute(
                    "DELETE FROM kv WHERE scope = ?1 AND key = ?2",
                    (scope::COMPOSER, &key),
                )?;
                Ok(())
            });
        } else {
            write_row(&db, &key, &existing);
        }
        if clear_permission {
            self.mark_permission_backfill_checked(key);
        }
    }

    /// Whether session `key` (`<source>/<id>`) has already had its transcript
    /// probed for safe permission backfill in this server's lifetime.
    pub(crate) fn was_permission_backfill_checked(&self, key: &str) -> bool {
        self.permission_backfill_checked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
    }

    /// Record that session `key` (`<source>/<id>`) has had its transcript
    /// probed for safe permission backfill (bounded to 4096 entries).
    pub(crate) fn mark_permission_backfill_checked(&self, key: String) {
        let mut checked = self
            .permission_backfill_checked
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if checked.len() >= 4096 {
            checked.clear();
        }
        checked.insert(key);
    }

    /// All persisted per-session keys (`<source>/<id>`) in `scope::COMPOSER`,
    /// excluding `defaults`.
    pub fn session_keys(&self) -> Vec<String> {
        self.db()
            .kv_scope(scope::COMPOSER)
            .into_keys()
            .filter(|key| key != DEFAULTS_KEY)
            .collect()
    }

    /// Delete specific confirmed-orphan per-session keys (`<source>/<id>`) from
    /// `scope::COMPOSER`, never touching `defaults`. Returns how many rows were
    /// removed.
    pub fn delete_keys(&self, keys: &[String]) -> usize {
        let filtered: Vec<&String> = keys.iter().filter(|k| k.as_str() != DEFAULTS_KEY).collect();
        if filtered.is_empty() {
            return 0;
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let db = self.db();
        db.write(|tx| {
            let mut deleted = 0usize;
            for key in &filtered {
                deleted += tx.execute("DELETE FROM kv WHERE scope = ?1 AND key = ?2", (scope::COMPOSER, key.as_str()))?;
            }
            Ok(deleted)
        })
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot delete orphan composer-prefs rows");
            0
        })
    }

    /// Remove per-session rows in `scope::COMPOSER` whose key (`<source>/<id>`)
    /// is not in `keep`, for sources in `checked_sources`.
    ///
    /// Never removes the `defaults` row or rows belonging to sources absent
    /// from `checked_sources`. Returns how many orphan rows were deleted.
    pub fn prune_orphans(&self, keep: &HashSet<String>, checked_sources: &HashSet<Source>) -> usize {
        if checked_sources.is_empty() {
            return 0;
        }
        let keys: Vec<String> = self
            .session_keys()
            .into_iter()
            .filter(|key| {
                let Some((src, _)) = key.split_once('/') else {
                    return false;
                };
                let Some(source) = Source::parse(src) else {
                    return false;
                };
                checked_sources.contains(&source) && !keep.contains(key)
            })
            .collect();
        self.delete_keys(&keys)
    }

    /// Merge one permission into one row, keeping its pick time and other fields.
    fn write_permission(&self, key: &str, existing: Option<ComposerChoice>, patch: &ComposerChoice) {
        let stamp = existing
            .as_ref()
            .and_then(|choice| choice.updated_at.0.clone())
            .unwrap_or_else(|| iso8601(std::time::SystemTime::now()));
        let merged = merge(existing.as_ref(), patch, &stamp);
        write_row(&self.db(), key, &merged);
    }
}

/// Put one JSON-encoded row in the store, saying nothing if it will not encode.
///
/// A choice that cannot be serialised is not a reason to fail a pick; it is not
/// a thing that can happen to a struct of four optional strings.
fn write_row(db: &Db, key: &str, value: &impl Serialize) {
    match serde_json::to_string(value) {
        Ok(encoded) => db.kv_set(scope::COMPOSER, key, &encoded),
        Err(error) => tracing::warn!(key, %error, "cannot encode a composer preference"),
    }
}

/// Keep only the newest [`MAX_SESSION_ENTRIES`] entries for the bulk wire snapshot.
fn evict_oldest(sessions: &mut BTreeMap<String, ComposerChoice>) {
    if sessions.len() <= MAX_SESSION_ENTRIES {
        return;
    }
    let mut keys: Vec<(String, String)> = sessions
        .iter()
        .map(|(key, choice)| (choice.updated_at.as_deref().unwrap_or("").to_string(), key.clone()))
        .collect();
    // `localeCompare` on ISO-8601 timestamps is a plain lexicographic compare;
    // the key breaks ties so eviction is deterministic.
    keys.sort();
    for (_, key) in keys.into_iter().take(sessions.len() - MAX_SESSION_ENTRIES) {
        sessions.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, ComposerPrefsStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ComposerPrefsStore::new(Arc::new(Paths::new(dir.path().to_path_buf())));
        (dir, store)
    }

    fn choice(model: Option<&str>, effort: Option<&str>) -> ComposerChoice {
        ComposerChoice {
            model: Optional(model.map(str::to_owned)),
            effort: Optional(effort.map(str::to_owned)),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_session_pick_also_becomes_the_source_default() {
        let (_dir, store) = store();
        let prefs = store
            .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("opus"), None))
            .await
            .expect("update");
        assert_eq!(prefs.defaults["claude"].model.as_deref(), Some("opus"));
        assert_eq!(prefs.sessions["claude/abc"].model.as_deref(), Some("opus"));
        assert!(prefs.sessions["claude/abc"].updated_at.as_deref().is_some(), "every write is stamped");

        // A later partial pick merges rather than replacing.
        let prefs = store
            .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(None, Some("high")))
            .await
            .expect("update");
        assert_eq!(
            prefs.sessions["claude/abc"].model.as_deref(),
            Some("opus"),
            "the untouched field survives"
        );
        assert_eq!(prefs.sessions["claude/abc"].effort.as_deref(), Some("high"));
        assert!(store.read().await.sessions.contains_key("claude/abc"), "and it is on disk");
    }

    #[tokio::test]
    async fn a_default_without_a_session_touches_only_the_default_bucket() {
        let (_dir, store) = store();
        let prefs = store.update(Source::Codex, ModelRule::NAMED, None, &choice(Some("gpt-5"), None)).await.expect("update");
        assert_eq!(prefs.defaults["codex"].model.as_deref(), Some("gpt-5"));
        assert!(prefs.sessions.is_empty());
    }

    #[tokio::test]
    async fn a_value_that_could_read_as_a_flag_is_refused() {
        let (_dir, store) = store();
        assert!(store.update(Source::Claude, ModelRule::NAMED, None, &choice(Some("--dangerously"), None)).await.is_err());
        assert!(
            store.update(Source::Claude, ModelRule::NAMED, None, &choice(None, Some("HIGH"))).await.is_err(),
            "effort is lowercase only"
        );
        assert!(store
            .update(
                Source::Claude,
                ModelRule::NAMED,
                None,
                &ComposerChoice {
                    permission: Optional(Some("--sandbox".into())),
                    ..Default::default()
                }
            )
            .await
            .is_err());
        let prefs = store.read().await;
        assert!(
            prefs.defaults.is_empty() && prefs.sessions.is_empty(),
            "a refused patch leaves no trace: not a row, not a database where there was none"
        );
    }

    /// The stored pick is what the next send is built from, so it has to accept
    /// exactly what the send routes accept — a variant tag included, or a
    /// long-context pick would be refused on its way to disk and silently
    /// forgotten between devices.
    #[tokio::test]
    async fn a_long_context_variant_tag_survives_the_round_trip() {
        let (_dir, store) = store();
        let prefs = store
            .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("claude-opus-4-8[1m]"), None))
            .await
            .expect("update");
        assert_eq!(prefs.sessions["claude/abc"].model.as_deref(), Some("claude-opus-4-8[1m]"));
        assert!(
            store.update(Source::Claude, ModelRule::NAMED, None, &choice(Some("opus[1m"), None)).await.is_err(),
            "an unbalanced bracket is not a variant tag"
        );
        assert!(store.update(Source::Claude, ModelRule::NAMED, None, &choice(Some("opus[$(id)]"), None)).await.is_err());
    }

    /// One session's row reads as the whole document has it, and a session
    /// nobody picked for has none: the source default is not its choice.
    #[tokio::test]
    async fn one_session_s_choice_reads_as_the_document_has_it() {
        let (_dir, store) = store();
        store
            .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("deepseek-v4.1-flash[1m]"), Some("high")))
            .await
            .expect("update");
        let prefs = store.read().await;
        let row = store.session(Source::Claude, "abc").expect("the row");
        assert_eq!(row, prefs.sessions["claude/abc"]);
        assert_eq!(row.model.as_deref(), Some("deepseek-v4.1-flash[1m]"));
        assert_eq!(store.session(Source::Claude, "nobody-picked"), None, "the default is not a session's choice");
        assert_eq!(store.session(Source::Codex, "abc"), None, "nor is another CLI's session of the same id");
    }

    #[tokio::test]
    async fn a_pick_is_still_there_through_a_fresh_connection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let store = ComposerPrefsStore::new(Arc::new(paths.clone()));
        store
            .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("opus"), None))
            .await
            .expect("update");

        let reopened = droppen_instance::db::Db::open(paths.config_db());
        let rows = reopened.kv_scope(scope::COMPOSER);
        assert!(rows.contains_key(DEFAULTS_KEY), "the defaults are one row: {rows:?}");
        assert!(
            rows.get("claude/abc").is_some_and(|row| row.contains("opus")),
            "and the session has a row of its own: {rows:?}"
        );
    }

    #[test]
    fn eviction_drops_the_least_recently_written_entries() {
        let mut sessions: BTreeMap<String, ComposerChoice> = (0..MAX_SESSION_ENTRIES + 5)
            .map(|n| {
                (
                    format!("claude/{n:04}"),
                    ComposerChoice {
                        updated_at: Optional(Some(format!("2024-01-01T00:00:00.{n:04}Z"))),
                        ..Default::default()
                    },
                )
            })
            .collect();
        evict_oldest(&mut sessions);
        assert_eq!(sessions.len(), MAX_SESSION_ENTRIES);
        assert!(!sessions.contains_key("claude/0000"), "the oldest went first");
        assert!(
            sessions.contains_key(&format!("claude/{:04}", MAX_SESSION_ENTRIES + 4)),
            "the newest stayed"
        );
    }

    fn permission(value: &str) -> ComposerChoice {
        ComposerChoice {
            permission: Optional(Some(value.to_string())),
            ..Default::default()
        }
    }

    /// #563: an existing permission is a pick's to change. A message carrying
    /// another value — a stale device's bypass, or what an older build
    /// inherited — replaces nothing, and a dangerous value never becomes a
    /// session's stored choice through a send.
    #[tokio::test]
    async fn a_send_never_changes_an_existing_permission_or_stores_a_dangerous_one() {
        let (_dir, store) = store();
        store
            .update(Source::Claude, ModelRule::NAMED, Some("abc"), &permission("bypassPermissions"))
            .await
            .expect("pick");
        // The user narrows it in the same session: an explicit pick may change it.
        store
            .update(Source::Claude, ModelRule::NAMED, Some("abc"), &permission("plan"))
            .await
            .expect("pick");
        // A stale device now sends the value it still has. The row stays plan.
        store
            .pin_permission(Source::Claude, ModelRule::NAMED, "abc", "bypassPermissions")
            .await
            .expect("pin");
        assert_eq!(
            store.session(Source::Claude, "abc").unwrap().permission.as_deref(),
            Some("plan"),
            "a send must not put the stale bypass back over the pick"
        );
        // Nor does a safe value from a send replace the stored choice.
        store.pin_permission(Source::Claude, ModelRule::NAMED, "abc", "acceptEdits").await.expect("pin");
        assert_eq!(store.session(Source::Claude, "abc").unwrap().permission.as_deref(), Some("plan"));
        // The default is a pick's, not a send's.
        assert_eq!(store.read().await.defaults["claude"].permission.as_deref(), Some("plan"));
    }

    /// A send fills a missing permission — that is how a session learned what
    /// it ran under starts keeping it — but a dangerous value is never stored
    /// this way.
    #[tokio::test]
    async fn a_send_fills_only_a_missing_permission_and_only_a_safe_mode() {
        let (_dir, store) = store();
        // A row that picked a model only: the send fills the permission and
        // leaves the model and effort alone.
        store
            .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("opus"), Some("high")))
            .await
            .expect("update");
        store.pin_permission(Source::Claude, ModelRule::NAMED, "abc", "read-only").await.expect("pin");
        let row = store.session(Source::Claude, "abc").expect("row");
        assert_eq!(row.permission.as_deref(), Some("read-only"));
        assert_eq!(row.model.as_deref(), Some("opus"));
        assert_eq!(row.effort.as_deref(), Some("high"));
        assert_eq!(
            store.read().await.defaults["claude"].permission.0,
            None,
            "a send writes no default"
        );

        // A dangerous value from a send never creates a row for a session that
        // had none (the version-skew and stale-cache cases), including codex's
        // `danger-full-access` alias for `full-access`.
        store
            .pin_permission(Source::Claude, ModelRule::NAMED, "other", "bypassPermissions")
            .await
            .expect("pin");
        store
            .pin_permission(Source::Codex, ModelRule::NAMED, "other", "danger-full-access")
            .await
            .expect("pin");
        assert_eq!(store.session(Source::Claude, "other"), None);
        assert_eq!(store.session(Source::Codex, "other"), None);
        assert_eq!(store.read().await.sessions.len(), 1, "no row is left behind");
    }

    /// The permission a session is *started* with is explicit — the new-session
    /// screen shows it, danger styling included — so it is recorded as such.
    #[tokio::test]
    async fn a_start_records_its_permission_dangerous_included() {
        let (_dir, store) = store();
        store
            .record_start_permission(Source::Claude, ModelRule::NAMED, "started", "bypassPermissions")
            .await
            .expect("record");
        let row = store.session(Source::Claude, "started").expect("row");
        assert_eq!(row.permission.as_deref(), Some("bypassPermissions"));
        assert!(row.updated_at.as_deref().is_some(), "a new row is stamped");
        assert!(store.read().await.defaults.is_empty(), "a start writes no default");

        store
            .record_start_permission(Source::Codex, ModelRule::NAMED, "started", "read-only")
            .await
            .expect("record");
        assert_eq!(store.session(Source::Codex, "started").unwrap().permission.as_deref(), Some("read-only"));
    }

    /// Turbo is a session's own: picked in one, it is that session's choice
    /// and moves no default, so no other session of any ACP agent starts in
    /// it — nor when it is picked on the new-session screen, where it is the
    /// started session's alone. A message carrying it stores nothing, like
    /// every mode that drops the guard rails, and a start records it.
    #[tokio::test]
    async fn turbo_is_only_ever_the_choice_of_whoever_picked_it() {
        let (_dir, store) = store();
        store.update(Source::Acp, ModelRule::NAMED, None, &permission("auto")).await.expect("pick");
        let prefs = store
            .update(Source::Acp, ModelRule::NAMED, Some("abc"), &ComposerChoice { model: Optional(Some("m1".into())), ..permission("turbo") })
            .await
            .expect("pick");
        assert_eq!(prefs.sessions["acp/abc"].permission.as_deref(), Some("turbo"));
        assert_eq!(prefs.defaults["acp"].permission.as_deref(), Some("auto"), "the default keeps its mode");
        assert_eq!(prefs.defaults["acp"].model.as_deref(), Some("m1"), "and still takes the rest of the pick");

        store.pin_permission(Source::Acp, ModelRule::NAMED, "sent", "turbo").await.expect("pin");
        assert_eq!(store.session(Source::Acp, "sent"), None, "a send never stores Turbo");

        store.record_start_permission(Source::Acp, ModelRule::NAMED, "started", "turbo").await.expect("record");
        assert_eq!(store.session(Source::Acp, "started").unwrap().permission.as_deref(), Some("turbo"));

        // Turbo that would not run: the pick goes back to the mode the session
        // runs in, whichever of that and the start's record lands first.
        store.fall_back_permission(Source::Acp, "fell", "default").await.expect("fall back");
        store.record_start_permission(Source::Acp, ModelRule::NAMED, "fell", "turbo").await.expect("record");
        assert_eq!(store.session(Source::Acp, "fell").unwrap().permission.as_deref(), Some("default"));
        store.fall_back_permission(Source::Acp, "started", "default").await.expect("fall back");
        assert_eq!(store.session(Source::Acp, "started").unwrap().permission.as_deref(), Some("default"));

        let prefs = store.update(Source::Acp, ModelRule::NAMED, None, &permission("turbo")).await.expect("pick");
        assert_eq!(prefs.defaults["acp"].permission.as_deref(), Some("auto"), "never a default, even picked as one");
    }

    #[tokio::test]
    async fn a_send_fills_a_session_with_no_row() {
        let (_dir, store) = store();
        store.pin_permission(Source::Claude, ModelRule::NAMED, "abc", "plan").await.expect("pin");
        let prefs = store.read().await;
        assert_eq!(prefs.sessions["claude/abc"].permission.as_deref(), Some("plan"));
        assert!(prefs.sessions["claude/abc"].updated_at.as_deref().is_some(), "a new row is stamped");
        assert!(prefs.defaults.is_empty(), "and no default is invented from it");
    }

    /// The bulk `GET /api/composer-prefs` snapshot is capped at
    /// `MAX_SESSION_ENTRIES`, while older sessions' rows remain durable in
    /// SQLite so `session()` point lookups (used by cold `--resume`) never lose
    /// their settings.
    #[tokio::test]
    async fn bulk_snapshot_caps_send_rows_while_point_lookups_stay_durable() {
        let (_dir, store) = store();
        for n in 0..MAX_SESSION_ENTRIES + 5 {
            let id = format!("{n:04}");
            store
                .pin_sent_choice(Source::Claude, ModelRule::NAMED, &id, Some("opus"), Some("high"), Some("plan"))
                .await
                .expect("pin");
        }
        let prefs = store.read().await;
        assert_eq!(prefs.sessions.len(), MAX_SESSION_ENTRIES, "the bulk snapshot is capped");
        assert!(!prefs.sessions.contains_key("claude/0000"), "oldest omitted from bulk snapshot");
        assert!(
            prefs.sessions.contains_key(&format!("claude/{:04}", MAX_SESSION_ENTRIES + 4)),
            "the newest row stayed"
        );
        // Point lookup for the oldest existing session still returns all three fields.
        let oldest = store.session(Source::Claude, "0000").expect("oldest session row must survive on disk");
        assert_eq!(oldest.model.as_deref(), Some("opus"));
        assert_eq!(oldest.effort.as_deref(), Some("high"));
        assert_eq!(oldest.permission.as_deref(), Some("plan"));
    }

    #[tokio::test]
    async fn bulk_snapshot_caps_start_rows_while_point_lookups_stay_durable() {
        let (_dir, store) = store();
        for n in 0..MAX_SESSION_ENTRIES + 5 {
            let id = format!("{n:04}");
            store
                .record_start_choice(Source::Codex, ModelRule::NAMED, &id, Some("gpt-5"), Some("high"), Some("read-only"))
                .await
                .expect("record");
        }
        let prefs = store.read().await;
        assert_eq!(prefs.sessions.len(), MAX_SESSION_ENTRIES, "the bulk snapshot is capped");
        assert!(!prefs.sessions.contains_key("codex/0000"), "oldest omitted from bulk snapshot");
        assert!(
            prefs.sessions.contains_key(&format!("codex/{:04}", MAX_SESSION_ENTRIES + 4)),
            "the newest row stayed"
        );
        let oldest = store.session(Source::Codex, "0000").expect("oldest session row must survive on disk");
        assert_eq!(oldest.model.as_deref(), Some("gpt-5"));
        assert_eq!(oldest.effort.as_deref(), Some("high"));
        assert_eq!(oldest.permission.as_deref(), Some("read-only"));
    }

    #[tokio::test]
    async fn start_send_and_model_switch_persist_model_effort_and_permission() {
        let (_dir, store) = store();
        store
            .record_start_choice(
                Source::Claude,
                ModelRule::NAMED,
                "s1",
                Some("haiku"),
                Some("xhigh"),
                Some("bypassPermissions"),
            )
            .await
            .expect("record start");
        let row = store.session(Source::Claude, "s1").expect("row");
        assert_eq!(row.model.as_deref(), Some("haiku"));
        assert_eq!(row.effort.as_deref(), Some("xhigh"));
        assert_eq!(row.permission.as_deref(), Some("bypassPermissions"));
        assert!(store.read().await.defaults.is_empty(), "start must not touch defaults");

        // In-session /model updates only model, preserving effort & permission.
        store
            .record_switched_model(Source::Claude, "s1", "claude-sonnet-4-6")
            .await
            .expect("switch");
        let switched = store.session(Source::Claude, "s1").expect("row");
        assert_eq!(switched.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(switched.effort.as_deref(), Some("xhigh"));
        assert_eq!(switched.permission.as_deref(), Some("bypassPermissions"));
        assert_eq!(switched.updated_at, row.updated_at);

        // Sending a message updates explicit model/effort without replacing permission.
        store
            .pin_sent_choice(
                Source::Claude,
                ModelRule::NAMED,
                "s1",
                Some("opus"),
                Some("medium"),
                Some("plan"),
            )
            .await
            .expect("pin");
        let sent = store.session(Source::Claude, "s1").expect("row");
        assert_eq!(sent.model.as_deref(), Some("opus"));
        assert_eq!(sent.effort.as_deref(), Some("medium"));
        assert_eq!(sent.permission.as_deref(), Some("bypassPermissions"));
    }

    /// The row's `updatedAt` is the pick time the composer orders a transcript
    /// against. Pinning records a run, not a pick, and must not make an older
    /// model pick look newer than the turn that ran with it.
    #[tokio::test]
    async fn pinning_does_not_restamp_the_row_it_writes_to() {
        let (_dir, store) = store();
        let picked = store
            .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("opus"), None))
            .await
            .expect("update");
        let picked_at = picked.sessions["claude/abc"].updated_at.0.clone();
        store.pin_permission(Source::Claude, ModelRule::NAMED, "abc", "plan").await.expect("pin");
        let prefs = store.read().await;
        assert_eq!(prefs.sessions["claude/abc"].updated_at.0, picked_at);
    }

    #[tokio::test]
    async fn a_permission_that_could_read_as_a_flag_is_refused_by_a_pin() {
        let (_dir, store) = store();
        assert!(store.pin_permission(Source::Claude, ModelRule::NAMED, "abc", "--sandbox").await.is_err());
        assert!(
            store
                .record_start_permission(Source::Claude, ModelRule::NAMED, "abc", "--sandbox")
                .await
                .is_err()
        );
        assert!(store.read().await.sessions.is_empty(), "and it leaves no row behind");
    }

    #[tokio::test]
    async fn backfill_fills_missing_safe_fields_without_overwriting_or_storing_dangerous_modes() {
        let (_dir, store) = store();
        // Legacy session with only permission stored (e.g. pre-upgrade agent worker).
        store
            .record_start_permission(Source::Claude, ModelRule::NAMED, "legacy", "acceptEdits")
            .await
            .expect("record");
        let before = store.session(Source::Claude, "legacy").expect("row");
        let after = store.backfill_missing_sync(
            Source::Claude,
            ModelRule::NAMED,
            "legacy",
            Some("claude-opus-4-6"),
            Some("high"),
            Some("plan"),
        );
        assert_eq!(after.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(after.effort.as_deref(), Some("high"));
        assert_eq!(
            after.permission.as_deref(),
            Some("acceptEdits"),
            "existing permission must never be overwritten"
        );
        assert_eq!(after.updated_at, before.updated_at, "existing updatedAt preserved");
        assert!(store.read().await.defaults.is_empty(), "backfill never touches defaults");

        // Second backfill with different model/effort must NOT overwrite already-stored values.
        let unchanged = store.backfill_missing_sync(
            Source::Claude,
            ModelRule::NAMED,
            "legacy",
            Some("haiku"),
            Some("low"),
            Some("plan"),
        );
        assert_eq!(unchanged.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(unchanged.effort.as_deref(), Some("high"));

        // Backfill ignores dangerous permissions (`#563`) and invalid placeholder
        // models like `"<synthetic>"` while keeping valid fields.
        let safe_only = store.backfill_missing_sync(
            Source::Claude,
            ModelRule::NAMED,
            "fresh-legacy",
            Some("<synthetic>"),
            Some("medium"),
            Some("bypassPermissions"),
        );
        assert_eq!(safe_only.model.0, None);
        assert_eq!(safe_only.effort.as_deref(), Some("medium"));
        assert_eq!(safe_only.permission.0, None, "dangerous permission must never be backfilled");
    }

    #[tokio::test]
    async fn prune_orphans_removes_missing_sessions_and_preserves_defaults_and_kept_rows() {
        let (_dir, store) = store();
        store
            .update(Source::Claude, ModelRule::NAMED, Some("alive"), &choice(Some("opus"), Some("high")))
            .await
            .expect("alive");
        store
            .record_start_choice(Source::Claude, ModelRule::NAMED, "orphan", Some("sonnet"), None, Some("plan"))
            .await
            .expect("orphan");
        store
            .record_start_choice(Source::Codex, ModelRule::NAMED, "unchecked", Some("gpt-5"), None, Some("auto"))
            .await
            .expect("unchecked");

        let keep: HashSet<String> = ["claude/alive".to_string()].into_iter().collect();
        let checked: HashSet<Source> = [Source::Claude].into_iter().collect();
        let removed = store.prune_orphans(&keep, &checked);

        assert_eq!(removed, 1);
        assert!(store.session(Source::Claude, "alive").is_some());
        assert!(store.session(Source::Claude, "orphan").is_none());
        assert!(store.session(Source::Codex, "unchecked").is_some(), "unchecked sources preserved");
        assert_eq!(
            store.read().await.defaults["claude"].model.as_deref(),
            Some("opus"),
            "source defaults are never pruned"
        );
    }

    #[tokio::test]
    async fn clear_permission_clears_only_dangerous_permission_and_preserves_safe_picks() {
        let (_dir, store) = store();
        store
            .record_start_choice(
                Source::Claude,
                ModelRule::NAMED,
                "claude-danger",
                Some("opus"),
                Some("high"),
                Some("bypassPermissions"),
            )
            .await
            .expect("claude danger start");
        store
            .record_start_choice(
                Source::Claude,
                ModelRule::NAMED,
                "claude-safe",
                Some("sonnet"),
                None,
                Some("plan"),
            )
            .await
            .expect("claude safe start");
        store
            .record_start_permission(Source::Codex, ModelRule::NAMED, "codex-danger", "full-access")
            .await
            .expect("codex danger start");
        store
            .record_start_permission(Source::Codex, ModelRule::NAMED, "codex-safe", "read-only")
            .await
            .expect("codex safe start");
        store
            .record_start_permission(Source::Acp, ModelRule::NAMED, "acp-safe", "accept-edits")
            .await
            .expect("acp safe start");
        store
            .record_start_permission(Source::Acp, ModelRule::NAMED, "acp-yolo", "yolo")
            .await
            .expect("acp yolo start");
        store
            .update(Source::Claude, ModelRule::NAMED, None, &permission("plan"))
            .await
            .expect("default");

        store.clear_permission_sync(Source::Claude, "claude-danger");
        store.clear_permission_sync(Source::Claude, "claude-safe");
        store.clear_permission_sync(Source::Codex, "codex-danger");
        store.clear_permission_sync(Source::Codex, "codex-safe");
        store.clear_permission_sync(Source::Acp, "acp-safe");
        store.clear_permission_sync(Source::Acp, "acp-yolo");

        // Dangerous modes cleared across all 3 engines (model/effort kept):
        let claude = store.session(Source::Claude, "claude-danger").expect("model/effort kept");
        assert_eq!(claude.model.as_deref(), Some("opus"));
        assert_eq!(claude.effort.as_deref(), Some("high"));
        assert_eq!(claude.permission.0, None, "dangerous permission cleared");
        assert!(store.was_permission_backfill_checked("claude/claude-danger"));
        assert_eq!(store.session(Source::Codex, "codex-danger"), None);
        assert!(store.was_permission_backfill_checked("codex/codex-danger"));
        assert_eq!(store.session(Source::Acp, "acp-yolo"), None);
        assert!(store.was_permission_backfill_checked("acp/acp-yolo"));

        // Safe permissions preserved across all 3 engines (M5):
        assert_eq!(store.session(Source::Claude, "claude-safe").unwrap().permission.as_deref(), Some("plan"));
        assert_eq!(store.session(Source::Codex, "codex-safe").unwrap().permission.as_deref(), Some("read-only"));
        assert_eq!(store.session(Source::Acp, "acp-safe").unwrap().permission.as_deref(), Some("accept-edits"));

        assert_eq!(
            store.read().await.defaults["claude"].permission.as_deref(),
            Some("plan"),
            "source defaults untouched"
        );
    }
}

/// A driver whose session could not run the mode it picked puts the pick back
/// here, and persists confirmed in-session `/model` switches or live-settings
/// backfills synchronously so a subsequent send or exit never races them.
impl droppen_provider::PermissionPicks for ComposerPrefsStore {
    fn fell_back(&self, source: Source, id: &str, permission: &str) {
        if let Err(error) = self.fall_back_permission_sync(source, id, permission) {
            tracing::warn!(session = %id, %error, "cannot put a session's permission pick back");
        }
    }

    fn model_switched(&self, source: Source, id: &str, model: &str) {
        if let Err(error) = self.record_switched_model_sync(source, id, model) {
            tracing::warn!(session = %id, %error, "cannot record a session's switched model");
        }
    }

    fn observe_live_settings(
        &self,
        source: Source,
        id: &str,
        rule: ModelRule,
        model: Option<&str>,
        effort: Option<&str>,
        permission: Option<&str>,
    ) {
        let _ = self.backfill_missing_sync(source, rule, id, model, effort, permission);
    }

    fn clear_permission(&self, source: Source, id: &str) {
        self.clear_permission_sync(source, id);
    }

    fn clear_stale_picks(
        &self,
        source: Source,
        id: &str,
        clear_model: bool,
        clear_effort: bool,
        clear_permission: bool,
    ) {
        self.clear_stale_picks_sync(source, id, clear_model, clear_effort, clear_permission);
    }
}
