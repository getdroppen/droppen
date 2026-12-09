//! Instance-scoped extra MCP server rows (`mcp_servers` table).
//!
//! Low-level SQLite persistence only; schema validation, patch semantics,
//! redaction, and API mapping live in `droppen-drive::mcp`.

use std::collections::BTreeMap;

use rusqlite::OptionalExtension;

use super::Db;

impl Db {
    /// Every stored MCP server row in `id` order (`id -> raw JSON payload`),
    /// returning database errors instead of silently degrading to an empty map.
    pub fn try_list_mcp_server_rows(&self) -> rusqlite::Result<BTreeMap<String, String>> {
        self.read(|conn| {
            let mut stmt = conn.prepare_cached("SELECT id, payload FROM mcp_servers ORDER BY id")?;
            let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
            let mut out = BTreeMap::new();
            for row in rows {
                let (id, payload) = row?;
                out.insert(id, payload);
            }
            Ok(out)
        })
    }

    /// Every stored MCP server row in `id` order (`id -> raw JSON payload`).
    pub fn list_mcp_server_rows(&self) -> BTreeMap<String, String> {
        self.try_list_mcp_server_rows().unwrap_or_else(|error| {
            tracing::error!(database = %self.path().display(), %error, "cannot read mcp_servers from the state database");
            BTreeMap::new()
        })
    }

    /// One stored MCP server payload by `id`, returning database errors to the caller.
    pub fn try_get_mcp_server_row(&self, id: &str) -> rusqlite::Result<Option<String>> {
        self.read(|conn| {
            let mut stmt = conn.prepare_cached("SELECT payload FROM mcp_servers WHERE id = ?1")?;
            stmt.query_row([id], |row| row.get::<_, String>(0)).optional()
        })
    }

    /// One stored MCP server payload by `id`, or `None`.
    pub fn get_mcp_server_row(&self, id: &str) -> Option<String> {
        self.try_get_mcp_server_row(id).ok().flatten()
    }

    /// Insert or replace one MCP server payload atomically.
    pub fn put_mcp_server_row(&self, id: &str, payload: &str) -> rusqlite::Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO mcp_servers (id, payload, updated_at)
                 VALUES (?1, ?2, unixepoch())
                 ON CONFLICT(id) DO UPDATE SET
                     payload = excluded.payload,
                     updated_at = unixepoch()",
                (id, payload),
            )?;
            Ok(())
        })
    }

    /// Delete one MCP server row by `id`. Returns `true` when a row was removed.
    pub fn delete_mcp_server_row(&self, id: &str) -> rusqlite::Result<bool> {
        self.write(|tx| Ok(tx.execute("DELETE FROM mcp_servers WHERE id = ?1", [id])? > 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_server_rows_round_trip_in_sorted_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.db");
        let db = Db::open(&path);

        assert!(db.list_mcp_server_rows().is_empty());
        assert_eq!(db.get_mcp_server_row("example-memory"), None);

        db.put_mcp_server_row("zeta", r#"{"name":"Zeta"}"#).expect("put zeta");
        db.put_mcp_server_row("alpha", r#"{"name":"Alpha"}"#).expect("put alpha");
        assert_eq!(db.get_mcp_server_row("alpha").as_deref(), Some(r#"{"name":"Alpha"}"#));

        let keys: Vec<String> = db.list_mcp_server_rows().into_keys().collect();
        assert_eq!(keys, vec!["alpha".to_string(), "zeta".to_string()]);

        db.put_mcp_server_row("alpha", r#"{"name":"Alpha Updated"}"#).expect("update alpha");
        assert_eq!(db.get_mcp_server_row("alpha").as_deref(), Some(r#"{"name":"Alpha Updated"}"#));

        assert!(db.delete_mcp_server_row("alpha").expect("delete"));
        assert!(!db.delete_mcp_server_row("alpha").expect("delete again"));
        assert_eq!(db.get_mcp_server_row("alpha"), None);
        assert_eq!(db.list_mcp_server_rows().len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "instance_db keeps 0600 permissions");
        }
    }
}
