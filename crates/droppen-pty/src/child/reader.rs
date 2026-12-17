//! Pty writer thread, wake-piped reader handle, and exit-report channel.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use tokio::sync::mpsc;

#[cfg(doc)]
use super::spawn_reader;
#[cfg(doc)]
use super::supervise::keep_serving;

/// Write keystrokes to the master fd, in order, off the runtime.
pub(super) fn spawn_writer(mut writer: Box<dyn std::io::Write + Send>, input: std::sync::mpsc::Receiver<Vec<u8>>) {
    std::thread::spawn(move || {
        while let Ok(bytes) = input.recv() {
            if writer.write_all(&bytes).is_err() {
                break;
            }
            let _ = writer.flush();
        }
    });
}

/// The pty reader thread, the pipe that ends it, and how it says it ended.
pub(super) struct Reader {
    wake: OwnedFd,
    join: std::thread::JoinHandle<()>,
    /// Exactly one [`ReaderEnd`], sent from the thread's own stack. Watched by
    /// [`keep_serving`], because this thread going away unnoticed is the whole
    /// incident.
    ended: mpsc::UnboundedReceiver<ReaderEnd>,
}

impl Reader {
    /// Wake the thread and wait for it. Blocking, so call it off the runtime.
    pub(super) fn stop(self) {
        // SAFETY: `wake` is an owned, open descriptor and one byte is written
        // from a pointer valid for that byte.
        let _ = unsafe { libc::write(self.wake.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
        let _ = self.join.join();
    }

    /// Wait for the reader thread's ending report, or `None` once the channel
    /// is closed with no remaining report (either the single report was already
    /// received, or the reader thread exited without sending one).
    pub(super) async fn recv_ended(&mut self) -> Option<ReaderEnd> {
        self.ended.recv().await
    }
}

/// Why a reader thread stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReaderEnd {
    /// The pty is finished with: EOF or `EIO` on the master, which means every
    /// handle on the slave is closed, or the wake pipe, which means
    /// [`Reader::stop`]. Both are ends somebody asked for.
    Closed,
    /// Anything else: a panic, or a `poll`/`read` that failed for a reason a
    /// dying shell does not produce. The thread is gone and the pty is not.
    Fault,
}

/// Reports a reader thread's ending as its stack goes away, returned or unwound.
///
/// A `Drop` rather than a value passed back from the thread body, because the
/// case this exists for is precisely the one where the body does not come back:
/// drops run during an unwind, so a panic is reported as [`ReaderEnd::Fault`]
/// instead of vanishing with the thread the way it did in production.
struct ReaderReport {
    end: ReaderEnd,
    to: mpsc::UnboundedSender<ReaderEnd>,
}

impl Drop for ReaderReport {
    fn drop(&mut self) {
        let _ = self.to.send(self.end);
    }
}

/// Start a reader thread running `body`, wired to a wake pipe and a report.
///
/// Split from [`spawn_reader`] so the supervision can be tested against a thread
/// that does exactly what a broken one does, without a pty and without a shell.
pub(super) fn start_reader(body: impl FnOnce(&OwnedFd) -> ReaderEnd + Send + 'static) -> Result<Reader, String> {
    let mut ends = [0 as libc::c_int; 2];
    // SAFETY: `pipe` writes exactly the two descriptors this array holds.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        return Err(format!("pty-shim: cannot open a wake pipe: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: both descriptors are fresh and owned by nothing else.
    let (wake_rx, wake_tx) = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    let (report, ended) = mpsc::unbounded_channel();

    let join = std::thread::spawn(move || {
        let mut report = ReaderReport {
            end: ReaderEnd::Fault,
            to: report,
        };
        report.end = body(&wake_rx);
    });
    Ok(Reader { wake: wake_tx, join, ended })
}
