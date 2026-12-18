//! Moving a claude session off an account that hit a limit.
//!
//! Phase 2 of automatic account rotation. Phase 1 ([`super::limits`],
//! [`super::rest`]) reads what the CLI said and writes down who is resting
//! until when. This module is what acts on it: when a session's own turn ends
//! in a limit, which account it goes to next, what it is told when it gets
//! there, and what the person who owns it is told.
//!
//! Everything that decides is pure — accounts, rests and readings in, an order
//! or a sentence out — so the rules can be pinned without a CLI running out of
//! quota. [`RotationLog`] is the one piece with a database behind it: the latest
//! decisions per session, which `SessionDetail.rotation` reports.
//!
//! # The pool
//!
//! [`super::store::Account::rotation`]. A Claude OAuth account is in it unless
//! somebody takes it out; an env account and every codex account are out unless
//! somebody puts them in. A session only ever moves *from* an account in the
//! pool *to* another one in it: an env block is usually a different vendor
//! behind a gateway, with model names of its own, and moving a conversation
//! across that line is not something to do on a person's behalf. Codex
//! sessions and sessions on the machine's own login never move in this phase at
//! all.
//!
//! # The switch itself
//!
//! Not here: `provider` owns the process. What this module hands it is a
//! [`Plan`] and the words — the continuation prompt the new account's process is
//! given ([`continuation_prompt`]) and the notification ([`notice`]).
//!
//! # Ahead of the limit
//!
//! Waiting for the refusal costs the turn it lands in, and a whole-account limit
//! takes claude's background subagents with it. The live readings say when an
//! account is about to run out, so a session can also be moved *before* that,
//! at a quiet point — a turn just ended, nothing running in the background —
//! where a `--resume` under another account loses nothing. [`plan_ahead`] is
//! that decision: a relevant window of the session's own account at or past
//! `DROPPEN_ROTATE_AHEAD_PERCENT` ([`ahead_threshold`]) on a fresh reading, and an
//! account to go to whose every relevant window is known to be well under it.
//! No continuation prompt: nothing failed, so there is nothing to carry on.

use std::sync::Arc;

use super::rest::iso_ms;
use droppen_http::openapi_ext::Nullable;
use droppen_instance::db::Db;
use droppen_sessions::account::{AccountRef, LimitClass, RotationOutcome, RotationTrigger, SessionRotation};

#[cfg(test)]
use chrono::{DateTime, TimeZone};
#[cfg(test)]
use policy::{standing, Standing};

/// At most this many automatic switches for one message and the continuations
/// that follow it. Three accounts refusing in a row is not bad luck.
pub const ROTATION_CAP: u8 = 3;
/// How recent a quota reading must be to rank an account by it.
pub const FRESH_READING_MS: i64 = 30 * 60 * 1000;
/// A window this full is spent, whatever the rounding says.
pub const EXHAUSTED_PERCENT: f64 = 98.0;
/// How many decisions the log keeps per session; the oldest go first.
pub const LOG_PER_SESSION: i64 = 20;
/// `DROPPEN_ROTATE_AHEAD_PERCENT` when nobody set it.
pub const AHEAD_DEFAULT_PERCENT: f64 = 95.0;
/// How far under the threshold every relevant window of an account must be for
/// a session to be moved onto it ahead of a limit. Without the gap, an account
/// a hair under the line would take the session and hand it straight on.
pub const AHEAD_HYSTERESIS: f64 = 10.0;
/// How recent the reading of a session's own window must be to act ahead of it.
pub const AHEAD_FRESH_MS: i64 = 15 * 60 * 1000;
/// At most one move ahead of a limit per session in this long.
pub const AHEAD_EVERY_MS: i64 = 30 * 60 * 1000;
/// A binding somebody changed by hand this recently is theirs: nothing moves
/// the session ahead of a limit until it has stood this long.
pub const HAND_BINDING_GRACE_MS: i64 = 30 * 60 * 1000;

