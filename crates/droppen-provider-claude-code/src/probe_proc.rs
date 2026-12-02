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
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::Instant;

use droppen_accounts::quota::readings::ProbeLock;

/// How long a child gets to exit on its own after stdin closes (EOF).
pub(crate) const EOF_GRACE: Duration = Duration::from_secs(2);
/// How long a child gets to finish shutting down after `SIGTERM` before `SIGKILL`.
pub(crate) const TERM_GRACE: Duration = Duration::from_secs(3);
/// Poll interval while waiting briefly for an interactive probe lock.
const LOCK_POLL_EVERY: Duration = Duration::from_millis(50);
/// Upper bound to wait for stdout/stderr drain tasks after the child has
/// already exited (guards against a grandchild inheriting a pipe fd).
const PIPE_COLLECT_GRACE: Duration = Duration::from_secs(1);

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

/// Owns a spawned probe child and guarantees graceful shutdown (`EOF → SIGTERM
/// → SIGKILL`) even when the owning future is cancelled or dropped, keeping
/// pipe-draining tasks alive and any held [`ProbeLock`] locked until the child
/// is reaped.
///
/// Always spawn the child with `.kill_on_drop(false)` when wrapping it in
/// `GracefulChild` so Tokio's `Child::drop` cannot bypass the grace period with
/// an immediate `SIGKILL`.
pub(crate) struct GracefulChild {
    child: Option<Child>,
    eof_grace: Duration,
    term_grace: Duration,
    /// Pipe drainers to abort only *after* the child is reaped so writes
    /// during graceful shutdown never hit `EPIPE`.
    drains: Vec<AbortHandle>,
    /// Optional lock held until the child has actually exited.
    lock: Option<ProbeLock>,
}

impl GracefulChild {
    /// Wrap a freshly spawned child (spawned with `kill_on_drop(false)`).
    pub(crate) fn new(child: Child, eof_grace: Duration, term_grace: Duration) -> Self {
        Self {
            child: Some(child),
            eof_grace,
            term_grace,
            drains: Vec::new(),
            lock: None,
        }
    }

    /// Keep a pipe-draining task alive until the child is reaped, then abort
    /// it in case a grandchild kept the pipe open.
    pub(crate) fn keep_draining(&mut self, handle: AbortHandle) {
        self.drains.push(handle);
    }

    /// Hold `lock` until the child exits cleanly or is reaped.
    pub(crate) fn hold_lock(&mut self, lock: ProbeLock) {
        self.lock = Some(lock);
    }

    /// Borrow the underlying child to take stdio handles before waiting.
    pub(crate) fn child_mut(&mut self) -> &mut Child {
        self.child.as_mut().expect("GracefulChild already consumed")
    }

    /// Wait for the child to exit naturally. On success the guard is disarmed
    /// so dropping it will neither signal the child nor abort the caller's
    /// pipe-collection tasks.
    pub(crate) async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.as_mut().expect("GracefulChild already consumed").wait().await?;
        self.child = None;
        self.drains.clear();
        Ok(status)
    }

    /// Shut the child down gracefully now, keeping pipe drainers and any held
    /// lock alive until the process is reaped.
    pub(crate) async fn terminate(mut self) {
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child, self.eof_grace, self.term_grace).await;
        }
        for drain in self.drains.drain(..) {
            drain.abort();
        }
        drop(self.lock.take());
    }

    /// Close stdin (if still open) and hand graceful shutdown off to a detached
    /// task that keeps pipe drainers and any held [`ProbeLock`] alive until the
    /// child is reaped. Lets the caller publish a probe answer immediately
    /// without waiting out the shutdown grace period.
    pub(crate) fn terminate_in_background(mut self) -> JoinHandle<()> {
        let mut child = self.child.take();
        let eof_grace = self.eof_grace;
        let term_grace = self.term_grace;
        let drains = std::mem::take(&mut self.drains);
        let lock = self.lock.take();
        if let Some(c) = child.as_mut() {
            drop(c.stdin.take());
        }
        tokio::spawn(async move {
            if let Some(mut child) = child {
                terminate_child(&mut child, eof_grace, term_grace).await;
            }
            for drain in drains {
                drain.abort();
            }
            drop(lock);
        })
    }
}

impl Drop for GracefulChild {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let drains = std::mem::take(&mut self.drains);
        let lock = self.lock.take();
        if matches!(child.try_wait(), Ok(Some(_))) {
            for drain in drains {
                drain.abort();
            }
            drop(lock);
            return;
        }
        drop(child.stdin.take());
        let eof_grace = self.eof_grace;
        let term_grace = self.term_grace;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                terminate_child(&mut child, eof_grace, term_grace).await;
                for drain in drains {
                    drain.abort();
                }
                drop(lock);
            });
        } else {
            // Runtime already gone: still prefer SIGTERM over SIGKILL so a
            // mid-refresh CLI is not cut off abruptly.
            if let Some(pid) = child.id() {
                send_sigterm(pid);
            }
            for drain in drains {
                drain.abort();
            }
            drop(lock);
        }
    }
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

