//! Persistent stable `@agentName` identity per owned session.
//!
//! Claude Code derives a fresh ephemeral peer name in `<root>/sessions/<pid>.json`
//! on every process start (`<dir>-<2 hex>`), and that registration disappears as
//! soon as the process exits. Because a directory's derived namespace only has
//! 256 values, accumulating historical aliases across cold `--resume` cycles
//! quickly fills the namespace and causes `409 Conflict` regressions on active
//! `@name` deliveries.
//!
//! Instead, each owned session keeps **one** canonical stable name (`primary`)
//! persisted in `scope::SESSION_AGENT_NAMES`:
//!
//! * Only verified Droppen-spawned residents (matching `cli_pid` and process
//!   start token in the `runs` journal) may seed a session's stable name.
//! * On first write, an existing legacy `agent-meta.agent_name` is preferred as
//!   the seed so pre-upgrade sessions keep their display name without jumping.
//! * If another session already owns the same canonical name, the new session
//!   receives a deterministic `<base>-<id_prefix>` suffix inside the same SQLite
//!   write transaction so two sessions never claim identical stable names.
//! * While a resident is running, its current live `<pid>.json` name is also
//!   addressable as a live alias when it does not collide with another
//!   session's canonical stable name (`unique canonical hit > unique live hit > 409`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use droppen_instance::db::{scope, Db};
use droppen_instance::paths::Paths;

use crate::reference::local_key;
use crate::Source;

/// Maximum length (in Unicode scalar values) accepted for an agent name.
const MAX_AGENT_NAME_CHARS: usize = 128;

/// Persisted canonical `@agentName` identity for one owned session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAgentNames {
    /// Stable canonical agent name for this session across exits and cold
    /// resumes on the Droppen agent bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
}

impl StoredAgentNames {
    /// The canonical stable agent name for this session, if one has been recorded.
    pub fn primary(&self) -> Option<&str> {
        self.primary.as_deref().filter(|s| !s.is_empty())
    }

    /// Whether `name` (without a leading `@`) matches this session's canonical
    /// stable name.
    pub fn matches(&self, name: &str) -> bool {
        !name.is_empty() && self.primary() == Some(name)
    }
}