/// The model families a limit can be scoped to, as [`super::limits`] names them.
/// Which family a model is, is its CLI's to say ([`super::login::Login::model_family`]).
pub const FAMILIES: [&str; 6] = ["fable", "opus", "sonnet", "haiku", "gemini", "3p"];

mod policy;
mod start;

pub use policy::{
    ahead_candidate, ahead_notice, ahead_stuck_notice, ahead_threshold, ahead_threshold_from_env, candidates, choose, continuation_prompt,
    default_for_new_session, known_good, near_window, notice, percent_text, plan, plan_ahead, reason, relevant, rest_covers, resumed_prompt,
    rotates_on, triggers, until_text, until_text_local, wait_policy, AheadGuards, AheadPlan, Deferral, Interrupted, Near, Plan, PoolAccount, Wait,
    Window,
};
pub use start::{account_ref, pool_of, start_choice, start_for, AccountStart, StartInputs, StartReason};

// ------------------------------------------------------------ the record

/// A decision, ready to be written down.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// The session it was about.
    pub session_id: String,
    /// When, epoch milliseconds.
    pub at_ms: i64,
    /// The account that hit the limit.
    pub from: AccountRef,
    /// Where the session went; `from` again when it went nowhere.
    pub to: AccountRef,
    /// Which kind of limit.
    pub class: LimitClass,
    /// `all`, or a model family.
    pub scope: String,
    /// When the limit lifts, epoch milliseconds, when known.
    pub until_ms: Option<i64>,
    /// How many background tasks the switch cut short.
    pub interrupted_tasks: u32,
    /// How it came out.
    pub outcome: RotationOutcome,
    /// What set it off.
    pub trigger: RotationTrigger,
    /// For a move ahead of a limit, the near window's used percent.
    pub used_percent: Option<f64>,
}

/// Where [`RotationLog::note_hand_binding`] keeps its marks, in `kv`.
const HAND_BINDING_SCOPE: &str = "rotation.hand_binding";

/// The rotation decisions, in this instance's database.
///
/// Per instance for the reason the rests are: the process that was moved is
/// this instance's, and so is the session's view of it.
pub struct RotationLog {
    db: Arc<Db>,
}

