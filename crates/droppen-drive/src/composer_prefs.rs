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

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Optional;
use droppen_instance::db::{kv_get_in, kv_set_in, scope, Db};
use droppen_instance::paths::Paths;
use droppen_provider::models::ModelRule;
use droppen_sessions::reference::local_key;
use droppen_sessions::Source;

mod sending;

pub(crate) use sending::Sending;
use sending::{Field, Marks, Run};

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
    /// The run of the server this store is, which the messages it hands
    /// over are counted under ([`Self::sending`]).
    run: Arc<Run>,
}

/// How [`ComposerPrefsStore::merge_session_choice`] merges a choice in.
struct Merge<'a> {
    /// The choice's model and effort go over the stored ones, as a message
    /// ran under them, rather than only where none is stored.
    over: bool,
    /// A dangerous permission is stored as such: a start's explicit choice.
    allow_dangerous: bool,
    /// The message the choice is of, on its way: its model and effort go
    /// only where it keeps them ([`Sending`]).
    sending: Option<&'a Sending>,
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

/// The choice a message, or a start, carries.
fn sent_patch(model: Option<&str>, effort: Option<&str>, permission: Option<&str>) -> ComposerChoice {
    ComposerChoice {
        model: Optional(model.map(str::to_owned)),
        effort: Optional(effort.map(str::to_owned)),
        permission: Optional(permission.map(str::to_owned)),
        ..Default::default()
    }
}

/// What a person picked for a session, and when.
struct SessionPick<'a> {
    source: Source,
    session_id: &'a str,
    patch: &'a ComposerChoice,
    stamp: &'a str,
}

impl SessionPick<'_> {
    /// Merge it into the session's row, and into `prefs`.
    fn write(&self, db: &Db, prefs: &mut StoredPrefs) {
        // Server-free: which model and effort a person picked for a session
        // is theirs, not one server's, and these rows are already set on
        // both servers sharing this machine's state database.
        // Rows survive while the session exists (deleted on purge or boot
        // orphan pruning); only the bulk `to_public()` snapshot is trimmed
        // to `MAX_SESSION_ENTRIES`.
        let key = local_key(self.source, self.session_id);
        let fields = [
            (self.patch.model.0.is_some(), Field::Model),
            (self.patch.effort.0.is_some(), Field::Effort),
        ]
        .into_iter()
        .filter_map(|(picked, field)| picked.then_some(field))
        .collect::<Vec<_>>();
        // With the marks of a message on its way to the session, which
        // keeps the pick, in the same transaction.
        let merged = db.write_immediate(|tx| {
            let stored = parse_row(kv_get_in(tx, scope::COMPOSER, &key)?.as_deref());
            let merged = merge(stored.as_ref(), self.patch, self.stamp);
            kv_set_in(tx, scope::COMPOSER, &key, &encoded_row(&merged))?;
            if let Some(marks) = Marks::after_pick(kv_get_in(tx, scope::COMPOSER_SENDING, &key)?.as_deref(), &fields) {
                kv_set_in(tx, scope::COMPOSER_SENDING, &key, &marks)?;
            }
            Ok(merged)
        });
        match merged {
            Ok(merged) => {
                prefs.sessions.insert(key, merged);
            }
            Err(error) => tracing::warn!(key = %key, %error, "cannot record a session's pick"),
        }
    }
}

impl ComposerPrefsStore {
    /// A store rooted at the given path set.
    pub fn new(paths: Arc<Paths>) -> Self {
        let run = Arc::new(Run {
            owner: OnceLock::new(),
            id: uuid::Uuid::new_v4().to_string(),
        });
        Self {
            paths,
            write_lock: Arc::new(Mutex::new(())),
            permission_backfill_checked: Arc::new(Mutex::new(HashSet::new())),
            run,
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
        parse_row(self.db().kv_get(scope::COMPOSER, &local_key(source, session_id)).as_deref())
    }

    /// Merge a choice into the source default and, when named, the session entry.
    ///
    /// The validation happens before anything is opened or written, so a value
    /// that could read as a flag leaves no trace at all — not a row, not a file,
    /// not a database where there was none.
    ///
    /// [`Self::update_session`] leaves the default out.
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
            let pick = SessionPick {
                source,
                session_id,
                patch,
                stamp: &stamp,
            };
            pick.write(&db, &mut prefs);
        }

