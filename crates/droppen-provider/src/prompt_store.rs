//! Shared SQLite persistence for pending interactive session prompts
//! (`session_permissions` and `session_questions`).

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde_json::Value;

use droppen_instance::db::{Db, PruneGate};

/// How long a settled prompt row is kept.
pub const KEEP_FOR_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Most prompt rows carried in one session's state.
pub const RECENT_CAP: usize = 20;
/// How often the prune runs, at most.
const PRUNE_EVERY_MS: i64 = 10 * 60 * 1000;

/// Delivery payload, actor, and timestamp recorded when settling a prompt.
#[derive(Debug, Clone, Copy)]
pub struct Resolution<'a> {
    /// Protocol response written for this decision, kept for restart replay.
    pub delivery: Option<&'a Value>,
    /// User who answered or dismissed the prompt, when known.
    pub by: Option<&'a str>,
    /// Decision timestamp in epoch milliseconds.
    pub now: i64,
}

/// Compare-and-set state transition and recorded decision for a prompt row.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Transition<'a> {
    pub(crate) from_states: &'a [&'a str],
    pub(crate) to: &'a str,
    pub(crate) decision: Option<&'a str>,
    pub(crate) is_decided: bool,
}

/// Schema descriptor for one SQLite prompt table.
#[derive(Clone, Copy)]
pub(crate) struct PromptTable<Row> {
    pub(crate) table: &'static str,
    pub(crate) columns: &'static str,
    pub(crate) decision_col: &'static str,
    pub(crate) kind_singular: &'static str,
    pub(crate) kind_plural: &'static str,
    pub(crate) prune_label: &'static str,
    pub(crate) row: fn(&rusqlite::Row<'_>) -> rusqlite::Result<Row>,
}

/// Generic SQLite store over an instance database for a prompt table.
pub(crate) struct PromptStore<Row> {
    db: Arc<Db>,
    prune_gate: PruneGate,
    table: PromptTable<Row>,
}

impl<Row> fmt::Debug for PromptStore<Row> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PromptStore")
            .field("table", &self.table.table)
            .field("db", &self.db)
            .finish()
    }
}

impl<Row> PromptStore<Row> {
    pub(crate) fn new(db: Arc<Db>, table: PromptTable<Row>) -> Self {
        Self {
            db,
            prune_gate: PruneGate::new(PRUNE_EVERY_MS),
            table,
        }
    }

    pub(crate) fn db(&self) -> &Db {
        &self.db
    }

    pub(crate) fn get(&self, request_id: &str) -> Option<Row> {
        let sql = format!("SELECT {} FROM {} WHERE request_id = ?1", self.table.columns, self.table.table);
        self.db
            .read(|conn| conn.query_row(&sql, [request_id], self.table.row).optional())
            .ok()
            .flatten()
    }

