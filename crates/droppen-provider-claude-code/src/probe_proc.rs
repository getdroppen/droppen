//! Graceful shutdown and bounded output reading for short-lived `claude` probes.
//!
//! A `claude` CLI started against an account's usage config dir (or `~/.claude`)
//! may refresh its rotating OAuth refresh token on startup or during a request.
//! Killing that child immediately with `SIGKILL` — either right after reading
//! one control response or by dropping `Command::output()` on timeout — can cut
//! it off between Anthropic accepting the refresh token and the CLI writing the
//! new credentials back to disk, revoking the login.
//!
//! Every probe in this crate therefore closes stdin (EOF), waits briefly for a
//! clean exit, sends `SIGTERM` with a grace period so any in-flight write can
//! finish, and escalates to `SIGKILL` only as a last resort.

use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::time::Instant;

use droppen_accounts::quota::readings::ProbeLock;

/// How long a child gets to exit on its own after stdin closes (EOF).
pub(crate) const EOF_GRACE: Duration = Duration::from_secs(2);
/// How long a child gets to finish shutting down after `SIGTERM` before `SIGKILL`.
pub(crate) const TERM_GRACE: Duration = Duration::from_secs(3);
/// Poll interval while waiting briefly for an interactive probe lock.
const LOCK_POLL_EVERY: Duration = Duration::from_millis(50);

/// Exit status and bounded stdout/stderr collected from a one-shot CLI run.
pub(crate) struct BoundedOutput {
    /// Process exit status.
    pub(crate) status: ExitStatus,
    /// Up to `max_output` bytes of stdout.
    pub(crate) stdout: Vec<u8>,
    /// Up to `max_output` bytes of stderr.
    pub(crate) stderr: Vec<u8>,
}

/// Signal one child pid directly, refusing wildcard pids (`0`, `1`).
fn send_sigterm(pid: u32) {
    let raw = pid as libc::pid_t;
    if raw <= 1 {
        tracing::warn!(pid, "refusing to signal an implausible probe pid");
        return;
    }
    // SAFETY: `pid` came from `tokio::process::Child::id()` of a child we
    // spawned and have not yet reaped, guarded above against wildcard pids.
    unsafe {
        libc::kill(raw, libc::SIGTERM);
    }
}

/// Ask a spawned probe child to exit cleanly: stdin EOF, then `SIGTERM`, then
/// `SIGKILL` only if both grace periods expire.
///
/// Pass `Duration::ZERO` for `eof_grace` when the child was spawned with
/// `Stdio::null()` and already timed out waiting to finish on its own.
pub(crate) async fn terminate_child(child: &mut Child, eof_grace: Duration, term_grace: Duration) {
    // Closing stdin (if still open) tells interactive / stream-json children
    // that no further input will arrive.
    drop(child.stdin.take());

    if !eof_grace.is_zero() && tokio::time::timeout(eof_grace, child.wait()).await.is_ok() {
        return;
    }

    if let Some(pid) = child.id() {
        send_sigterm(pid);
        if !term_grace.is_zero() && tokio::time::timeout(term_grace, child.wait()).await.is_ok() {
            return;
        }
    }

    let _ = child.kill().await;
}

/// Read up to `cap` bytes from `reader`, draining any excess so the child never
/// blocks on a full pipe.
async fn read_bounded<R: AsyncRead + Unpin>(reader: Option<R>, cap: usize) -> Vec<u8> {
    let Some(mut reader) = reader else {
        return Vec::new();
    };
    let mut kept = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < cap {
                    let take = (cap - kept.len()).min(n);
                    kept.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    kept
}

/// Run a one-shot `command` with piped stdout/stderr and a timeout that shuts
/// the child down via `SIGTERM` → grace → `SIGKILL` instead of immediate
/// `kill_on_drop` `SIGKILL`.
///
/// Returns `Ok(None)` on timeout and `Err` if the child could not be spawned.
pub(crate) async fn run_output_graceful(command: &mut Command, timeout: Duration, max_output: usize) -> io::Result<Option<BoundedOutput>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Belt-and-braces backstop if the caller's own future is cancelled.
        .kill_on_drop(true);

    let mut child = command.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let completed = tokio::time::timeout(timeout, async {
        let (status, stdout, stderr) = tokio::join!(
            child.wait(),
            read_bounded(stdout, max_output),
            read_bounded(stderr, max_output),
        );
        status.map(|status| BoundedOutput { status, stdout, stderr })
    })
    .await;

    match completed {
        Ok(Ok(output)) => Ok(Some(output)),
        Ok(Err(error)) => {
            terminate_child(&mut child, Duration::ZERO, TERM_GRACE).await;
            Err(error)
        }
        Err(_) => {
            terminate_child(&mut child, Duration::ZERO, TERM_GRACE).await;
            Ok(None)
        }
    }
}

