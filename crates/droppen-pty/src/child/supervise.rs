//! Fault ledger, restart-budget supervision loop, and client frame chunking.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;

use super::reader::{Reader, ReaderEnd};
#[cfg(doc)]
use super::{accept_loop, read_pty};
use crate::proto::{self, Frame};

/// How many times a dead accept loop — or a dead reader thread — is restarted
/// before the shim gives up. One budget shape for both, because they fail the
/// same way and cost the same thing: see [`keep_serving`].
pub(super) const ACCEPT_RESTARTS: u32 = 3;
/// How long a restarted accept loop or reader must survive to count as recovered
/// rather than as one more turn of a spin. One that dies instantly, forever, must
/// not keep this process alive at full tilt doing nothing.
const ACCEPT_STABLE: Duration = Duration::from_secs(10);
/// How many lines one terminal's fault file will ever hold. See [`Faults`].
const MAX_FAULT_NOTES: usize = 16;
/// The largest output frame the shim will emit in one go.
const MAX_OUTPUT_FRAME: usize = 256 * 1024;
/// The largest repaint frame the shim will emit in one go.
///
/// The same size as an output frame, for the same reason and one more. A repaint
/// is the one thing the shim sends whose size is set by the *window* rather than
/// by how much the shell wrote, and a window large enough — a thousand columns by
/// a thousand rows, every cell carrying its own colour — repaints into more than
/// the [`proto::MAX_PAYLOAD`] the peer will accept. That is not a slow reattach
/// but a permanent one: the receiver refuses the length prefix, the link drops,
/// the client dials again and meets the same wall for as long as the window is
/// that size. So a repaint is split, and [`snapshot_frames`] does the splitting.
pub(super) const MAX_SNAPSHOT_FRAME: usize = MAX_OUTPUT_FRAME;

/// Where the shim writes down something that should never have happened.
///
/// Not a log, because a shim has nowhere to log to: it installs no tracing
/// subscriber of its own, so the `tracing::error!` lines in this file are
/// collected only when something else in the process has installed one — a test
/// harness, or a shim that one day grows one. In production they go nowhere, so
/// the few lines that mean *this terminal is broken* are also written here, as
/// `<id>.fault` beside the tombstone.
///
/// Two deliberate properties:
///
/// * it outlives the terminal. `Sidecars::remove_all` does not know this file,
///   so the question it exists to answer — why did that terminal die at three
///   in the morning — can still be asked the next day. Nothing adopts it
///   either: `sidecar::scan` matches three suffixes and this is not one;
/// * it is bounded to [`MAX_FAULT_NOTES`] lines, so a fault that repeats
///   forever cannot become the largest file in the instance directory.
pub(super) struct Faults {
    path: PathBuf,
    written: AtomicUsize,
}

impl Faults {
    /// The fault file beside a terminal's tombstone: `<id>.exit` → `<id>.fault`.
    pub(super) fn beside(exit_file: &Path) -> Self {
        Self {
            path: exit_file.with_extension("fault"),
            written: AtomicUsize::new(0),
        }
    }

    /// Write one line, if there is still room for one.
    ///
    /// Failures are dropped rather than reported: this is already the error
    /// path, and a shim that could not describe its own fault still has a
    /// tombstone to write and clients to hang up on.
    pub(super) fn note(&self, what: &str) {
        if self.written.fetch_add(1, Ordering::SeqCst) >= MAX_FAULT_NOTES {
            return;
        }
        use std::io::Write as _;
        let at = droppen_base::time::iso8601(std::time::SystemTime::now());
        let line = format!("{at} pid={} {what}\n", std::process::id());
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| file.write_all(line.as_bytes()));
        // And to stderr, wherever the server has pointed it. A panic's own
        // message and location arrive there through the default hook, and this
        // is the line that says what the shim then did about it; the two are
        // worth an operator's time in that order, in one place. Costs a write
        // to `/dev/null` when nobody kept the stream.
        eprint!("{line}");
    }
}

