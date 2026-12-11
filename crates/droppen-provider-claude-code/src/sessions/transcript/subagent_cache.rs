//! Bounded `(mtime, len)` cache for Claude Code `agent-*.meta.json` sidecars.
//!
//! `ClaudeParse::finish` and subagent listings inspect every `.meta.json` under
//! a session's `subagents/` directory on every incremental resume. Caching each
//! parsed [`SubagentMeta`] by its file stamp avoids re-reading and re-parsing
//! unchanged sidecar files while immediately reflecting additions, updates, and
//! deletions.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::Value;

use super::{parse_agent_file_name, SubagentFile, SubagentFileKind};
use droppen_sessions::sidecars::SubagentMeta;

/// Maximum number of individual `.meta.json` entries retained across all sessions.
const MAX_CACHED_FILES: usize = 4096;

/// Maximum number of distinct directories retained in the cache.
const MAX_CACHED_DIRS: usize = 512;

/// Minimum age a file's `mtime` must have relative to wall-clock time before
/// its cached parse is trusted (Git-style racy-clean guard against same-length
/// in-place rewrites on coarse-mtime filesystems).
const RACY_CLEAN_WINDOW: Duration = Duration::from_secs(2);

/// Metadata signature used to detect edits or atomic replacements of a meta file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

impl FileStamp {
    /// Extract a stamp from filesystem metadata; `None` if `mtime` is unavailable.
    fn from_metadata(metadata: &std::fs::Metadata) -> Option<Self> {
        let modified = metadata.modified().ok()?;
        #[cfg(unix)]
        let (ino, ctime, ctime_nsec) = {
            use std::os::unix::fs::MetadataExt;
            (metadata.ino(), metadata.ctime(), metadata.ctime_nsec())
        };
        Some(Self {
            len: metadata.len(),
            modified,
            #[cfg(unix)]
            ino,
            #[cfg(unix)]
            ctime,
            #[cfg(unix)]
            ctime_nsec,
        })
    }

    /// Whether this file's `mtime` is settled enough (at least
    /// [`RACY_CLEAN_WINDOW`] before `now`, and not in the future) to safely
    /// cache and serve without re-reading disk.
    fn is_settled(self, now: SystemTime) -> bool {
        now.duration_since(self.modified).is_ok_and(|age| age >= RACY_CLEAN_WINDOW)
    }
}

/// One cached parse outcome for a `.meta.json` file at [`Self::stamp`].
#[derive(Debug, Clone)]
struct CachedMeta {
    stamp: FileStamp,
    meta: Option<SubagentMeta>,
}

/// Per-directory bucket so deleted files can be pruned in `O(dir_entries)` time.
#[derive(Debug, Default)]
struct DirBucket {
    files: HashMap<PathBuf, CachedMeta>,
    last_used: u64,
}

/// Bounded in-memory cache of parsed subagent meta files grouped by directory.
#[derive(Debug)]
struct SubagentMetaCache {
    dirs: HashMap<PathBuf, DirBucket>,
    total_files: usize,
    clock: u64,
    max_files: usize,
    max_dirs: usize,
}

