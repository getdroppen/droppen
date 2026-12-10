//! Test-only helpers for overriding the `agy` executable path without mutating
//! process-global `PATH`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Test-only environment variable overriding the `agy` executable path.
pub const TEST_AGY_BIN_ENV: &str = "DROPPEN_TEST_AGY_BIN";

fn overrides() -> &'static Mutex<HashMap<PathBuf, PathBuf>> {
    static MAP: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn canonical_key(home: &Path) -> PathBuf {
    home.canonicalize().unwrap_or_else(|_| home.to_path_buf())
}

/// Look up a per-home `agy` binary override registered via [`AgyBinGuard`].
pub(crate) fn agy_bin_override(home: &Path) -> Option<String> {
    let key = canonical_key(home);
    let guard = overrides().lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get(&key)
        .or_else(|| guard.get(home))
        .map(|path| path.to_string_lossy().into_owned())
}

/// RAII guard registering a fake `agy` executable for a single test `home`
/// directory so parallel integration tests never race on `PATH` or global env.
pub struct AgyBinGuard {
    key: PathBuf,
    previous: Option<PathBuf>,
}

impl AgyBinGuard {
    /// Point `launch_agy` calls whose `paths.home` matches `home` at `bin`.
    pub fn for_home(home: &Path, bin: &Path) -> Self {
        let key = canonical_key(home);
        let previous = overrides()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), bin.to_path_buf());
        Self { key, previous }
    }
}

impl Drop for AgyBinGuard {
    fn drop(&mut self) {
        let mut map = overrides().lock().unwrap_or_else(|e| e.into_inner());
        match self.previous.take() {
            Some(prev) => {
                map.insert(self.key.clone(), prev);
            }
            None => {
                map.remove(&self.key);
            }
        }
    }
}
