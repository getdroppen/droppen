//! The ports the host is handed by the layers above the drivers: the session
//! feeds, the stored picks, the phone's alerts and the extra secrets to
//! redact. And [`WrittenAt`], when a file was last written.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use droppen_instance::paths::Paths;
use droppen_sessions::{InjectionRunState, Source};

#[cfg(doc)]
use crate::host::RunHost;

/// Additional stored secret values (outside [`droppen_accounts::store::AccountsStore`])
/// to strip from child output, errors, and stderr via exact-value redaction
/// ([`RunHost::redact`]). The store sits above the provider base, so the drive
/// implements this port and hands it in ([`RunHost::attach_extra_secrets`]).
pub trait ExtraSecrets: Send + Sync {
    /// Exact secret values currently stored for this instance.
    fn secrets(&self) -> Vec<String>;
}

/// The per-session feeds as the drivers see them: the open views of a session
/// are told to look again. The feeds sit above the drivers, so they implement
/// this and the entry hands it in ([`RunHost::attach_listeners`]).
pub trait SessionFeeds: Send + Sync {
    /// Wake the open views of the session `key` names, if it has any.
    fn poke(&self, key: &str);
}

/// The stored permission picks of the sessions, as the drivers see them. The
/// store sits above the drivers, so the entry implements this over it and
/// hands it in ([`RunHost::attach_picks`]).
pub trait PermissionPicks: Send + Sync {
    /// The session `id` of `source` runs in `permission` now, not in the mode
    /// its stored pick names: an ACP session whose Turbo would not start. The
    /// stored pick becomes `permission`, so nothing sends the failed mode again
    /// until somebody picks it. Returns at once; the write is in the background.
    fn fell_back(&self, source: Source, id: &str, permission: &str);

    /// The session `id` of `source` switched its running model inside the
    /// process (for example via a CLI-confirmed `/model` command). Persists the
    /// new model on that session's stored choice so a subsequent cold `--resume`
    /// starts with the switched model rather than reverting to the initial one.
    fn model_switched(&self, _source: Source, _id: &str, _model: &str) {}

    /// Backfill any missing fields on a session's stored choice from live
    /// runtime settings (such as a pre-upgrade resident's fingerprint).
    ///
    /// Strictly additive: existing fields are never overwritten, dangerous
    /// permissions are ignored, and source defaults are untouched.
    fn observe_live_settings(
        &self,
        _source: Source,
        _id: &str,
        _rule: crate::models::ModelRule,
        _model: Option<&str>,
        _effort: Option<&str>,
        _permission: Option<&str>,
    ) {
    }

    /// Clear any persisted permission pick for session `id` of `source` (for
    /// example when an ACP session is archived so Turbo is never restored
    /// after unarchiving). Model and effort picks are preserved.
    fn clear_permission(&self, _source: Source, _id: &str) {}

    /// Whether `permission` is still the session's stored permission pick.
    ///
    /// Returns `true` when the stored permission equals `permission` or when
    /// this store does not track stored picks (default); returns `false` when
    /// the stored pick has been cleared or replaced with another mode.
    fn matches_permission(&self, _source: Source, _id: &str, _permission: &str) -> bool {
        true
    }

    /// The session's currently stored permission pick, if any.
    ///
    /// Read synchronously by drivers when a message without an explicit
    /// permission is about to start a turn or be evaluated for steering.
    /// Returns `None` when no pick is stored or the store does not track picks.
    fn stored_permission(&self, _source: Source, _id: &str) -> Option<String> {
        None
    }

    /// Clear the persisted picks a cold resume skipped as stale, so the next
    /// cold resume does not skip them and say so again (N6). Each is cleared
    /// only while it is still the value `stale` names, the one the resume
    /// read: a pick made while the session was reopening is kept.
    fn clear_stale_picks(&self, _source: Source, _id: &str, _stale: &StalePicks) {}

