//! Structured audit log for local agent-bus write operations (`agent_audit_log`).

use super::Db;

/// KV scope for agent-spawned session lineage (`<source>/<id>` -> JSON metadata).
pub const AGENT_META: &str = super::kv::scope::AGENT_META;
/// Maximum age of retained audit rows (30 days in milliseconds).
pub const AGENT_AUDIT_KEEP_FOR_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Maximum number of audit rows retained per instance database.
pub const AGENT_AUDIT_MAX_ROWS: i64 = 10_000;

/// One agent-bus write action to append to `agent_audit_log`.
#[derive(Debug, Clone, Copy)]
pub struct NewAgentAudit<'a> {
    /// Timestamp in epoch milliseconds.
    pub created_ms: i64,
    /// Calling session ref (`<source>/<id>`).
    pub caller_ref: &'a str,
    /// Operation name (`start_session`, `send_message`, `answer_permission`, `answer_question`).
    pub action: &'a str,
    /// Target session ref (`<source>/<id>`), when applicable.
    pub target_ref: Option<&'a str>,
    /// Permission or question request id, when applicable.
    pub request_id: Option<&'a str>,
    /// Short human-readable summary of the action.
    pub summary: &'a str,
    /// Caller-supplied justification, when applicable.
    pub reason: Option<&'a str>,
    /// Lower-case hex SHA-256 digest of the action payload.
    pub content_sha256: &'a str,
}

/// One persisted row from `agent_audit_log`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentAuditEntry {
    /// Monotonic row id.
    pub id: i64,
    /// Timestamp in epoch milliseconds.
    pub created_ms: i64,
    /// Calling session ref (`<source>/<id>`).
    pub caller_ref: String,
    /// Operation name.
    pub action: String,
    /// Target session ref, if any.
    pub target_ref: Option<String>,
    /// Permission or question request id, if any.
    pub request_id: Option<String>,
    /// Short human-readable summary.
    pub summary: String,
    /// Caller-supplied reason, if any.
    pub reason: Option<String>,
    /// Lower-case hex SHA-256 digest of the action payload.
    pub content_sha256: String,
}

fn audit_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentAuditEntry> {
    Ok(AgentAuditEntry {
        id: row.get(0)?,
        created_ms: row.get(1)?,
        caller_ref: row.get(2)?,
        action: row.get(3)?,
        target_ref: row.get(4)?,
        request_id: row.get(5)?,
        summary: row.get(6)?,
        reason: row.get(7)?,
        content_sha256: row.get(8)?,
    })
}

fn prune_in(tx: &rusqlite::Transaction<'_>, now_ms: i64, max_rows: i64) -> rusqlite::Result<()> {
    let cutoff = now_ms.saturating_sub(AGENT_AUDIT_KEEP_FOR_MS);
    tx.execute("DELETE FROM agent_audit_log WHERE created_ms < ?1", [cutoff])?;
    tx.execute(
        "DELETE FROM agent_audit_log
          WHERE id <= COALESCE(
              (SELECT id FROM agent_audit_log ORDER BY id DESC LIMIT 1 OFFSET ?1),
              -1
          )",
        [max_rows],
    )?;
    Ok(())
}

