//! Knobs, holds and counts for tests of what goes on from what, by path, so
//! tests running at once each keep to their own file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use super::{Gate, Reads};

static KNOBS: LazyLock<Mutex<HashMap<(PathBuf, &'static str), u64>>> = LazyLock::new(Default::default);
static CHECKED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);
static READS: LazyLock<Mutex<HashMap<PathBuf, Reads>>> = LazyLock::new(Default::default);
static GATES: LazyLock<Mutex<HashMap<(PathBuf, &'static str), Arc<Gate>>>> = LazyLock::new(Default::default);

pub(super) fn knob(file_path: &Path, name: &'static str) -> Option<u64> {
    KNOBS.lock().expect("knobs").get(&(file_path.to_path_buf(), name)).copied()
}

pub(super) fn set_knob(file_path: &Path, name: &'static str, value: u64) {
    KNOBS.lock().expect("knobs").insert((file_path.to_path_buf(), name), value);
}

pub(super) fn checked(file_path: &Path) -> bool {
    CHECKED.lock().expect("checked").contains(file_path)
}

pub(super) fn check(file_path: &Path) {
    CHECKED.lock().expect("checked").insert(file_path.to_path_buf());
}

pub(super) fn count(file_path: &Path, add: impl FnOnce(&mut Reads)) {
    add(READS.lock().expect("reads").entry(file_path.to_path_buf()).or_default());
}

pub(super) fn reads(file_path: &Path) -> Reads {
    READS.lock().expect("reads").get(file_path).copied().unwrap_or_default()
}

pub(super) fn gate(file_path: &Path, at: &'static str) -> Arc<Gate> {
    let gate = Arc::new(Gate {
        reached: tokio::sync::Semaphore::new(0),
        open: tokio::sync::Semaphore::new(0),
    });
    GATES.lock().expect("gates").insert((file_path.to_path_buf(), at), gate.clone());
    gate
}

/// Pass the gate held at `at` for `file_path`, if one is; ten seconds
/// without a pass, and the parse fails, so the test does too rather
/// than hang.
pub(super) async fn pass(file_path: &Path, at: &'static str) {
    let gate = GATES.lock().expect("gates").get(&(file_path.to_path_buf(), at)).cloned();
    if let Some(gate) = gate {
        gate.reached.add_permits(1);
        tokio::time::timeout(std::time::Duration::from_secs(10), gate.open.acquire())
            .await
            .expect("let through within ten seconds")
            .expect("a gate is never closed")
            .forget();
    }
}

/// [`pass`], on a blocking thread, which no timer of the runtime's may
/// wake once a failed test is shutting it down.
pub(super) fn pass_blocking(file_path: &Path, at: &'static str) {
    let gate = GATES.lock().expect("gates").get(&(file_path.to_path_buf(), at)).cloned();
    if let Some(gate) = gate {
        gate.reached.add_permits(1);
        for _ in 0..1000 {
            if let Ok(permit) = gate.open.try_acquire() {
                permit.forget();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("not let through within ten seconds");
    }
}

/// A point a test holds the parses of a transcript at ([`hold`]): each that
/// comes to it says so, and waits for a pass.
#[cfg(any(test, feature = "test-support"))]
pub struct Gate {
    reached: tokio::sync::Semaphore,
    open: tokio::sync::Semaphore,
}

#[cfg(any(test, feature = "test-support"))]
impl Gate {
    /// Wait for a parse to come to the gate; ten seconds, and the test fails
    /// rather than hangs.
    pub async fn reached(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(10), self.reached.acquire())
            .await
            .expect("a parse came to the gate within ten seconds")
            .expect("a gate is never closed")
            .forget();
    }

    /// Let one parse waiting at the gate, or the next to come, through.
    pub fn open(&self) {
        self.open.add_permits(1);
    }
}

/// Hold the parses of `file_path` at `at`: `"reopen"`, before one that goes
/// on reads what was appended; `"check"`, before a check of one against the
/// whole file.
#[cfg(any(test, feature = "test-support"))]
pub fn hold(file_path: &Path, at: &'static str) -> Arc<Gate> {
    test_support::gate(file_path, at)
}

/// How the versions of one transcript were read, for a test.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Reads {
    /// Whole, with nothing to go on from.
    pub full: u32,
    /// On from the last parse.
    pub resumed: u32,
    /// Whole, though there was a parse to go on from.
    pub fallback: u32,
    /// Parses that went on, checked against the whole file's.
    pub checked: u32,
    /// Of those, the ones that did not agree.
    pub mismatched: u32,
    /// Checks that said nothing: the reader's other inputs moved.
    pub inconclusive: u32,
    /// Parses that went on and went unchecked: one was being checked.
    pub skipped: u32,
    /// Callers of an older version answered with the newer one remembered.
    pub newer: u32,
}

/// How the versions of `file_path` were read so far.
#[cfg(any(test, feature = "test-support"))]
pub fn reads_of(file_path: &Path) -> Reads {
    test_support::reads(file_path)
}

/// Keep the checkpoints of `file_path`'s parses from `bytes` of text on,
/// rather than [`RESUME_MIN_BYTES`]: a test's transcript is short.
#[cfg(any(test, feature = "test-support"))]
pub fn resume_from(file_path: &Path, bytes: u64) {
    test_support::set_knob(file_path, "threshold", bytes);
}

/// Read on from the last parse of `file_path` at most `bytes`, rather than
/// [`READ_ON_MAX`].
#[cfg(any(test, feature = "test-support"))]
pub fn read_on_at_most(file_path: &Path, bytes: u64) {
    test_support::set_knob(file_path, "read on", bytes);
}

/// Check every parse of `file_path` that goes on against the whole file's,
/// as `DROPPEN_PARSE_ORACLE=1` checks every one.
#[cfg(any(test, feature = "test-support"))]
pub fn check_resumes(file_path: &Path) {
    test_support::check(file_path);
}
