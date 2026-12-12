//! Instance-scoped speech-to-text provider rows (`voice_providers` table) and
//! which of them voice input uses by default (`kv`, [`scope::VOICE`]).
//!
//! Low-level SQLite persistence only; validation, patch semantics and the
//! key-free API view live in `droppen-drive::voice`. A row and the default
//! that names it change in one transaction, so the default never names a row
//! that is gone and a new row never lands without the default it set.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension};

use super::Db;
use super::kv::{kv_remove_in, kv_set_in, scope};

/// The `kv` key under [`scope::VOICE`] that holds the default provider's id.
const DEFAULT_KEY: &str = "default";

/// Every provider row and the default, read in one snapshot
/// ([`Db::try_voice_provider_rows`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceProviderRows {
    /// Provider rows in `id` order (`id -> raw JSON payload`).
    pub rows: BTreeMap<String, String>,
    /// The id the default row stores, whether or not a row by that id exists.
    pub default: Option<String>,
}

/// Every provider row as `conn` sees it, in `id` order.
fn rows_of(conn: &Connection) -> rusqlite::Result<BTreeMap<String, String>> {
    let mut stmt = conn.prepare_cached("SELECT id, payload FROM voice_providers ORDER BY id")?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    rows.collect()
}

/// The default provider's id as `conn` sees it.
fn default_of(conn: &Connection) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM kv WHERE scope = ?1 AND key = ?2", (scope::VOICE, DEFAULT_KEY), |row| {
        row.get::<_, String>(0)
    })
    .optional()
}

/// Whether a provider row `id` exists as `conn` sees it.
fn exists_in(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT 1 FROM voice_providers WHERE id = ?1", [id], |_| Ok(()))
        .optional()
        .map(|found| found.is_some())
}

impl Db {
    /// Every stored provider row in `id` order (`id -> raw JSON payload`),
    /// returning database errors instead of degrading to an empty map.
    pub fn try_list_voice_provider_rows(&self) -> rusqlite::Result<BTreeMap<String, String>> {
        self.read(rows_of)
    }

    /// Every stored provider row and the default, in one read transaction so
    /// the two agree even while another connection writes.
    pub fn try_voice_provider_rows(&self) -> rusqlite::Result<VoiceProviderRows> {
        self.read(|conn| {
            let tx = conn.unchecked_transaction()?;
            let snapshot = VoiceProviderRows {
                rows: rows_of(&tx)?,
                default: default_of(&tx)?,
            };
            tx.commit()?;
            Ok(snapshot)
        })
    }

    /// Insert or replace one provider payload; with `make_default` it also
    /// becomes the default, in the same transaction.
    pub fn put_voice_provider_row(&self, id: &str, payload: &str, make_default: bool) -> rusqlite::Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO voice_providers (id, payload, updated_at)
                 VALUES (?1, ?2, unixepoch())
                 ON CONFLICT(id) DO UPDATE SET
                     payload = excluded.payload,
                     updated_at = unixepoch()",
                (id, payload),
            )?;
            if make_default {
                kv_set_in(tx, scope::VOICE, DEFAULT_KEY, id)?;
            }
            Ok(())
        })
    }

    /// Delete one provider row. When it was the default, `successor` becomes
    /// the default if that row exists, else there is no default; both in the
    /// same transaction. `true` when a row was removed.
    pub fn delete_voice_provider_row(&self, id: &str, successor: Option<&str>) -> rusqlite::Result<bool> {
        self.write_immediate(|tx| {
            if tx.execute("DELETE FROM voice_providers WHERE id = ?1", [id])? == 0 {
                return Ok(false);
            }
            if default_of(tx)?.as_deref() == Some(id) {
                match successor.filter(|next| *next != id) {
                    Some(next) if exists_in(tx, next)? => kv_set_in(tx, scope::VOICE, DEFAULT_KEY, next)?,
                    _ => kv_remove_in(tx, scope::VOICE, DEFAULT_KEY)?,
                }
            }
            Ok(true)
        })
    }

    /// Make the provider `id` the default. `false`, and nothing written, when
    /// there is no such row.
    pub fn set_voice_default(&self, id: &str) -> rusqlite::Result<bool> {
        self.write_immediate(|tx| {
            if !exists_in(tx, id)? {
                return Ok(false);
            }
            kv_set_in(tx, scope::VOICE, DEFAULT_KEY, id)?;
            Ok(true)
        })
    }
}

#[cfg(test)]
mod tests;