impl SubagentMetaCache {
    fn new(max_files: usize, max_dirs: usize) -> Self {
        Self {
            dirs: HashMap::new(),
            total_files: 0,
            clock: 0,
            max_files: max_files.max(1),
            max_dirs: max_dirs.max(1),
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn get(&mut self, dir: &Path, path: &Path, stamp: FileStamp) -> Option<Option<SubagentMeta>> {
        let now = self.tick();
        let bucket = self.dirs.get_mut(dir)?;
        let entry = bucket.files.get(path)?;
        if entry.stamp != stamp {
            return None;
        }
        bucket.last_used = now;
        Some(entry.meta.clone())
    }

    fn insert(&mut self, dir: &Path, path: &Path, stamp: FileStamp, meta: Option<SubagentMeta>) {
        let now = self.tick();
        let bucket = self.dirs.entry(dir.to_path_buf()).or_default();
        bucket.last_used = now;
        let replaced = bucket.files.insert(path.to_path_buf(), CachedMeta { stamp, meta });
        if replaced.is_none() {
            self.total_files += 1;
        }
        self.evict_if_needed(dir);
    }

    fn remove_file(&mut self, dir: &Path, path: &Path) {
        let empty = match self.dirs.get_mut(dir) {
            Some(bucket) => {
                if bucket.files.remove(path).is_some() {
                    self.total_files = self.total_files.saturating_sub(1);
                }
                bucket.files.is_empty()
            }
            None => false,
        };
        if empty {
            self.dirs.remove(dir);
        }
    }

    fn prune_dir(&mut self, dir: &Path, live_paths: &HashSet<PathBuf>) {
        let empty = match self.dirs.get_mut(dir) {
            Some(bucket) => {
                let before = bucket.files.len();
                bucket.files.retain(|path, _| live_paths.contains(path));
                self.total_files = self.total_files.saturating_sub(before - bucket.files.len());
                bucket.files.is_empty()
            }
            None => false,
        };
        if empty {
            self.dirs.remove(dir);
        }
    }

    fn evict_if_needed(&mut self, keep_dir: &Path) {
        while self.total_files > self.max_files || self.dirs.len() > self.max_dirs {
            let victim = self
                .dirs
                .iter()
                .filter(|(dir, _)| dir.as_path() != keep_dir)
                .min_by_key(|(_, bucket)| bucket.last_used)
                .map(|(dir, _)| dir.clone());
            let Some(victim) = victim else {
                // Only `keep_dir` remains and exceeds `max_files`: drop its entries
                // so a single giant directory cannot grow unboundedly.
                if let Some(bucket) = self.dirs.get_mut(keep_dir) {
                    let excess = self.total_files.saturating_sub(self.max_files);
                    let mut dropped = 0usize;
                    bucket.files.retain(|_, _| {
                        if dropped < excess {
                            dropped += 1;
                            false
                        } else {
                            true
                        }
                    });
                    self.total_files = self.total_files.saturating_sub(dropped);
                }
                break;
            };
            if let Some(removed) = self.dirs.remove(&victim) {
                self.total_files = self.total_files.saturating_sub(removed.files.len());
            }
        }
    }
}

static META_CACHE: LazyLock<Mutex<SubagentMetaCache>> = LazyLock::new(|| Mutex::new(SubagentMetaCache::new(MAX_CACHED_FILES, MAX_CACHED_DIRS)));

fn lock_cache() -> std::sync::MutexGuard<'static, SubagentMetaCache> {
    META_CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Parse a `agent-<id>.meta.json` body into a [`SubagentMeta`].
fn parse_meta_json(raw: &str, agent_id: String) -> Option<SubagentMeta> {
    let Value::Object(meta) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    let string = |key: &str| meta.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(SubagentMeta {
        agent_id,
        tool_use_id: string("toolUseId"),
        description: string("description"),
        agent_type: string("agentType"),
        spawn_depth: meta.get("spawnDepth").and_then(Value::as_u64).map(|depth| depth as u32),
        parent_agent_id: string("parentAgentId"),
        model: string("model"),
    })
}

/// Read one `agent-<id>.meta.json` file through the bounded `(mtime, len)` cache.
///
/// Files whose `mtime` is within [`RACY_CLEAN_WINDOW`] of `SystemTime::now()`
/// (or in the future) bypass both cache lookup and cache insertion so a
/// same-length in-place rewrite on a coarse-mtime filesystem cannot be served
/// stale.
pub(super) async fn read_meta(path: &Path, agent_id: String) -> Option<SubagentMeta> {
    let dir = path.parent().unwrap_or_else(|| Path::new(""));
    let now = SystemTime::now();
    let Ok(metadata) = tokio::fs::metadata(path).await else {
        lock_cache().remove_file(dir, path);
        return None;
    };
    let settled_stamp = FileStamp::from_metadata(&metadata).filter(|stamp| stamp.is_settled(now));
    if let Some(stamp) = settled_stamp {
        let cached = lock_cache().get(dir, path, stamp);
        if let Some(cached) = cached {
            return cached;
        }
    } else {
        lock_cache().remove_file(dir, path);
    }
    #[cfg(test)]
    test_reads::record(path);
    let Ok(raw) = tokio::fs::read_to_string(path).await else {
        lock_cache().remove_file(dir, path);
        return None;
    };
    let parsed = parse_meta_json(&raw, agent_id);
    if let Some(stamp) = settled_stamp {
        lock_cache().insert(dir, path, stamp, parsed.clone());
    }
    parsed
}

/// Read all `agent-*.meta.json` files in one directory and prune deleted entries.
pub(super) async fn list_dir_metas(dir: &Path) -> Vec<SubagentMeta> {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        lock_cache().prune_dir(dir, &HashSet::new());
        return vec![];
    };
    let mut live_paths = HashSet::new();
    let mut metas = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((agent_id, SubagentFileKind::Meta)) = parse_agent_file_name(&name) else {
            continue;
        };
        let path = entry.path();
        live_paths.insert(path.clone());
        if let Some(meta) = read_meta(&path, agent_id).await {
            metas.push(meta);
        }
    }
    lock_cache().prune_dir(dir, &live_paths);
    metas
}

/// Read all meta files from a session's [`SubagentFile`] walk and prune deleted entries.
pub(super) async fn list_session_metas(files: &[SubagentFile], subagent_root: &Path) -> Vec<SubagentMeta> {
    let mut live_by_dir: HashMap<PathBuf, HashSet<PathBuf>> = HashMap::new();
    live_by_dir.insert(subagent_root.to_path_buf(), HashSet::new());
    let mut metas = Vec::new();
    for file in files {
        if let Some(parent) = file.path.parent() {
            live_by_dir.entry(parent.to_path_buf()).or_default();
        }
        if file.kind != SubagentFileKind::Meta {
            continue;
        }
        if let Some(parent) = file.path.parent() {
            live_by_dir.entry(parent.to_path_buf()).or_default().insert(file.path.clone());
        }
        if let Some(meta) = read_meta(&file.path, file.agent_id.clone()).await {
            metas.push(meta);
        }
    }
    let mut cache = lock_cache();
    for (dir, live) in &live_by_dir {
        cache.prune_dir(dir, live);
    }
    metas
}

#[cfg(test)]
mod test_reads {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{LazyLock, Mutex};

    static READS: LazyLock<Mutex<HashMap<PathBuf, u64>>> = LazyLock::new(Default::default);

    pub(super) fn record(path: &Path) {
        *READS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(path.to_path_buf())
            .or_default() += 1;
    }

    pub(super) fn count(path: &Path) -> u64 {
        READS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
            .copied()
            .unwrap_or(0)
    }
}

/// How many times `path` was actually read from disk (cache misses), for tests.
#[cfg(test)]
pub(crate) fn meta_reads(path: &Path) -> u64 {
    test_reads::count(path)
}

#[cfg(test)]
#[path = "subagent_cache_tests.rs"]
mod tests;