/// Try to take a login's [`ProbeLock`], retrying briefly while an in-flight
/// probe finishes instead of immediately failing a user-initiated action.
pub(crate) async fn acquire_probe_lock_within(path: &Path, wait: Duration) -> io::Result<Option<ProbeLock>> {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(lock) = ProbeLock::try_acquire(path)? {
            return Ok(Some(lock));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        tokio::time::sleep(LOCK_POLL_EVERY.min(deadline - now)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A child that exits on stdin EOF finishes cleanly during the EOF grace
    /// window without ever receiving SIGTERM or SIGKILL.
    #[tokio::test]
    async fn terminate_child_lets_a_child_exit_cleanly_on_stdin_eof() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("eof.txt");
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                r#"trap 'echo term > "$1"; exit 0' TERM; cat >/dev/null; echo eof > "$1"; exit 0"#,
                "_",
                marker.to_str().expect("utf-8"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn");

        terminate_child(&mut child, Duration::from_secs(2), Duration::from_secs(2)).await;
        assert_eq!(std::fs::read_to_string(&marker).expect("marker").trim(), "eof");
    }

    /// A child that ignores stdin EOF still receives SIGTERM and gets its grace
    /// window to flush state before SIGKILL would ever fire.
    #[tokio::test]
    async fn terminate_child_sends_sigterm_and_waits_before_sigkill() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ready = dir.path().join("ready.txt");
        let flushed = dir.path().join("flushed.txt");
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                r#"trap 'sleep 0.15; echo clean > "$2"; exit 0' TERM; echo ok > "$1"; while true; do sleep 0.05; done"#,
                "_",
                ready.to_str().expect("utf-8"),
                flushed.to_str().expect("utf-8"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn");

        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "child never installed its TERM trap");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        terminate_child(&mut child, Duration::from_millis(100), Duration::from_secs(2)).await;
        assert_eq!(
            std::fs::read_to_string(&flushed).expect("flushed on SIGTERM").trim(),
            "clean",
            "child must be given a SIGTERM grace window instead of immediate SIGKILL"
        );
    }

    /// A child that ignores both EOF and SIGTERM is still reaped via SIGKILL
    /// once the grace periods elapse.
    #[tokio::test]
    async fn terminate_child_escalates_to_sigkill_when_child_ignores_sigterm() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ready = dir.path().join("ready.txt");
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                r#"trap '' TERM; echo ok > "$1"; sleep 30"#,
                "_",
                ready.to_str().expect("utf-8"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn");

        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "child never started");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let start = Instant::now();
        terminate_child(&mut child, Duration::from_millis(50), Duration::from_millis(150)).await;
        assert!(start.elapsed() < Duration::from_secs(3), "SIGKILL backstop must end a wedged child promptly");
        assert!(child.try_wait().expect("status").is_some(), "child must be reaped");
    }

    /// `run_output_graceful` times out via SIGTERM + grace instead of
    /// `kill_on_drop` SIGKILL, so a slow child can finish flushing its files.
    #[tokio::test]
    async fn run_output_graceful_gives_timed_out_child_a_sigterm_grace_window() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flushed = dir.path().join("flushed.txt");
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"trap 'sleep 0.1; echo saved > "$1"; exit 0' TERM; while true; do sleep 0.05; done"#,
            "_",
            flushed.to_str().expect("utf-8"),
        ]);

        let out = run_output_graceful(&mut command, Duration::from_millis(250), 1024)
            .await
            .expect("spawned");
        assert!(out.is_none(), "timed-out run returns None");
        assert_eq!(
            std::fs::read_to_string(&flushed).expect("flushed on timeout SIGTERM").trim(),
            "saved"
        );
    }

    /// `acquire_probe_lock_within` waits for a short-lived holder to drop the
    /// lock, and gives up cleanly when the lock stays held past the deadline.
    #[tokio::test]
    async fn acquire_probe_lock_within_waits_for_release_and_bounds_contention() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock_path = dir.path().join(".rh-probe.lock");

        let held = ProbeLock::try_acquire(&lock_path).expect("lock").expect("free");
        assert!(
            acquire_probe_lock_within(&lock_path, Duration::from_millis(100))
                .await
                .expect("lockable")
                .is_none(),
            "still held past the wait budget"
        );

        let releaser = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            drop(held);
        });
        let acquired = acquire_probe_lock_within(&lock_path, Duration::from_secs(2))
            .await
            .expect("lockable");
        releaser.await.expect("join");
        assert!(acquired.is_some(), "acquired once the prior holder released it");
    }
}
