//! Driver callbacks ([`droppen_provider::PermissionPicks`]) and the
//! [`ComposerPrefsStore`] methods that write a session's row for them:
//! permission fallbacks, dangerous-permission and stale-pick clearing,
//! in-session model switches, and the backfill of missing fields from live
//! settings or a transcript, with the record of which transcripts were
//! already probed. The one read, [`ComposerPrefsStore::last_model_for_account`],
//! stays with the store.

use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Optional;
use droppen_instance::db::{kv_get_in, kv_set_in, scope};
use droppen_provider::models::ModelRule;
use droppen_sessions::reference::local_key;
use droppen_sessions::Source;

use super::sending::{Field, Marks};
use super::{encoded_row, is_dangerous, merge, parse_row, validate, write_row, ComposerChoice, ComposerPrefsError, ComposerPrefsStore};

impl ComposerPrefsStore {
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
        let key = local_key(source, session_id);
        let written = self.db().write_immediate(|tx| {
            // The CLI switched after any message on its way was handed over:
            // the switch is kept over the model that message carried.
            if let Some(marks) = Marks::after_pick(kv_get_in(tx, scope::COMPOSER_SENDING, &key)?.as_deref(), &[Field::Model]) {
                kv_set_in(tx, scope::COMPOSER_SENDING, &key, &marks)?;
            }
            let existing = parse_row(kv_get_in(tx, scope::COMPOSER, &key)?.as_deref());
            let stamp = existing
                .as_ref()
                .and_then(|c| c.updated_at.0.clone())
                .unwrap_or_else(|| iso8601(std::time::SystemTime::now()));
            let merged = merge(existing.as_ref(), &patch, &stamp);
            if existing.as_ref() != Some(&merged) {
                kv_set_in(tx, scope::COMPOSER, &key, &encoded_row(&merged))?;
            }
            Ok(())
        });
        written.map_err(|error| ComposerPrefsError(format!("cannot record the session's model: {error}")))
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
    ///
    /// Each field is cleared only while it still holds the value `stale`
    /// names, the one the resume read, compared under the write lock: a
    /// reopen can take minutes, and a pick the user saved meanwhile is theirs.
    pub fn clear_stale_picks_sync(&self, source: Source, session_id: &str, stale: &droppen_provider::StalePicks) {
        if stale.is_empty() {
            return;
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let key = local_key(source, session_id);
        let Some(mut existing) = self.session(source, session_id) else {
            return;
        };
        let mut changed = false;
        for (field, read) in [
            (&mut existing.model.0, &stale.model),
            (&mut existing.effort.0, &stale.effort),
            (&mut existing.permission.0, &stale.permission),
        ] {
            if read.is_some() && field == read {
                *field = None;
                changed = true;
            }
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
        if stale.permission.is_some() {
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

    fn matches_permission(&self, source: Source, id: &str, permission: &str) -> bool {
        self.session(source, id)
            .and_then(|choice| choice.permission.0)
            .as_deref()
            == Some(permission)
    }

    fn stored_permission(&self, source: Source, id: &str) -> Option<String> {
        self.session(source, id).and_then(|choice| choice.permission.0)
    }

    fn clear_stale_picks(&self, source: Source, id: &str, stale: &droppen_provider::StalePicks) {
        self.clear_stale_picks_sync(source, id, stale);
    }

    fn last_model(&self, source: Source, account_id: &str) -> Result<Option<String>, droppen_provider::LastModelLookupError> {
        self.last_model_for_account(source, account_id)
    }
}