/// Collect a spawned pipe-reader task once the child has exited, bounding the
/// wait in case a grandchild inherited the write end.
async fn collect_pipe(task: JoinHandle<Vec<u8>>) -> Vec<u8> {
    let abort = task.abort_handle();
    match tokio::time::timeout(PIPE_COLLECT_GRACE, task).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => Vec::new(),
        Err(_) => {
            abort.abort();
            Vec::new()
        }
    }
}

/// Run a one-shot `command` with piped stdout/stderr and a timeout (and
/// cancellation/drop path) that shuts the child down via `SIGTERM` → grace →
/// `SIGKILL` while keeping stdout/stderr draining until the child is reaped.
///
/// Returns `Ok(None)` on timeout and `Err` if the child could not be spawned.
pub(crate) async fn run_output_graceful(command: &mut Command, timeout: Duration, max_output: usize) -> io::Result<Option<BoundedOutput>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Managed by `GracefulChild` so cancellation/drop sends SIGTERM with a
        // grace window instead of immediate SIGKILL.
        .kill_on_drop(false);

    let mut guard = GracefulChild::new(command.spawn()?, Duration::ZERO, TERM_GRACE);
    let stdout_task = tokio::spawn(read_bounded(guard.child_mut().stdout.take(), max_output));
    let stderr_task = tokio::spawn(read_bounded(guard.child_mut().stderr.take(), max_output));
    // Keep both pipes draining across timeout/cancellation until the child is
    // reaped so shutdown writes never hit EPIPE.
    guard.keep_draining(stdout_task.abort_handle());
    guard.keep_draining(stderr_task.abort_handle());

    match tokio::time::timeout(timeout, guard.wait()).await {
        Ok(Ok(status)) => {
            let (stdout, stderr) = tokio::join!(collect_pipe(stdout_task), collect_pipe(stderr_task));
            Ok(Some(BoundedOutput { status, stdout, stderr }))
        }
        Ok(Err(error)) => {
            guard.terminate().await;
            Err(error)
        }
        Err(_) => {
            guard.terminate().await;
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

    /// Cancelling/dropping `run_output_graceful` mid-run (L1: server shutdown,
    /// self-update, or client disconnect) still gives the child its SIGTERM
    /// grace window instead of an immediate `kill_on_drop` SIGKILL.
    #[tokio::test]
    async fn cancelling_run_output_graceful_terminates_gracefully_instead_of_sigkill() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ready = dir.path().join("ready.txt");
        let flushed = dir.path().join("flushed.txt");
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"trap 'sleep 0.12; echo graceful-drop > "$2"; exit 0' TERM; echo ok > "$1"; while true; do sleep 0.05; done"#,
            "_",
            ready.to_str().expect("utf-8"),
            flushed.to_str().expect("utf-8"),
        ]);

        let handle = tokio::spawn(async move {
            let _ = run_output_graceful(&mut command, Duration::from_secs(30), 1024).await;
        });

        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "child never installed its TERM trap");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Aborting the task drops `run_output_graceful` and its `GracefulChild`.
        handle.abort();
        let _ = handle.await;

        let deadline = Instant::now() + Duration::from_secs(3);
        while !flushed.exists() {
            assert!(Instant::now() < deadline, "dropped child must still receive SIGTERM grace");
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(
            std::fs::read_to_string(&flushed).expect("flushed on drop").trim(),
            "graceful-drop"
        );
    }

    /// On timeout, stdout and stderr remain drained until the child is reaped
    /// (L2), so a child that logs during its SIGTERM handler never dies on EPIPE.
    #[tokio::test]
    async fn run_output_graceful_keeps_draining_pipes_during_sigterm_shutdown() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ready = dir.path().join("ready.txt");
        let flushed = dir.path().join("flushed.txt");
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            // Writing to stdout and stderr inside the TERM handler fails with
            // SIGPIPE/EPIPE if the parent already dropped the read ends.
            r#"trap 'printf "shutting down stdout\n"; printf "shutting down stderr\n" >&2; sleep 0.05; echo no-epipe > "$2"; exit 0' TERM; echo ok > "$1"; while true; do sleep 0.05; done"#,
            "_",
            ready.to_str().expect("utf-8"),
            flushed.to_str().expect("utf-8"),
        ]);

        let out = run_output_graceful(&mut command, Duration::from_millis(250), 1024)
            .await
            .expect("spawned");
        assert!(out.is_none(), "timed-out run returns None");
        assert_eq!(
            std::fs::read_to_string(&flushed).expect("flushed without EPIPE").trim(),
            "no-epipe"
        );
    }
}
