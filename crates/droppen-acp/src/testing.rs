//! Test-only hooks for pausing transcript moves and intercepting appends. Only
//! built for tests and with the `test-support` feature.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

static HOLDS: Mutex<Option<HashMap<PathBuf, Hold>>> = Mutex::new(None);
static APPEND_HOOKS: Mutex<Option<HashMap<PathBuf, VecDeque<AppendHook>>>> = Mutex::new(None);

pub(crate) struct Hold(tokio::sync::oneshot::Sender<()>, std::sync::mpsc::Receiver<()>);

impl Hold {
    pub(crate) fn wait(self) {
        let _ = self.0.send(());
        let _ = self.1.recv();
    }
}

struct AppendHook {
    record_type: &'static str,
    reached: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<bool>,
}

/// Make the next move of `from` go through the hard-link fallback and pause
/// between creating the destination hard link and unlinking `from`.
///
/// The returned receiver fires once the blocking thread reaches the pause;
/// sending on the returned sender lets it finish unlinking `from`.
pub fn hold_move_before_unlink(from: &Path) -> (tokio::sync::oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (entered, reached) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    let mut holds = HOLDS.lock().expect("holds poisoned");
    holds.get_or_insert_default().insert(from.to_path_buf(), Hold(entered, released));
    (reached, release)
}

pub(crate) fn take_hold(from: &Path) -> Option<Hold> {
    HOLDS.lock().expect("holds poisoned").as_mut()?.remove(from)
}

/// Pause the next [`crate::runtime::Transcript::append`] on `path` containing a
/// record of `record_type` (e.g. `"error"` or `"user"`). Sending `true` lets
/// the write proceed; sending `false` simulates an I/O write failure.
pub fn intercept_append(path: &Path, record_type: &'static str) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<bool>) {
    let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let mut hooks = APPEND_HOOKS.lock().expect("append hooks poisoned");
    hooks
        .get_or_insert_default()
        .entry(path.to_path_buf())
        .or_default()
        .push_back(AppendHook {
            record_type,
            reached: reached_tx,
            release: release_rx,
        });
    (reached_rx, release_tx)
}

pub(crate) async fn intercept_append_at(path: &Path, records: &[Value]) -> Option<bool> {
    let hook = {
        let mut hooks = APPEND_HOOKS.lock().expect("append hooks poisoned");
        let queue = hooks.as_mut()?.get_mut(path)?;
        let pos = queue
            .iter()
            .position(|h| records.iter().any(|r| r.get("type").and_then(Value::as_str) == Some(h.record_type)))?;
        queue.remove(pos)?
    };
    let _ = hook.reached.send(());
    Some(hook.release.await.unwrap_or(true))
}