/// Which of the things the shim waits on happened first.
pub(super) enum Ending {
    /// The shell exited, with this status.
    Shell(i32),
    /// The accept loop would not stay up. Nothing can reach this shim again.
    Deaf,
    /// The reader thread would not stay up. Nothing is reading the pty, so the
    /// terminal stays frozen at whatever it last recorded.
    Blind,
}

/// One supervised thing's restart budget.
struct Budget {
    restarts: u32,
    started: std::time::Instant,
}

impl Budget {
    fn new() -> Self {
        Self {
            restarts: 0,
            started: std::time::Instant::now(),
        }
    }

    /// Record a failure and take a restart, or `None` once the budget is spent.
    fn take(&mut self) -> Option<u32> {
        // Something that served for a while before dying is a fresh failure
        // rather than the same one repeating, so it does not spend the budget a
        // spin is meant to catch.
        if self.started.elapsed() >= ACCEPT_STABLE {
            self.restarts = 0;
        }
        self.restarts += 1;
        self.started = std::time::Instant::now();
        (self.restarts <= ACCEPT_RESTARTS).then_some(self.restarts)
    }
}

/// Wait for the shell, keeping both of the shim's lifelines alive meanwhile.
///
/// Awaiting only the shell would miss both failures this prevents, and an idle
/// login shell can outlast the loss of either by days.
///
/// **Accepting.** [`accept_loop`] has no `break`, so the only thing that ends it
/// is a panic in its task — and a panic there is silent in every way that
/// matters: `main` still holds its own handle on the listener, so the socket
/// stays bound, `connect(2)` still succeeds and the kernel still completes the
/// connection into the backlog. Nobody ever accepts it, so the shim never
/// speaks, so no client ever gets past hello.
///
/// **Reading.** [`read_pty`] sits in `poll(2)` for as long as the shell lives,
/// so it can only leave that loop by being woken deliberately, by the pty
/// closing, or by a panic. A shim that has lost this one has nothing in
/// `read_pty`: nothing is reading the master, so the recorder never grows and no
/// client has anything to be sent — while the shell sits there perfectly
/// healthy, filling a pty buffer nobody will ever drain, and the browser shows
/// the snapshot from its last adoption and swallows every keystroke.
///
/// Either one that ends is restarted — the shell is fine and the user's terminal
/// should keep working — and logged at `error`, because what panicked is still
/// unknown and that line, with the [`Faults`] note beside it, is the only thing
/// the next occurrence will leave behind. The restarts are bounded so that
/// something which dies instantly cannot spin here forever; past the bound the
/// caller takes the exit path, which is honest about what the shim has become.
pub(super) async fn keep_serving(
    mut exited: tokio::sync::oneshot::Receiver<i32>,
    accepting: &mut tokio::task::JoinHandle<()>,
    mut respawn_accept: impl FnMut() -> tokio::task::JoinHandle<()>,
    reader: &mut Reader,
    mut respawn_reader: impl FnMut() -> Result<Reader, String>,
    faults: &Faults,
    id: &str,
) -> Ending {
    let mut accept_budget = Budget::new();
    let mut reader_budget = Budget::new();
    // The reader is watched until the pty is finished with, and not after: EOF
    // means every handle on the slave has been closed, which is the shell and
    // everything it started being gone, so a fresh reader would meet the same
    // EOF while the shell's own status is already on its way here.
    let mut reading = true;
    loop {
        tokio::select! {
            code = &mut exited => return Ending::Shell(code.unwrap_or(-1)),
            ended = &mut *accepting => {
                let Some(restarts) = accept_budget.take() else {
                    let what = "accepting will not stay up; shutting the terminal down rather than holding a socket nobody answers on";
                    tracing::error!(%id, restarts = ACCEPT_RESTARTS, "pty-shim: {what}");
                    faults.note(what);
                    return Ending::Deaf;
                };
                let what = "the accept loop ended and only this restarts it; a shim that stops accepting looks alive and answers nothing";
                tracing::error!(%id, restarts, outcome = ?ended, "pty-shim: {what}");
                faults.note(&format!("restart {restarts}: {what} (outcome {ended:?})"));
                *accepting = respawn_accept();
            }
            end = reader.recv_ended(), if reading => {
                if end == Some(ReaderEnd::Closed) {
                    reading = false;
                    continue;
                }
                // `None` is the report channel's sender going away with a thread
                // that never said why, which is not a healthy end either.
                let Some(restarts) = reader_budget.take() else {
                    let what = "the pty reader will not stay up; shutting the terminal down rather than showing a screen that can never change";
                    tracing::error!(%id, restarts = ACCEPT_RESTARTS, "pty-shim: {what}");
                    faults.note(what);
                    return Ending::Blind;
                };
                // Whatever the dead thread had already read and not yet recorded
                // is gone, and no client is told a number for it: the ring
                // counts what it recorded, so every offset still names the byte
                // it always named. The output between the two readers is simply
                // absent, the way output written while nothing was attached is.
                let what = "the pty reader ended and only this restarts it; nothing else in this process reads the master";
                tracing::error!(%id, restarts, ?end, "pty-shim: {what}");
                faults.note(&format!("restart {restarts}: {what} (end {end:?})"));
                match respawn_reader() {
                    Ok(fresh) => *reader = fresh,
                    Err(error) => {
                        tracing::error!(%id, %error, "pty-shim: the pty reader cannot be started again");
                        faults.note(&format!("the pty reader cannot be started again: {error}"));
                        return Ending::Blind;
                    }
                }
            }
        }
    }
}