        Ok(prefs.to_public())
    }

    /// Merge a choice into the session's entry alone: what the next new
    /// session starts with stays as it is.
    pub async fn update_session(
        &self,
        source: Source,
        rule: ModelRule,
        session_id: &str,
        patch: &ComposerChoice,
    ) -> Result<ComposerPrefs, ComposerPrefsError> {
        validate(rule, patch)?;
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut prefs = self.read_stored();
        let stamp = iso8601(std::time::SystemTime::now());
        let pick = SessionPick {
            source,
            session_id,
            patch,
            stamp: &stamp,
        };
        pick.write(&self.db(), &mut prefs);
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

    /// A message for session `(source, session_id)` is handed over, and on
    /// its way until the [`Sending`] is dropped: what it ran under is kept
    /// with [`Self::settle_sent_choice`].
    pub(crate) fn sending(&self, source: Source, session_id: &str) -> Sending {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        Sending::new(self.db(), self.run.clone(), source, session_id, local_key(source, session_id))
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
        let how = Merge {
            over: true,
            allow_dangerous: false,
            sending: None,
        };
        self.merge_session_choice(source, rule, session_id, sent_patch(model, effort, permission), how)
    }

    /// [`Self::pin_sent_choice`] for the message `sending`, once it is taken:
    /// its model and effort go over the stored ones only where it keeps them
    /// ([`Sending`]). A pick made while it was on its way, which can take
    /// minutes, stays as it was made, and so does what a message handed over
    /// after it ran under, whichever is taken first.
    pub(crate) async fn settle_sent_choice(&self, sending: &Sending, rule: ModelRule, sent: &ComposerChoice) -> Result<(), ComposerPrefsError> {
        let how = Merge {
            over: true,
            allow_dangerous: false,
            sending: Some(sending),
        };
        let patch = ComposerChoice {
            updated_at: Optional(None),
            ..sent.clone()
        };
        self.merge_session_choice(sending.source, rule, &sending.session_id, patch, how)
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
        let how = Merge {
            over: false,
            allow_dangerous: true,
            sending: None,
        };
        self.merge_session_choice(source, rule, session_id, sent_patch(model, effort, permission), how)
    }

    fn merge_session_choice(
        &self,
        source: Source,
        rule: ModelRule,
        session_id: &str,
        patch: ComposerChoice,
        how: Merge<'_>,
    ) -> Result<(), ComposerPrefsError> {
        if patch.model.0.is_none() && patch.effort.0.is_none() && patch.permission.0.is_none() {
            return Ok(());
        }
        validate(rule, &patch)?;
        let safe_permission = if how.allow_dangerous {
            patch.permission.0
        } else {
            // A dangerous mode this session did not pick may be the very escalation
            // #563 caused; it never becomes the session's choice via a send.
            patch.permission.0.filter(|p| !is_dangerous(p))
        };
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let key = local_key(source, session_id);
        // The row, and a message's marks, read and written in one
        // transaction: a pick on either server sharing the database comes
        // before it or after it, never in between.
        let written = self.db().write_immediate(|tx| {
            let existing = parse_row(kv_get_in(tx, scope::COMPOSER, &key)?.as_deref());
            let mut keeping = match how.sending {
                Some(sending) => Some(sending.keeping(kv_get_in(tx, scope::COMPOSER_SENDING, &sending.key)?.as_deref())),
                None => None,
            };
            let mut merge_field = |field: Field, cur: Option<String>, incoming: Option<String>| match keeping.as_mut() {
                // A message on its way: its own goes in only where it keeps it.
                Some(keeping) => match incoming {
                    Some(incoming) if keeping.keeps(field) => Some(incoming),
                    _ => cur,
                },
                None if how.over => incoming.or(cur),
                None => cur.or(incoming),
            };
            let next_model = merge_field(Field::Model, existing.as_ref().and_then(|c| c.model.0.clone()), patch.model.0.clone());
            let next_effort = merge_field(Field::Effort, existing.as_ref().and_then(|c| c.effort.0.clone()), patch.effort.0.clone());
            if let Some(marks) = keeping.as_ref().and_then(sending::Keeping::encoded) {
                kv_set_in(tx, scope::COMPOSER_SENDING, &key, &marks)?;
            }
            let next_permission = existing.as_ref().and_then(|c| c.permission.0.clone()).or(safe_permission.clone());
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
            if existing.as_ref() != Some(&merged) {
                kv_set_in(tx, scope::COMPOSER, &key, &encoded_row(&merged))?;
            }
            Ok(())
        });
        written.map_err(|error| ComposerPrefsError(format!("cannot record the session's settings: {error}")))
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

    /// All persisted per-session keys (`<source>/<id>`) in `scope::COMPOSER`,
    /// excluding `defaults`, and in `scope::COMPOSER_SENDING`: a session's
    /// marks can outlast its row, and are swept with it ([`Self::delete_keys`]).
    pub fn session_keys(&self) -> Vec<String> {
        let db = self.db();
        let keys: BTreeSet<String> = db
            .kv_scope(scope::COMPOSER)
            .into_keys()
            .filter(|key| key != DEFAULTS_KEY)
            .chain(db.kv_scope(scope::COMPOSER_SENDING).into_keys())
            .collect();
        keys.into_iter().collect()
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
                tx.execute("DELETE FROM kv WHERE scope = ?1 AND key = ?2", (scope::COMPOSER_SENDING, key.as_str()))?;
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

    /// The model `account_id` last ran under `source` on this machine, across
    /// all sessions currently bound to `account_id` in `session_accounts`
    /// (active, archived, and chat alike), ordered by newest `updatedAt` among
    /// rows carrying a valid model. One read-only SQL query; no schema changes.
    pub fn last_model_for_account(
        &self,
        source: Source,
        account_id: &str,
    ) -> Result<Option<String>, droppen_provider::LastModelLookupError> {
        let rows = self
            .db()
            .read(|conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT kv.key, kv.value, kv.updated_at
                       FROM session_accounts sa
                       JOIN kv ON kv.scope = ?1 AND kv.key = (?2 || '/' || sa.session_id)
                      WHERE sa.account_id = ?3",
                )?;
                let mapped = stmt.query_map((scope::COMPOSER, source.as_str(), account_id), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?))
                })?;
                mapped.collect::<Result<Vec<_>, _>>()
            })
            .map_err(|_| droppen_provider::LastModelLookupError)?;

        let mut best: Option<(String, i64, String, String)> = None;
        for (key, encoded, row_updated_at) in rows {
            let Some(choice) = parse_row(Some(&encoded)) else {
                continue;
            };
            let Some(model) = choice.model.0.map(|m| m.trim().to_string()).filter(|m| !m.is_empty()) else {
                continue;
            };
            if source != Source::Acp && !ModelRule::NAMED.admits(&model) {
                continue;
            }
            let updated_at = choice.updated_at.0.unwrap_or_default();
            let replace = match &best {
                None => true,
                Some((best_at, best_row_at, best_key, _)) => {
                    (updated_at.as_str(), row_updated_at, key.as_str()) > (best_at.as_str(), *best_row_at, best_key.as_str())
                }
            };
            if replace {
                best = Some((updated_at, row_updated_at, key, model));
            }
        }
        Ok(best.map(|(_, _, _, model)| model))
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

/// A session row as stored, read as every row is ([`choice_from_value`]).
fn parse_row(encoded: Option<&str>) -> Option<ComposerChoice> {
    choice_from_value(&serde_json::from_str(encoded?).ok()?)
}

/// A session row as it is stored. A struct of four optional strings always
/// encodes ([`write_row`]).
fn encoded_row(choice: &ComposerChoice) -> String {
    serde_json::to_string(choice).unwrap_or_default()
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
mod tests;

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

    fn clear_stale_picks(&self, source: Source, id: &str, stale: &droppen_provider::StalePicks) {
        self.clear_stale_picks_sync(source, id, stale);
    }

    fn last_model(&self, source: Source, account_id: &str) -> Result<Option<String>, droppen_provider::LastModelLookupError> {
        self.last_model_for_account(source, account_id)
    }
}