impl Db {
    /// Append one agent-bus write action and enforce bounded retention.
    pub fn record_agent_audit(&self, entry: &NewAgentAudit<'_>) {
        self.commit("an agent audit entry", |tx| {
            tx.execute(
                "INSERT INTO agent_audit_log
                     (created_ms, caller_ref, action, target_ref, request_id, summary, reason, content_sha256)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    entry.created_ms,
                    entry.caller_ref,
                    entry.action,
                    entry.target_ref,
                    entry.request_id,
                    entry.summary,
                    entry.reason,
                    entry.content_sha256,
                ],
            )?;
            prune_in(tx, entry.created_ms, AGENT_AUDIT_MAX_ROWS)?;
            Ok(())
        });
    }

    /// Prune audit rows older than [`AGENT_AUDIT_KEEP_FOR_MS`] or beyond [`AGENT_AUDIT_MAX_ROWS`].
    pub fn prune_agent_audit(&self, now_ms: i64) {
        self.commit("the agent audit prune", |tx| prune_in(tx, now_ms, AGENT_AUDIT_MAX_ROWS));
    }

    /// Read recent audit rows, newest first, optionally filtered by `target_ref`.
    pub fn list_agent_audit(&self, target_ref: Option<&str>, limit: usize) -> Vec<AgentAuditEntry> {
        let cap = limit.clamp(1, 1_000) as i64;
        self.read(|conn| match target_ref {
            Some(target) => {
                let mut stmt = conn.prepare(
                    "SELECT id, created_ms, caller_ref, action, target_ref, request_id, summary, reason, content_sha256
                       FROM agent_audit_log
                      WHERE target_ref = ?1
                      ORDER BY created_ms DESC, id DESC
                      LIMIT ?2",
                )?;
                let rows = stmt.query_map(rusqlite::params![target, cap], audit_row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            }
            None => {
                let mut stmt = conn.prepare(
                    "SELECT id, created_ms, caller_ref, action, target_ref, request_id, summary, reason, content_sha256
                       FROM agent_audit_log
                      ORDER BY created_ms DESC, id DESC
                      LIMIT ?1",
                )?;
                let rows = stmt.query_map([cap], audit_row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            }
        })
        .unwrap_or_default()
    }

    /// When `caller_ref` last recorded one of `actions`, epoch milliseconds;
    /// `None` when it never did within the retained log.
    pub fn last_agent_action_ms(&self, caller_ref: &str, actions: &[&str]) -> Option<i64> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT action, MAX(created_ms) FROM agent_audit_log WHERE caller_ref = ?1 GROUP BY action",
            )?;
            let rows = stmt.query_map([caller_ref], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
            Ok(rows
                .filter_map(Result::ok)
                .filter(|(action, _)| actions.contains(&action.as_str()))
                .map(|(_, at)| at)
                .max())
        })
        .ok()
        .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_rows_round_trip_filter_by_target_and_prune_by_age() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(dir.path().join("state.db"));

        let old_ms = 1_000;
        let now_ms = old_ms + AGENT_AUDIT_KEEP_FOR_MS + 5_000;

        db.record_agent_audit(&NewAgentAudit {
            created_ms: old_ms,
            caller_ref: "claude/boss",
            action: "start_session",
            target_ref: Some("claude/old"),
            request_id: None,
            summary: "old start",
            reason: None,
            content_sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        });
        assert_eq!(db.list_agent_audit(None, 10).len(), 1);

        // Recording a row past the 30-day window prunes the expired row.
        db.record_agent_audit(&NewAgentAudit {
            created_ms: now_ms,
            caller_ref: "claude/boss",
            action: "answer_permission",
            target_ref: Some("claude/worker-1"),
            request_id: Some("req-1"),
            summary: "allowed Bash",
            reason: Some("safe test command"),
            content_sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        });
        db.record_agent_audit(&NewAgentAudit {
            created_ms: now_ms + 1,
            caller_ref: "claude/boss",
            action: "send_message",
            target_ref: Some("claude/worker-2"),
            request_id: None,
            summary: "pinged worker-2",
            reason: None,
            content_sha256: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
        });

        let all = db.list_agent_audit(None, 10);
        assert_eq!(all.len(), 2, "expired row pruned");
        assert_eq!(all[0].action, "send_message");
        assert_eq!(all[1].action, "answer_permission");
        assert_eq!(all[1].request_id.as_deref(), Some("req-1"));
        assert_eq!(all[1].reason.as_deref(), Some("safe test command"));

        let filtered = db.list_agent_audit(Some("claude/worker-1"), 10);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].summary, "allowed Bash");
    }

    #[test]
    fn the_last_action_of_a_caller_is_found_among_the_named_ones() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(dir.path().join("state.db"));
        for (at, caller, action) in [
            (10, "claude/a", "send_message"),
            (30, "claude/a", "subscribe_status"),
            (20, "claude/a", "start_session"),
            (40, "claude/b", "send_message"),
        ] {
            db.record_agent_audit(&NewAgentAudit {
                created_ms: 1_000_000 + at,
                caller_ref: caller,
                action,
                target_ref: None,
                request_id: None,
                summary: "",
                reason: None,
                content_sha256: "00",
            });
        }
        let sending = ["send_message", "start_session"];
        assert_eq!(db.last_agent_action_ms("claude/a", &sending), Some(1_000_020));
        assert_eq!(db.last_agent_action_ms("claude/a", &["send_message"]), Some(1_000_010));
        assert_eq!(db.last_agent_action_ms("claude/c", &sending), None);
    }

    #[test]
    fn audit_prune_enforces_row_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(dir.path().join("state.db"));

        db.commit("seed rows", |tx| {
            for i in 0..10 {
                tx.execute(
                    "INSERT INTO agent_audit_log
                         (created_ms, caller_ref, action, target_ref, request_id, summary, reason, content_sha256)
                     VALUES (?1, 'claude/a', 'send_message', 'claude/b', NULL, ?2, NULL, '00')",
                    rusqlite::params![1_000_000 + i, format!("msg {i}")],
                )?;
            }
            prune_in(tx, 1_000_100, 3)?;
            Ok(())
        });

        let remaining = db.list_agent_audit(None, 20);
        assert_eq!(remaining.len(), 3);
        assert_eq!(remaining[0].summary, "msg 9");
        assert_eq!(remaining[2].summary, "msg 7");
    }
}
