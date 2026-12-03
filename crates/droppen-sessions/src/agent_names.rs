//! Persistent `@agentName` identity and observed live aliases per session.
//!
//! Claude Code derives a fresh ephemeral peer name in `<root>/sessions/<pid>.json`
//! on every process start (`<dir>-<hex>`), and that registration disappears as
//! soon as the process exits. Recording the first-seen name as `primary` and
//! any subsequent live names after cold `--resume` in `aliases` lets the local
//! agent bus:
//!
//! * resolve `@agentName` even when no process is currently running for the
//!   session (both UI-started and agent-started sessions);
//! * keep the session's canonical `@agentName` stable on the bus across cold
//!   resumes, while also resolving any newly assigned live CLI peer name back
//!   to the same session.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use droppen_instance::db::{scope, Db};
use droppen_instance::paths::Paths;

use crate::reference::local_key;
use crate::Source;

/// Maximum number of additional post-resume live aliases kept alongside
/// [`StoredAgentNames::primary`], so repeated respawns cannot grow a row
/// without bound.
const MAX_ALIASES: usize = 16;

/// Persisted `@agentName` identity for one owned session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAgentNames {
    /// First observed agent name for this session; stays stable across exits
    /// and cold resumes on the Droppen agent bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
    /// Additional live CLI names observed on later cold `--resume` spawns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

impl StoredAgentNames {
    /// The canonical stable agent name for this session, if one has been observed.
    pub fn primary(&self) -> Option<&str> {
        self.primary.as_deref().filter(|s| !s.is_empty())
    }

    /// Whether `name` (without a leading `@`) matches either the stable primary
    /// name or any previously observed live alias for this session.
    pub fn matches(&self, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        self.primary.as_deref() == Some(name) || self.aliases.iter().any(|alias| alias == name)
    }

    /// Fold an observed live `name` into this record. Returns `true` when the
    /// record changed and should be persisted.
    fn record(&mut self, name: &str) -> bool {
        if self.primary.as_deref() == Some(name) {
            return false;
        }
        if self.primary.is_none() {
            self.primary = Some(name.to_string());
            return true;
        }
        if self.aliases.iter().any(|alias| alias == name) {
            return false;
        }
        self.aliases.push(name.to_string());
        if self.aliases.len() > MAX_ALIASES {
            let drop_count = self.aliases.len() - MAX_ALIASES;
            self.aliases.drain(..drop_count);
        }
        true
    }
}

/// Process-local memo of the last live name recorded per `(instance_db, key)`,
/// so repeated session-list polls do zero SQLite writes once a process's name
/// has been observed.
static OBSERVED: LazyLock<Mutex<HashMap<(PathBuf, String), String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn db(paths: &Paths) -> std::sync::Arc<Db> {
    droppen_instance::db::at(paths.instance_db())
}

/// Record a live agent name observed for `(source, id)`.
///
/// The first non-empty name becomes [`StoredAgentNames::primary`]. Subsequent
/// distinct names (for example after a cold `--resume` where Claude Code picks
/// a fresh peer name) are appended to [`StoredAgentNames::aliases`] while
/// `primary` remains unchanged.
pub fn observe(paths: &Paths, source: Source, id: &str, name: &str) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = local_key(source, id);
    let cache_key = (paths.instance_db(), key.clone());
    if let Ok(cache) = OBSERVED.lock() {
        if cache.get(&cache_key).map(String::as_str) == Some(trimmed) {
            return;
        }
    }

    let store = db(paths);
    let mut stored = store
        .kv_get(scope::SESSION_AGENT_NAMES, &key)
        .and_then(|raw| serde_json::from_str::<StoredAgentNames>(&raw).ok())
        .unwrap_or_default();

    if stored.record(trimmed) {
        match serde_json::to_string(&stored) {
            Ok(encoded) => store.kv_set(scope::SESSION_AGENT_NAMES, &key, &encoded),
            Err(error) => tracing::warn!(session = %key, %error, "cannot encode persisted agent names"),
        }
    }

    if let Ok(mut cache) = OBSERVED.lock() {
        if cache.len() >= 4096 {
            cache.clear();
        }
        cache.insert(cache_key, trimmed.to_string());
    }
}

/// Read persisted agent names for `(source, id)`.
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

/// Delete persisted agent names for a session that has been purged.
pub fn forget(paths: &Paths, source: Source, id: &str) {
    let key = local_key(source, id);
    db(paths).kv_remove(scope::SESSION_AGENT_NAMES, &key);
    if let Ok(mut cache) = OBSERVED.lock() {
        cache.remove(&(paths.instance_db(), key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_stays_stable_across_resumes_while_new_aliases_resolve() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        observe(&paths, Source::Claude, "s1", "droppen-a5");
        let first = get(&paths, Source::Claude, "s1").expect("stored");
        assert_eq!(first.primary(), Some("droppen-a5"));
        assert!(first.aliases.is_empty());
        assert!(first.matches("droppen-a5"));

        // Observing the same name again is a no-op.
        observe(&paths, Source::Claude, "s1", "droppen-a5");
        assert_eq!(get(&paths, Source::Claude, "s1"), Some(first));

        // After cold resume, Claude picks a new derived peer name.
        observe(&paths, Source::Claude, "s1", "droppen-86");
        observe(&paths, Source::Claude, "s1", "droppen-f4");
        let after = get(&paths, Source::Claude, "s1").expect("stored");
        assert_eq!(after.primary(), Some("droppen-a5"), "primary must stay stable");
        assert_eq!(after.aliases, vec!["droppen-86".to_string(), "droppen-f4".to_string()]);
        assert!(after.matches("droppen-a5"));
        assert!(after.matches("droppen-86"));
        assert!(after.matches("droppen-f4"));
        assert!(!after.matches("other"));

        assert_eq!(all(&paths).get("claude/s1"), Some(&after));

        forget(&paths, Source::Claude, "s1");
        assert_eq!(get(&paths, Source::Claude, "s1"), None);
    }

    #[test]
    fn aliases_are_bounded_without_dropping_primary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        observe(&paths, Source::Claude, "s2", "orig-00");
        for i in 0..(MAX_ALIASES + 5) {
            observe(&paths, Source::Claude, "s2", &format!("alias-{i:02}"));
        }
        let stored = get(&paths, Source::Claude, "s2").expect("stored");
        assert_eq!(stored.primary(), Some("orig-00"));
        assert_eq!(stored.aliases.len(), MAX_ALIASES);
        assert!(stored.matches("orig-00"));
        assert!(stored.matches(&format!("alias-{:02}", MAX_ALIASES + 4)));
        assert!(!stored.matches("alias-00"));
    }
}