/// Sending frames to one client.
pub(super) trait FrameSink {
    /// Frame output, chunked so one enormous backlog is not one enormous
    /// allocation on the far side.
    fn send_output(&self, bytes: Vec<u8>) -> bool;

    /// Send a repaint, split if it has to be. `false` means the client is gone.
    fn send_snapshot(&self, snapshot: &[u8]) -> bool;
}

impl FrameSink for mpsc::UnboundedSender<Option<Frame>> {
    fn send_output(&self, bytes: Vec<u8>) -> bool {
        if bytes.is_empty() {
            return true;
        }
        for chunk in bytes.chunks(MAX_OUTPUT_FRAME) {
            if self.send(Some(Frame::raw(proto::OUTPUT, chunk.to_vec()))).is_err() {
                return false;
            }
        }
        true
    }

    fn send_snapshot(&self, snapshot: &[u8]) -> bool {
        for frame in snapshot_frames(snapshot, MAX_SNAPSHOT_FRAME) {
            if self.send(Some(frame)).is_err() {
                return false;
            }
        }
        true
    }
}

/// Split a repaint into frames of at most `limit` bytes, never cutting through
/// the middle of a character.
///
/// Consecutive `s` frames concatenate: a repaint is escape sequences bound for a
/// terminal, and a terminal reads a byte stream, so where the pieces were cut
/// makes no difference to what it draws. Where it is cut matters for one reason
/// only — the server decodes each payload on its own before forwarding it, so a
/// character straddling two frames would reach the browser as a pair of
/// replacement characters and stay wrong until the next repaint.
///
/// Always at least one frame, including for an empty repaint: the server folds
/// output into the browser's stream until a repaint arrives, and a repaint that
/// is never sent is one it waits out its whole timeout for.
pub(super) fn snapshot_frames(snapshot: &[u8], limit: usize) -> Vec<Frame> {
    let mut frames = Vec::new();
    let mut rest = snapshot;
    while rest.len() > limit {
        // `state_formatted` is UTF-8, so the boundary is at most three bytes
        // back; a `limit` smaller than one character is not a shape this is ever
        // called with, and cutting is still better than not terminating.
        let mut cut = limit;
        while cut > 0 && rest[cut] & 0b1100_0000 == 0b1000_0000 {
            cut -= 1;
        }
        if cut == 0 {
            cut = limit;
        }
        frames.push(Frame::raw(proto::SNAPSHOT, &rest[..cut]));
        rest = &rest[cut..];
    }
    frames.push(Frame::raw(proto::SNAPSHOT, rest));
    frames
}