    pub(crate) fn resolve(
        &self,
        request_id: &str,
        transition: Transition<'_>,
        resolution: Resolution<'_>,
    ) -> Result<Row, Option<Box<Row>>> {
        // State names are internal enum words, never caller input.
        let from = transition
            .from_states
            .iter()
            .map(|state| format!("'{state}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "UPDATE {table}
                SET state = ?2,
                    {decision_col} = COALESCE(?3, {decision_col}),
                    delivery = COALESCE(?4, delivery),
                    answered_by = CASE WHEN ?6 THEN ?5 ELSE answered_by END,
                    answered_ms = CASE WHEN ?6 THEN ?7 ELSE answered_ms END,
                    updated_ms = ?7
              WHERE request_id = ?1 AND state IN ({from})",
            table = self.table.table,
            decision_col = self.table.decision_col,
        );
        let delivery = resolution.delivery.map(Value::to_string);
        let changed = self.db.write(|tx| {
            tx.execute(
                &sql,
                rusqlite::params![
                    request_id,
                    transition.to,
                    transition.decision,
                    delivery,
                    resolution.by,
                    transition.is_decided,
                    resolution.now
                ],
            )
        });
        match changed {
            Ok(1) => self.get(request_id).ok_or(None),
            Ok(_) => Err(self.get(request_id).map(Box::new)),
            Err(error) => {
                tracing::warn!(
                    path = %self.db.path().display(),
                    request_id,
                    %error,
                    kind = self.table.kind_singular,
                    "cannot record a prompt decision"
                );
                Err(self.get(request_id).map(Box::new))
            }
        }
    }

    pub(crate) fn rewind(&self, request_id: &str, from: &str, to: &str, now: i64) -> bool {
        let sql = format!(
            "UPDATE {table}
                SET state = ?3, {decision_col} = NULL, delivery = NULL, answered_by = NULL, answered_ms = NULL, updated_ms = ?4
              WHERE request_id = ?1 AND state = ?2",
            table = self.table.table,
            decision_col = self.table.decision_col,
        );
        let rewound = self
            .db
            .write(|tx| tx.execute(&sql, rusqlite::params![request_id, from, to, now]));
        matches!(rewound, Ok(1))
    }

    pub(crate) fn pending_for(&self, session: &str) -> Vec<Row> {
        let sql = format!(
            "SELECT {columns} FROM {table}
              WHERE session_id = ?1 AND state = 'pending' ORDER BY created_ms, request_id",
            columns = self.table.columns,
            table = self.table.table,
        );
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt.query_map([session], self.table.row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
    }

    pub(crate) fn all_pending(&self) -> Vec<Row> {
        let sql = format!(
            "SELECT {columns} FROM {table}
              WHERE state = 'pending' ORDER BY created_ms ASC, request_id ASC",
            columns = self.table.columns,
            table = self.table.table,
        );
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt.query_map([], self.table.row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
    }

    pub(crate) fn close_unheld(&self, held: &HashSet<String>, to: &str, now: i64) -> usize {
        let sql = format!("SELECT request_id, session_id FROM {} WHERE state = 'pending'", self.table.table);
        let pending: Vec<(String, String)> = self
            .db
            .read(|conn| {
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default();
        pending
            .into_iter()
            .filter(|(_, session)| !held.contains(session))
            .filter(|(request_id, _)| {
                self.resolve(
                    request_id,
                    Transition {
                        from_states: &["pending"],
                        to,
                        decision: None,
                        is_decided: false,
                    },
                    Resolution {
                        delivery: None,
                        by: None,
                        now,
                    },
                )
                .is_ok()
            })
            .count()
    }

    pub(crate) fn recent_for_session(&self, session: &str, now: i64) -> Vec<Row> {
        let sql = format!(
            "SELECT {columns} FROM {table}
              WHERE session_id = ?1 AND (state = 'pending' OR created_ms >= ?2)
              ORDER BY created_ms DESC, request_id DESC
              LIMIT ?3",
            columns = self.table.columns,
            table = self.table.table,
        );
        let read = self.db.read(|conn| {
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(rusqlite::params![session, now - KEEP_FOR_MS, RECENT_CAP as i64], self.table.row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        });
        match read {
            Ok(mut rows) => {
                rows.reverse();
                rows
            }
            Err(error) => {
                tracing::warn!(
                    path = %self.db.path().display(),
                    %error,
                    kind = self.table.kind_plural,
                    "cannot read a session's prompts"
                );
                Vec::new()
            }
        }
    }

    pub(crate) fn prune(&self, now: i64) {
        let sql = format!(
            "DELETE FROM {} WHERE created_ms < ?1 AND state != 'pending'",
            self.table.table
        );
        self.db.commit(self.table.prune_label, |tx| {
            tx.execute(&sql, [now - KEEP_FOR_MS])?;
            Ok(())
        });
    }

    pub(crate) fn prune_now_and_then(&self, now: i64) {
        if self.prune_gate.due(now) {
            self.prune(now);
        }
    }
}