/// Whether `name` is syntactically safe and valid as an `@agentName`.
///
/// Rejects empty, overly long, control, whitespace, path-separator, `@`, and
/// shell/XML metacharacter strings so malformed or spoofed registrations are
/// never accepted or persisted.
pub fn is_valid_agent_name(name: &str) -> bool {
    if name.is_empty() || name.chars().count() > MAX_AGENT_NAME_CHARS {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_alphanumeric() {
        return false;
    }
    chars.all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

/// Process-local memo of `(instance_db, key)` pairs that already have a
/// persisted canonical `primary` name, so repeated session-list polls do zero
/// SQLite writes once a session has been recorded.
static OBSERVED: LazyLock<Mutex<HashSet<(PathBuf, String)>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn db(paths: &Paths) -> std::sync::Arc<Db> {
    droppen_instance::db::at(paths.instance_db())
}

/// Build a unique canonical name from `base` given the set of `taken` canonical
/// names owned by other sessions.
fn disambiguate(base: &str, session_id: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(base) {
        return base.to_string();
    }
    let id_token: String = session_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    for width in [4usize, 6, 8, 12, id_token.len()] {
        if width == 0 || width > id_token.len() {
            continue;
        }
        let suffix = &id_token[..width];
        let candidate = join_with_suffix(base, suffix);
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    for n in 2u32.. {
        let suffix = n.to_string();
        let candidate = join_with_suffix(base, &suffix);
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!("unbounded counter always finds a free suffix")
}

/// Join `base` and `-{suffix}` while staying within [`MAX_AGENT_NAME_CHARS`].
fn join_with_suffix(base: &str, suffix: &str) -> String {
    let suffix_chars = suffix.chars().count() + 1; // '-' + suffix
    let max_base = MAX_AGENT_NAME_CHARS.saturating_sub(suffix_chars);
    let prefix: String = base.chars().take(max_base).collect();
    let trimmed = prefix.trim_end_matches(['-', '_', '.']);
    let head = if trimmed.is_empty() { "agent" } else { trimmed };
    format!("{head}-{suffix}")
}

/// Record a verified live agent name observed for `(source, id)`.
///
/// Sets the session's canonical stable `primary` name once inside an atomic
/// SQLite transaction; subsequent observations for the same session are no-ops
/// so repeated cold `--resume` peer-name rotations never accumulate aliases.
pub fn observe(paths: &Paths, source: Source, id: &str, name: &str) {
    observe_with_seed(paths, source, id, name, None);
}

/// Like [`observe`], preferring `legacy_seed` (for example a pre-upgrade
/// `agent-meta.agent_name`) when initializing a session that has no persisted
/// canonical name yet so its display name does not jump on upgrade.
pub fn observe_with_seed(paths: &Paths, source: Source, id: &str, name: &str, legacy_seed: Option<&str>) {
    let seed = legacy_seed.map(str::trim).filter(|s| is_valid_agent_name(s));
    let candidate = name.trim();
    let base = match seed {
        Some(seed) => seed,
        None if is_valid_agent_name(candidate) => candidate,
        None => return,
    };

    let key = local_key(source, id);
    let cache_key = (paths.instance_db(), key.clone());
    if let Ok(cache) = OBSERVED.lock() {
        if cache.contains(&cache_key) {
            return;
        }
    }

    let store = db(paths);
    let recorded = store.write(|tx| {
        let existing_raw: Option<String> = tx
            .query_row(
                "SELECT value FROM kv WHERE scope = ?1 AND key = ?2",
                (scope::SESSION_AGENT_NAMES, &key),
                |row| row.get(0),
            )
            .ok();
        if let Some(raw) = existing_raw {
            if let Ok(stored) = serde_json::from_str::<StoredAgentNames>(&raw) {
                if stored.primary().is_some() {
                    return Ok(true);
                }
            }
        }

        let mut taken: HashSet<String> = HashSet::new();
        {
            let mut stmt = tx.prepare("SELECT key, value FROM kv WHERE scope = ?1 AND key != ?2")?;
            let mut rows = stmt.query((scope::SESSION_AGENT_NAMES, &key))?;
            while let Some(row) = rows.next()? {
                let raw: String = row.get(1)?;
                if let Ok(other) = serde_json::from_str::<StoredAgentNames>(&raw) {
                    if let Some(primary) = other.primary() {
                        taken.insert(primary.to_string());
                    }
                }
            }
        }
        // For new sessions (no legacy `agent-meta` seed), also reserve
        // `scope::AGENT_META.agentName` values for pre-upgrade sessions that
        // have not yet been migrated into `SESSION_AGENT_NAMES` so a new
        // session cannot steal an unobserved legacy session's name.
        // When `seed.is_some()` (a legacy session migrating its own meta name),
        // only already-claimed `SESSION_AGENT_NAMES` rows count as taken so
        // when two pre-upgrade sessions shared a duplicate meta name the first
        // one migrated keeps the unsuffixed name instead of both jumping.
        if seed.is_none() {
            let mut stmt = tx.prepare("SELECT key, value FROM kv WHERE scope = ?1 AND key != ?2")?;
            let mut rows = stmt.query((scope::AGENT_META, &key))?;
            while let Some(row) = rows.next()? {
                let raw: String = row.get(1)?;
                if let Ok(meta) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(legacy_name) = meta
                        .get("agentName")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        taken.insert(legacy_name.to_string());
                    }
                }
            }
        }

        let chosen = disambiguate(base, id, &taken);
        let stored = StoredAgentNames { primary: Some(chosen) };
        let encoded = match serde_json::to_string(&stored) {
            Ok(encoded) => encoded,
            Err(error) => {
                tracing::warn!(session = %key, %error, "cannot encode persisted agent name");
                return Ok(false);
            }
        };
        tx.execute(
            "INSERT INTO kv (scope, key, value) VALUES (?1, ?2, ?3)
             ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value",
            (scope::SESSION_AGENT_NAMES, &key, &encoded),
        )?;
        Ok(true)
    });

    match recorded {
        Ok(true) => {
            if let Ok(mut cache) = OBSERVED.lock() {
                if cache.len() >= 4096 {
                    cache.clear();
                }
                cache.insert(cache_key);
            }
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(session = %key, %error, "cannot persist canonical agent name");
        }
    }
}

/// Read persisted canonical agent name for `(source, id)`.
pub fn get(paths: &Paths, source: Source, id: &str) -> Option<StoredAgentNames> {
    let raw = db(paths).kv_get(scope::SESSION_AGENT_NAMES, &local_key(source, id))?;
    serde_json::from_str(&raw).ok()
}

/// Read all persisted session agent names for this instance, keyed by `<source>/<id>`.
pub fn all(paths: &Paths) -> HashMap<String, StoredAgentNames> {
    db(paths)
        .kv_scope(scope::SESSION_AGENT_NAMES)
        .into_iter()
        .filter_map(|(key, raw)| serde_json::from_str(&raw).ok().map(|names| (key, names)))
        .collect()
}

/// Delete persisted agent names for a session that has been purged or removed.
pub fn forget(paths: &Paths, source: Source, id: &str) {
    let key = local_key(source, id);
    db(paths).kv_remove(scope::SESSION_AGENT_NAMES, &key);
    if let Ok(mut cache) = OBSERVED.lock() {
        cache.remove(&(paths.instance_db(), key));
    }
}

/// Delete specific persisted agent-name keys (`<source>/<id>`) that the caller
/// has confirmed are orphaned. Returns how many rows were removed.
pub fn delete_keys(paths: &Paths, keys: &[String]) -> usize {
    if keys.is_empty() {
        return 0;
    }
    let store = db(paths);
    let removed = store
        .write(|tx| {
            let mut deleted = 0usize;
            for key in keys {
                deleted += tx.execute(
                    "DELETE FROM kv WHERE scope = ?1 AND key = ?2",
                    (scope::SESSION_AGENT_NAMES, key),
                )?;
            }
            Ok(deleted)
        })
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot delete orphan agent-name rows");
            0
        });
    if let Ok(mut cache) = OBSERVED.lock() {
        let db_path = paths.instance_db();
        for key in keys {
            cache.remove(&(db_path.clone(), key.clone()));
        }
    }
    removed
}

