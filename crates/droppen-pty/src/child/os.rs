//! Process-group signalling, tombstones, and safe socket cleanup for the pty shim.

use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[cfg(doc)]
use super::Shim;
use crate::proto::Tombstone;

/// The [`Shim::exit_code`] sentinel for "still running".
pub(super) const NOT_EXITED: i64 = i64::MIN;

/// How long a shell is given to take the hint before it is killed outright.
const KILL_ESCALATION: Duration = Duration::from_millis(750);

/// Signal the shell's process group.
///
/// A signal, never a `kill(1)`: shelling out puts a pid this process computed
/// into a string another program re-parses, and a missing `--` in that string
/// can signal every process owned by the uid. `libc::kill` cannot be talked into
/// that.
///
/// The `<= 1` guard is the same lesson in numeric form: a pid the shim failed to
/// learn is `0`, and `kill(-0, …)` is "my own process group", `kill(-1, …)` is
/// "every process I may signal". Both are the accident, not the intent.
pub fn kill_shell(shell_pid: u32, signal: libc::c_int) {
    let pgid = shell_pid as libc::pid_t;
    if pgid <= 1 {
        tracing::warn!(shell_pid, "refusing to signal an implausible process group");
        return;
    }
    // SAFETY: a signal to a process group id this process derived from its own
    // child, guarded above against the two wildcard values.
    unsafe {
        libc::kill(-pgid, signal);
    }
}

/// What a `k` frame does: ask politely, then insist.
///
/// A bare `SIGTERM` is not enough here. An interactive
/// login shell — which is what `POST /api/terminals` starts — *ignores*
/// `SIGTERM` by design, so a terminal the user closed in the browser would sit
/// there forever. The engine this replaces used `SIGKILL` outright
/// (`portable_pty`'s killer is `Child::kill`), so escalating is the behaviour
/// that was already there, with a chance to shut down cleanly added in front of
/// it.
pub(super) fn terminate_shell(shell_pid: u32, exit_code: Arc<AtomicI64>) {
    if exit_code.load(Ordering::Acquire) != NOT_EXITED {
        return;
    }
    kill_shell(shell_pid, libc::SIGTERM);
    tokio::spawn(async move {
        tokio::time::sleep(KILL_ESCALATION).await;
        // Re-check `exit_code` so a shell that already exited and was reaped
        // cannot have a recycled PID killed by `SIGKILL`.
        if exit_code.load(Ordering::Acquire) == NOT_EXITED && droppen_base::procs::alive(shell_pid) {
            tracing::info!(shell_pid, "the shell ignored SIGTERM; killing it");
            kill_shell(shell_pid, libc::SIGKILL);
        }
    });
}

/// Write the tombstone, the one record that outlives everything else.
pub(super) fn write_tombstone(path: &Path, code: i32) {
    let tombstone = Tombstone {
        exit_code: code,
        at: droppen_base::time::iso8601(std::time::SystemTime::now()),
    };
    match serde_json::to_vec(&tombstone) {
        Ok(encoded) => {
            if let Err(error) = std::fs::write(path, encoded) {
                tracing::error!(path = %path.display(), %error, "pty-shim: cannot write the exit file");
            }
        }
        Err(error) => tracing::error!(%error, "pty-shim: cannot encode the exit file"),
    }
}

/// A path's `(device, inode, ctime, ctime_ns)`, or `None` if it does not exist.
///
/// Device and inode alone are not enough: ext4 hands a freshly freed inode
/// number straight to the next file, so a successor bound at the same path
/// minutes later can wear the same `(dev, ino)` as the socket this shim bound
/// (APFS allocates monotonically, which is why this never showed on macOS).
/// The change time pins the identity to one particular creation.
///
/// Shared with the server's `provider::shim`: a session shim binds its socket, waits
/// out the same kind of linger and faces the same successor.
pub fn path_identity(path: &Path) -> Option<(u64, u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()))
}

/// Remove the socket only if the path still names the one this shim bound.
///
/// The naive `remove_file` is a real bug with a real window: this runs after a
/// 15-second linger, by which time the server may well have created a *new*
/// terminal that happened to reuse the id, or an operator may have replaced the
/// directory. Deleting a live successor's socket would strand a terminal that
/// nothing is wrong with. Comparing device and inode against what was bound
/// makes the removal unambiguous: same file, or nothing.
pub fn unlink_if_ours(path: &Path, identity: Option<(u64, u64, i64, i64)>) {
    let Some(identity) = identity else { return };
    if path_identity(path) != Some(identity) {
        tracing::info!(path = %path.display(), "the shim socket was replaced; leaving it alone");
        return;
    }
    let _ = std::fs::remove_file(path);
    // The `/tmp` fallback directory goes with the last socket in it. Recognised
    // by its exact name rather than by being told, so the shim can never be
    // talked into removing the instance directory: `remove_dir` also refuses
    // anything that is not empty.
    if let Some(parent) = path.parent() {
        if is_fallback_socket_dir(parent) {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

/// Whether `path` is one of the per-instance fallback folders a shim binds in,
/// in either spelling: `/tmp/(droppen|remote-hand)-<uid>-<12 hex>`.
///
/// The exact shape matters. A prefix test also takes every scratch directory
/// that merely starts the same way — `/tmp/droppen-e2e.*` is a real example —
/// and this function's answer is what allows the removal to go ahead.
pub(super) fn is_fallback_socket_dir(path: &Path) -> bool {
    if path.parent() != Some(Path::new("/tmp")) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(rest) = name.strip_prefix("droppen-").or_else(|| name.strip_prefix("remote-hand-")) else {
        return false;
    };
    let Some((uid, tag)) = rest.split_once('-') else { return false };
    !uid.is_empty()
        && uid.bytes().all(|byte| byte.is_ascii_digit())
        && tag.len() == 12
        && tag.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