    /// The model `account_id` was most recently started with, or picked for,
    /// under `source` on this machine, across sessions currently bound to
    /// `account_id` ordered by newest `updatedAt` among rows that record a
    /// model. Read-only; returns `Ok(None)` when no record exists or the store
    /// does not implement this lookup.
    fn last_model(&self, _source: Source, _account_id: &str) -> Result<Option<String>, LastModelLookupError> {
        Ok(None)
    }
}

/// Failure while reading the model most recently started with or picked for an
/// account from the picks store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("cannot read last model")]
pub struct LastModelLookupError;

/// The stored picks a cold resume skipped as stale, each as it read it
/// ([`PermissionPicks::clear_stale_picks`]); `None` for one it kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StalePicks {
    /// The stored model, skipped.
    pub model: Option<String>,
    /// The stored effort, skipped.
    pub effort: Option<String>,
    /// The stored permission mode, skipped.
    pub permission: Option<String>,
}

impl StalePicks {
    /// Whether none was skipped.
    pub fn is_empty(&self) -> bool {
        self.model.is_none() && self.effort.is_none() && self.permission.is_none()
    }
}

/// The alerts a run raises for the user's phone. The alert channels sit above
/// the drivers, so the entry implements this over them and hands it in
/// ([`RunHost::attach_alerts`]).
///
/// Every method returns at once and sends in the background: a driver calls
/// them while it holds a run's lock or is about to respawn a session, and a
/// slow push service must not hold either up.
pub trait Alerts: Send + Sync {
    /// A run reached its final state. `driver` is the caller's snapshot of the
    /// drivers, taken synchronously after the finished turn was written back
    /// as idle, so the alert cannot describe the next queued turn. It answers
    /// for session `id` of `source` only: its own provider's processes and the
    /// runs map ([`RunHost::driver_states_of`]). `interrupted` is the driver's
    /// own word that the turn ended because it was asked to stop
    /// ([`droppen_sessions::Injection::interrupted`]), whatever `error` says:
    /// a cancelled ACP turn and an interrupted Codex one carry no error text.
    #[allow(clippy::too_many_arguments)]
    fn turn(
        &self,
        paths: Arc<Paths>,
        source: Source,
        id: String,
        outcome: InjectionRunState,
        error: Option<String>,
        interrupted: bool,
        driver: droppen_sessions::DriverStates,
    );
    /// The agent stopped to ask `question`. Called once per question, the
    /// first time it is put on record.
    fn question(&self, paths: Arc<Paths>, source: Source, id: String, question: String);
    /// The session was moved to another account, or could not be; `text` is
    /// the notice the session shows.
    fn rotation(
        &self,
        paths: Arc<Paths>,
        source: Source,
        id: String,
        outcome: droppen_sessions::account::RotationOutcome,
        trigger: droppen_sessions::account::RotationTrigger,
        text: String,
    );
    /// A resident process retired intentionally (idle grace elapsed, explicit
    /// archive, or boot-time archived cleanup) rather than crashing mid-work.
    ///
    /// Status-receipt trackers use this to clear any stale `alive = true` entry
    /// synchronously so a clean retirement never emits a spurious `exit`
    /// receipt.
    fn retired(&self, _source: Source, _id: &str) {}
    /// A resident process did not exit even after `SIGTERM` grace elapsed
    /// during graceful retirement. Distinct from [`Alerts::turn`] so the user
    /// receives a process-retirement alert rather than a misleading "Run failed"
    /// turn failure.
    fn retire_timeout(&self, _paths: Arc<Paths>, _source: Source, _id: String, _message: String) {}
}

/// When a file was last written, on the clock `Instant` keeps.
pub trait WrittenAt {
    /// When it was last written, or `None` when that cannot be read.
    fn written_at(&self) -> impl std::future::Future<Output = Option<Instant>> + Send;
}

impl WrittenAt for Path {
    fn written_at(&self) -> impl std::future::Future<Output = Option<Instant>> + Send {
        async move {
            let modified = tokio::fs::metadata(self).await.ok()?.modified().ok()?;
            let age = std::time::SystemTime::now().duration_since(modified).ok()?;
            Instant::now().checked_sub(age)
        }
    }
}
