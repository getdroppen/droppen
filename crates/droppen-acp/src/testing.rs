//! Test-only hooks for pausing transcript moves. Only built for tests and with
//! the `test-support` feature.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static HOLDS: Mutex<Option<HashMap<PathBuf, Hold>>> = Mutex::new(None);

pub(crate) struct Hold(tokio::sync::oneshot::Sender<()>, std::sync::mpsc::Receiver<()>);

impl Hold {
    pub(crate) fn wait(self) {
        let _ = self.0.send(());
        let _ = self.1.recv();
    }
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