impl RotationLog {
    /// The log over an open instance database.
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Write one decision down, keeping the newest [`LOG_PER_SESSION`] for its
    /// session. Its id, for [`RotationLog::set_interrupted`].
    pub fn record(&self, decision: &Decision) -> rusqlite::Result<i64> {
        self.db.write(|tx| {
            tx.execute(
                "INSERT INTO session_rotations
                     (session_id, at_ms, from_account, from_label, to_account, to_label,
                      class, scope, until_ms, interrupted_tasks, outcome, trigger_kind, used_percent)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                rusqlite::params![
                    decision.session_id,
                    decision.at_ms,
                    decision.from.id,
                    decision.from.label,
                    decision.to.id,
                    decision.to.label,
                    decision.class.as_str(),
                    decision.scope,
                    decision.until_ms,
                    decision.interrupted_tasks,
                    decision.outcome.as_str(),
                    decision.trigger.as_str(),
                    decision.used_percent,
                ],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "DELETE FROM session_rotations WHERE session_id = ?1 AND id <= (
                     SELECT id FROM session_rotations WHERE session_id = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2
                 )",
                rusqlite::params![decision.session_id, LOG_PER_SESSION],
            )?;
            Ok(id)
        })
    }

    /// Correct how many tasks a switch cut short, once it has actually happened:
    /// a switch that waits for background work only knows at the respawn.
    pub fn set_interrupted(&self, id: i64, interrupted: u32) -> rusqlite::Result<()> {
        self.db.write(|tx| {
            tx.execute("UPDATE session_rotations SET interrupted_tasks = ?2 WHERE id = ?1", (id, interrupted))?;
            Ok(())
        })
    }

    /// A session's newest decision, as the API reports it.
    pub fn latest(&self, session_id: &str) -> Option<SessionRotation> {
        self.history(session_id, 1).pop()
    }

    /// A session's newest `limit` decisions, newest first.
    pub fn history(&self, session_id: &str, limit: usize) -> Vec<SessionRotation> {
        let read = self.db.read(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT at_ms, from_account, from_label, to_account, to_label, class, scope, until_ms, interrupted_tasks, outcome,
                        trigger_kind, used_percent
                   FROM session_rotations
                  WHERE session_id = ?1
                  ORDER BY id DESC
                  LIMIT ?2",
            )?;
            let rows = stmt.query_map((session_id, limit as i64), |row| {
                Ok(SessionRotation {
                    at: iso_ms(row.get(0)?),
                    from: AccountRef {
                        id: row.get(1)?,
                        label: row.get(2)?,
                    },
                    to: AccountRef {
                        id: row.get(3)?,
                        label: row.get(4)?,
                    },
                    class: LimitClass::parse(&row.get::<_, String>(5)?),
                    scope: row.get(6)?,
                    until_at: Nullable(row.get::<_, Option<i64>>(7)?.map(iso_ms)),
                    interrupted_tasks: row.get::<_, i64>(8)?.clamp(0, u32::MAX as i64) as u32,
                    outcome: RotationOutcome::parse(&row.get::<_, String>(9)?),
                    trigger: RotationTrigger::parse(row.get::<_, Option<String>>(10)?.as_deref()),
                    used_percent: row.get::<_, Option<f64>>(11)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        });
        read.unwrap_or_else(|error| {
            tracing::warn!(database = %self.db.path().display(), %error, "cannot read the rotation log");
            Vec::new()
        })
    }

    /// When this session last moved ahead of a limit, epoch milliseconds: the
    /// newest `ahead` decision that switched it, while the log still holds it.
    pub fn last_ahead_ms(&self, session_id: &str) -> Option<i64> {
        let read = self.db.read(|conn| {
            conn.query_row(
                "SELECT max(at_ms) FROM session_rotations
                  WHERE session_id = ?1 AND trigger_kind = 'ahead' AND outcome = 'switched'",
                (session_id,),
                |row| row.get::<_, Option<i64>>(0),
            )
        });
        read.unwrap_or_else(|error| {
            tracing::warn!(database = %self.db.path().display(), %error, "cannot read the rotation log");
            None
        })
    }

    /// Write down that somebody bound `session_id` to an account by hand at
    /// `at_ms` — the binding route, or a message naming an account other than
    /// the bound one. A rotation's own rebinding is not one of these.
    ///
    /// A `kv` row in this instance's database rather than a column on the
    /// binding: the binding table lives in the configuration database, and
    /// this is only ever asked by this instance's drivers, beside its log.
    pub fn note_hand_binding(&self, session_id: &str, at_ms: i64) {
        let written = self
            .db
            .write(|tx| droppen_instance::db::kv_set_in(tx, HAND_BINDING_SCOPE, session_id, &at_ms.to_string()));
        if let Err(error) = written {
            tracing::warn!(session = %session_id, %error, "cannot record a binding made by hand");
        }
    }

    /// When somebody last bound `session_id` to an account by hand, epoch
    /// milliseconds; see [`RotationLog::note_hand_binding`].
    pub fn bound_by_hand_ms(&self, session_id: &str) -> Option<i64> {
        self.db.kv_get(HAND_BINDING_SCOPE, session_id).and_then(|raw| raw.parse::<i64>().ok())
    }

    /// Whether a decision with this id is still in the log. Tests only.
    #[cfg(test)]
    fn contains(&self, id: i64) -> bool {
        use rusqlite::OptionalExtension;
        self.db
            .read(|conn| {
                conn.query_row("SELECT id FROM session_rotations WHERE id = ?1", (id,), |row| row.get::<_, i64>(0))
                    .optional()
            })
            .ok()
            .flatten()
            .is_some()
    }
}

#[cfg(test)]
mod stuck_notice_tests;
#[cfg(test)]
mod tests;