/// Remove persisted agent-name rows whose session key (`<source>/<id>`) is not
/// in `keep` (for sessions whose transcripts no longer exist on disk), leaving
/// rows for sources absent from `checked_sources` untouched.
///
/// Returns how many orphan rows were deleted.
pub fn prune_orphans(paths: &Paths, keep: &HashSet<String>, checked_sources: &HashSet<Source>) -> usize {
    if checked_sources.is_empty() {
        return 0;
    }
    let store = db(paths);
    let keys: Vec<String> = store
        .kv_scope(scope::SESSION_AGENT_NAMES)
        .into_keys()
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
    delete_keys(paths, &keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_stays_stable_across_resumes_without_accumulating_aliases() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        observe(&paths, Source::Claude, "s1", "droppen-a5");
        let first = get(&paths, Source::Claude, "s1").expect("stored");
        assert_eq!(first.primary(), Some("droppen-a5"));
        assert!(first.matches("droppen-a5"));

        // Observing subsequent post-resume CLI derived names does NOT overwrite
        // `primary` and does NOT hoard historical aliases.
        observe(&paths, Source::Claude, "s1", "droppen-86");
        observe(&paths, Source::Claude, "s1", "droppen-f4");
        let after = get(&paths, Source::Claude, "s1").expect("stored");
        assert_eq!(after.primary(), Some("droppen-a5"), "primary must stay stable");
        assert!(after.matches("droppen-a5"));
        assert!(!after.matches("droppen-86"), "historical derived names are not permanently hoarded");
        assert!(!after.matches("droppen-f4"));

        assert_eq!(all(&paths).get("claude/s1"), Some(&after));

        forget(&paths, Source::Claude, "s1");
        assert_eq!(get(&paths, Source::Claude, "s1"), None);
    }

    #[test]
    fn colliding_derived_names_get_distinct_stable_canonical_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        observe(&paths, Source::Claude, "11111111-aaaa-4bbb-8ccc-000000000001", "droppen-2b");
        observe(&paths, Source::Claude, "a1b2c3d4-eeee-4fff-8000-000000000002", "droppen-2b");

        let first = get(&paths, Source::Claude, "11111111-aaaa-4bbb-8ccc-000000000001").expect("s1");
        let second = get(&paths, Source::Claude, "a1b2c3d4-eeee-4fff-8000-000000000002").expect("s2");
        assert_eq!(first.primary(), Some("droppen-2b"));
        assert_eq!(second.primary(), Some("droppen-2b-a1b2"));
        assert_ne!(first.primary(), second.primary());
    }

    #[test]
    fn legacy_meta_seed_prevents_display_name_jump_on_upgrade() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        observe_with_seed(&paths, Source::Claude, "legacy-1", "droppen-99", Some("droppen-a5"));
        let stored = get(&paths, Source::Claude, "legacy-1").expect("stored");
        assert_eq!(stored.primary(), Some("droppen-a5"), "legacy meta name seeds primary");
    }

    #[test]
    fn legacy_agent_meta_names_are_reserved_in_taken_set() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        // Pre-upgrade session has only `scope::AGENT_META` (`agentName`) and
        // has not yet been observed into `SESSION_AGENT_NAMES`.
        db(&paths).kv_set(
            scope::AGENT_META,
            "claude/legacy-9999",
            r#"{"createdBy":"claude/boss","reportTo":"claude/boss","createdAt":"2026-01-01T00:00:00Z","agentName":"droppen-2b"}"#,
        );

        // A brand-new session arriving with derived name `droppen-2b` must NOT
        // steal the unobserved legacy session's name.
        observe(&paths, Source::Claude, "abcd1234-new", "droppen-2b");
        let new_stored = get(&paths, Source::Claude, "abcd1234-new").expect("new stored");
        assert_eq!(new_stored.primary(), Some("droppen-2b-abcd"));

        // When the legacy session later runs, it keeps its original display name
        // without jumping.
        observe_with_seed(&paths, Source::Claude, "legacy-9999", "droppen-ff", Some("droppen-2b"));
        let legacy_stored = get(&paths, Source::Claude, "legacy-9999").expect("legacy stored");
        assert_eq!(legacy_stored.primary(), Some("droppen-2b"));
    }

    #[test]
    fn duplicate_legacy_meta_names_let_first_session_keep_unsuffixed_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        // Two pre-upgrade sessions share the same legacy `agent-meta.agentName`.
        for id in ["aaaa1111", "bbbb2222"] {
            db(&paths).kv_set(
                scope::AGENT_META,
                &format!("claude/{id}"),
                r#"{"createdBy":"claude/boss","reportTo":"claude/boss","createdAt":"2026-01-01T00:00:00Z","agentName":"repo-5b"}"#,
            );
        }

        // First legacy session migrated keeps the original unsuffixed name;
        // only the second gets disambiguated.
        observe_with_seed(&paths, Source::Claude, "aaaa1111", "repo-99", Some("repo-5b"));
        observe_with_seed(&paths, Source::Claude, "bbbb2222", "repo-88", Some("repo-5b"));

        assert_eq!(get(&paths, Source::Claude, "aaaa1111").unwrap().primary(), Some("repo-5b"));
        assert_eq!(get(&paths, Source::Claude, "bbbb2222").unwrap().primary(), Some("repo-5b-bbbb"));
    }

    #[test]
    fn invalid_and_malformed_names_are_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        for bad in [
            "",
            "   ",
            "-leading-dash",
            ".leading-dot",
            "has space",
            "has/slash",
            "@prefixed",
            "line\nbreak",
            "xml<tag>",
            &"a".repeat(MAX_AGENT_NAME_CHARS + 1),
        ] {
            assert!(!is_valid_agent_name(bad), "must reject {bad:?}");
            observe(&paths, Source::Claude, "bad-sess", bad);
        }
        assert_eq!(get(&paths, Source::Claude, "bad-sess"), None);

        assert!(is_valid_agent_name("droppen-2b"));
        assert!(is_valid_agent_name("worker_repo.v2"));
    }

    #[test]
    fn legacy_rows_with_aliases_array_deserialize_without_aliases() {
        let parsed: StoredAgentNames =
            serde_json::from_str(r#"{"primary":"droppen-2b","aliases":["droppen-86","droppen-f4"]}"#).expect("parse");
        assert_eq!(parsed.primary(), Some("droppen-2b"));
        assert!(parsed.matches("droppen-2b"));
        assert!(!parsed.matches("droppen-86"));
    }

    #[test]
    fn prune_orphans_drops_deleted_sessions_and_keeps_active_ones() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        observe(&paths, Source::Claude, "alive-1", "droppen-a1");
        observe(&paths, Source::Claude, "gone-1", "droppen-b2");
        observe(&paths, Source::Codex, "unchecked-1", "codex-c3");

        let keep: HashSet<String> = ["claude/alive-1".to_string()].into_iter().collect();
        let checked: HashSet<Source> = [Source::Claude].into_iter().collect();
        let removed = prune_orphans(&paths, &keep, &checked);

        assert_eq!(removed, 1);
        assert!(get(&paths, Source::Claude, "alive-1").is_some());
        assert!(get(&paths, Source::Claude, "gone-1").is_none());
        assert!(
            get(&paths, Source::Codex, "unchecked-1").is_some(),
            "sources outside checked_sources are untouched"
        );

        // Once pruned, the name is free for reuse and cache memo is cleared.
        observe(&paths, Source::Claude, "gone-1", "droppen-b2");
        assert_eq!(get(&paths, Source::Claude, "gone-1").unwrap().primary(), Some("droppen-b2"));
    }
}
