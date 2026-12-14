//! Per-terminal state: the replay buffer, listener fan-out, client attachments and UTF-8 carry.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use droppen_pty as shim;
use droppen_pty::proto::{self, Frame, Resize};
use droppen_pty::sidecar::Sidecars;

use super::link::terminate_shim;
use super::{Chunk, ExitHook, TerminalInfo, BUFFER_CAP, EXIT_NOTE, LISTENER_QUEUE_CAP};
#[cfg(doc)]
use super::{CreateSpec, Registry};

/// What a terminal would replay to the next client to attach.
#[derive(Default)]
pub(super) struct Replay {
    /// Recent output, capped at [`BUFFER_CAP`].
    pub(super) buffer: String,
    /// Output collected since the last flush, not yet sent to listeners.
    pub(super) pending: String,
}

/// One attached client's queue.
struct Sink {
    id: u64,
    tx: mpsc::UnboundedSender<Chunk>,
    /// Bytes handed to `tx` that the client has not taken off it yet.
    queued: Arc<AtomicUsize>,
}

impl Sink {
    /// Queue `chunk`, or refuse it and disconnect a client that is not keeping up.
    ///
    /// Returns whether the sink is still worth keeping. The queue is unbounded
    /// at the channel level on purpose: the link must never block on a browser,
    /// so the backpressure is applied to the *client* instead.
    fn offer(&self, chunk: &Arc<str>) -> bool {
        if self.queued.load(Ordering::SeqCst) + chunk.len() > LISTENER_QUEUE_CAP {
            let _ = self.tx.send(Chunk::TooSlow);
            return false;
        }
        self.queued.fetch_add(chunk.len(), Ordering::SeqCst);
        self.tx.send(Chunk::Data(chunk.clone())).is_ok()
    }
}

/// Everyone currently watching one terminal.
#[derive(Default)]
pub(super) struct Listeners {
    next_id: u64,
    sinks: Vec<Sink>,
}

/// One terminal: its shim, its replay buffer and its watchers.
pub(super) struct Entry {
    /// Creation order. A `HashMap` iterates arbitrarily and rehashes as it
    /// grows, while the web renders `terminals` unsorted
    /// (`web/src/features/terminals/terminals-view.tsx`), so without this the
    /// user's tabs would reshuffle between polls — and after a restart, which is
    /// why it is also in the meta file.
    pub(super) seq: u64,
    pub(super) info: Mutex<TerminalInfo>,
    pub(super) replay: Mutex<Replay>,
    pub(super) listeners: Mutex<Listeners>,
    /// Frames for the shim, drained by the link task.
    pub(super) outbound: mpsc::UnboundedSender<Frame>,
    /// Whether the link task is holding a live link to the shim right now.
    ///
    /// Nothing about a send says this, and that is what makes the failure quiet:
    /// `outbound` is unbounded, so a keystroke is accepted just as cheerfully
    /// while the link task sits inside [`Entry::relink`] backing off with nobody
    /// draining the channel — and just as cheerfully after the task has returned
    /// for good. A terminal in either state lists, attaches and repaints an
    /// entirely normal-looking screen while swallowing everything typed into it.
    ///
    /// A `watch` rather than a bare `AtomicBool` because a client that has been
    /// told the terminal is unreachable has to be *woken* when it stops being;
    /// see [`Attachment::link_changes`].
    pub(super) linked: watch::Sender<bool>,
    /// The four files this terminal owns under the instance directory.
    pub(super) sidecars: Sidecars,
    /// The shim process, for the fallback kill when the link is unusable.
    pub(super) shim_pid: u32,
    /// The shell's pid — and process group — as the shim reported it.
    pub(super) shell_pid: AtomicU32,
    /// The link task saw the process exit: an `x` frame, a tombstone or a dead
    /// shell. From then on the two pids above are history, and either may
    /// already belong to an unrelated process.
    pub(super) exited: AtomicBool,
    /// Server-side exit hook; taken once so it runs exactly once.
    pub(super) on_exit: Mutex<Option<ExitHook>>,
    /// Absolute offset of the output consumed from the shim.
    pub(super) cursor: AtomicU64,
    /// The cursor value last written to disk.
    pub(super) flushed: AtomicU64,
    /// Cancelling this detaches the link and leaves the shim running.
    pub(super) detach: CancellationToken,
    /// [`Registry::kill_terminal`] ended this terminal.
    ///
    /// What tells the two reasons for cancelling [`Entry::detach`] apart.
    /// Shutdown detaches so that the next server can adopt a shell that is still
    /// running, and has nothing to tell anyone. A kill detaches only as a
    /// backstop, once the shell is already gone, and the clients still attached
    /// are owed the same exit note a natural exit gives them. See [`Entry::cut`].
    pub(super) killed: AtomicBool,
    /// This terminal's width is the server's business, not a browser pane's.
    /// See [`CreateSpec::size`].
    pub(super) size_locked: AtomicBool,
}

impl Entry {
    /// Add `chunk` to the not-yet-flushed output, returning its new length.
    pub(super) fn push_pending(&self, chunk: &str) -> usize {
        let mut replay = self.replay.lock().expect("terminal replay poisoned");
        replay.pending.push_str(chunk);
        replay.pending.len()
    }

    /// Move the pending output into the replay buffer and out to every listener.
    pub(super) fn flush(&self) {
        let mut replay = self.replay.lock().expect("terminal replay poisoned");
        self.flush_locked(&mut replay);
    }

    /// [`Entry::flush`], for a caller already holding the replay lock.
    ///
    /// The broadcast happens under that lock too. [`Entry::attach`] takes it to
    /// read the replay and register its listener as one step, so each chunk
    /// either goes into that replay or onto that listener's queue, never both
    /// and never neither.
    fn flush_locked(&self, replay: &mut Replay) {
        if replay.pending.is_empty() {
            return;
        }
        let chunk = std::mem::take(&mut replay.pending);
        replay.buffer.push_str(&chunk);
        replay.buffer.truncate_front(BUFFER_CAP);
        self.broadcast(&chunk);
    }

    /// Send one already-flushed chunk to every attached client. Called with the
    /// replay lock held; see [`Entry::flush_locked`].
    fn broadcast(&self, chunk: &str) {
        let chunk: Arc<str> = Arc::from(chunk);
        let mut listeners = self.listeners.lock().expect("terminal listeners poisoned");
        listeners.sinks.retain(|sink| sink.offer(&chunk));
    }

    /// Mark the process gone and append the note every client repaints.
    pub(super) fn note_exit(&self) {
        self.exited.store(true, Ordering::SeqCst);
        self.announce_exit();
    }

    /// Append the exit note every client repaints, and send it to those
    /// attached now.
    fn announce_exit(&self) {
        let mut replay = self.replay.lock().expect("terminal replay poisoned");
        replay.buffer.push_str(EXIT_NOTE);
        replay.buffer.truncate_front(BUFFER_CAP);
        self.broadcast(EXIT_NOTE);
    }

    /// What the link task does when [`Entry::detach`] stops it before the shim
    /// has reported an exit.
    ///
    /// On shutdown the shell lives on, so this flushes and says nothing more. On
    /// a killed terminal the shell is gone, and leaving out the exit note would
    /// leave every attached client with a frozen pane that still looks live, on
    /// a terminal no longer in the list.
    ///
    /// The note is announced without marking the entry [`Entry::exited`]: a cut
    /// link has not seen the process end, and the reaper and
    /// [`Registry::kill_all`] may still have to signal it.
    pub(super) fn cut(&self) {
        self.set_linked(false);
        self.flush();
        if self.killed.load(Ordering::SeqCst) && !self.exited.load(Ordering::SeqCst) {
            self.announce_exit();
        }
    }

    /// Run the exit hook, whether the process died on its own or was killed.
    pub(super) fn finish(&self, exit_code: i32) {
        let hook = self.on_exit.lock().expect("terminal exit hook poisoned").take();
        let Some(hook) = hook else { return };
        // A wizard's bookkeeping must not take the terminal module down with it.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || hook(exit_code))).is_err() {
            tracing::error!("a terminal exit hook panicked");
        }
    }

    /// Advance the consumed offset, recording it if it has moved far enough.
    pub(super) fn advance(&self, bytes: u64) {
        let cursor = self.cursor.fetch_add(bytes, Ordering::SeqCst) + bytes;
        if cursor.saturating_sub(self.flushed.load(Ordering::SeqCst)) >= shim::CURSOR_FLUSH_EVERY {
            self.persist_cursor();
        }
    }

    /// Set the consumed offset outright — what a gap frame does.
    pub(super) fn set_cursor(&self, cursor: u64) {
        self.cursor.store(cursor, Ordering::SeqCst);
        self.persist_cursor();
    }

    /// Write the consumed offset to disk now.
    pub(super) fn persist_cursor(&self) {
        let cursor = self.cursor.load(Ordering::SeqCst);
        self.flushed.store(cursor, Ordering::SeqCst);
        self.sidecars.write_cursor(cursor);
    }

    /// Send a frame to the shim. Queued, never awaited: a handler must not wait
    /// on a socket.
    ///
    /// The frame is queued even when there is no link, deliberately: a reconnect
    /// that lands a second later should still deliver what was typed during it.
    /// The send's own result is not worth checking — see [`Entry::linked`] for
    /// why it is not the question — so callers who need to know whether anything
    /// will come of this ask [`Entry::is_linked`].
    pub(super) fn tell(&self, frame: Frame) {
        let _ = self.outbound.send(frame);
    }

    /// Whether a frame sent now has a live link on the other end to carry it.
    fn is_linked(&self) -> bool {
        *self.linked.borrow()
    }

    /// Record that the link came up or went down.
    ///
    /// Only a real transition notifies, so a client watching does not blink once
    /// per failed retry through a long outage.
    pub(super) fn set_linked(&self, linked: bool) {
        self.linked.send_if_modified(|current| std::mem::replace(current, linked) != linked);
    }

    /// Register a listener and hand back the client's handle on this terminal.
    ///
    /// Split out of [`Registry::attach`] so it can be reached with an entry and
    /// nothing else, which is what the unit tests have.
    pub(super) fn attach(self: &Arc<Self>) -> Attachment {
        let (tx, rx) = mpsc::unbounded_channel();
        let queued = Arc::new(AtomicUsize::new(0));
        // The replay is read and the listener registered under one hold of the
        // replay lock, which every flush also broadcasts under. Done as two
        // steps, a flush between them sent its chunk to everyone but this
        // client, after a replay that did not have it yet. And output still
        // pending was sent twice: in the replay, then again by the flush.
        let mut buffered = self.replay.lock().expect("terminal replay poisoned");
        // Pending output goes out now, so the repaint is still complete.
        self.flush_locked(&mut buffered);
        let replay = buffered.buffer.clone();
        let listener_id = {
            let mut listeners = self.listeners.lock().expect("terminal listeners poisoned");
            listeners.next_id += 1;
            let listener_id = listeners.next_id;
            listeners.sinks.push(Sink {
                id: listener_id,
                tx,
                queued: queued.clone(),
            });
            listener_id
        };
        drop(buffered);
        Attachment {
            replay,
            entry: Arc::clone(self),
            listener_id,
            queued,
            rx,
        }
    }

    /// Signal the shell's process group and the shim, in that order.
    ///
    /// The order matters: killing the shim first would leave the shell orphaned
    /// with nothing holding its pty.
    ///
    /// Nothing at all once the exit has been seen: by then both pids may have
    /// been reused, and a `SIGKILL` to the group would land on a stranger.
    pub(super) fn signal_directly(&self) {
        if self.exited.load(Ordering::SeqCst) {
            return;
        }
        let shell = self.shell_pid.load(Ordering::SeqCst);
        if shell > 1 {
            shim::child::kill_shell(shell, libc::SIGKILL);
        }
        terminate_shim(self.shim_pid);
    }
}

/// A client's handle on a terminal; dropping it detaches.
pub struct Attachment {
    /// Everything the terminal has produced so far, capped at [`BUFFER_CAP`].
    pub replay: String,
    entry: Arc<Entry>,
    listener_id: u64,
    /// Shared with this client's [`Sink`]: bytes queued but not yet taken.
    queued: Arc<AtomicUsize>,
    pub(super) rx: mpsc::UnboundedReceiver<Chunk>,
}

impl Attachment {
    /// The next coalesced output chunk, or `None` once the terminal is finished.
    ///
    /// [`Chunk::TooSlow`] means this client's queue passed
    /// [`LISTENER_QUEUE_CAP`] and the socket should say so and close.
    pub async fn next_chunk(&mut self) -> Option<Chunk> {
        let chunk = self.rx.recv().await?;
        if let Chunk::Data(data) = &chunk {
            self.queued.fetch_sub(data.len(), Ordering::SeqCst);
        }
        Some(chunk)
    }

    /// Send keystrokes to the process, and say whether they will get there.
    ///
    /// `false` is the state this handle exists to stop hiding: the terminal is
    /// listed, the shell is alive, and the link in between is not — so the
    /// keystroke is queued against a reconnect that may never come. A caller
    /// that ignores the answer is a pane that looks perfectly normal and does
    /// nothing at all.
    pub fn write(&self, data: &str) -> bool {
        self.entry.tell(Frame::raw(proto::INPUT, data.as_bytes().to_vec()));
        self.entry.is_linked()
    }

    /// Whether the server can reach this terminal's shell at the moment.
    pub fn is_linked(&self) -> bool {
        self.entry.is_linked()
    }

    /// A handle that resolves whenever the link goes down or comes back.
    ///
    /// Handed out rather than awaited through `&mut self` because the socket
    /// selects on this and [`Attachment::next_chunk`] at once, and two mutable
    /// borrows of one `Attachment` cannot both live in a `select!`.
    pub fn link_changes(&self) -> watch::Receiver<bool> {
        self.entry.linked.subscribe()
    }

    /// Tell the kernel the window resized, ignoring implausible sizes — and any
    /// size at all on a terminal whose width the server pinned (see
    /// [`CreateSpec::size`]).
    pub fn resize(&self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 || cols >= 1000 || rows >= 1000 || self.entry.size_locked.load(Ordering::SeqCst) {
            return;
        }
        self.entry.tell(Frame::json(proto::RESIZE, &Resize { cols, rows }));
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let mut listeners = self.entry.listeners.lock().expect("terminal listeners poisoned");
        listeners.sinks.retain(|sink| sink.id != self.listener_id);
    }
}

/// Take every complete character out of `carry`, leaving a partial multi-byte
/// sequence behind for the next read.
///
/// A pty read can land anywhere, including the middle of a UTF-8 sequence, and
/// the frames going out are text — so a naive `from_utf8_lossy` per read would
/// permanently corrupt any character unlucky enough to straddle two reads.
pub(super) trait Utf8CarryExt {
    /// Every complete character, leaving a partial one behind.
    fn take_utf8(&mut self) -> String;
}

impl Utf8CarryExt for Vec<u8> {
    fn take_utf8(&mut self) -> String {
        let mut out = String::new();
        loop {
            match std::str::from_utf8(self) {
                Ok(text) => {
                    out.push_str(text);
                    self.clear();
                    return out;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    out.push_str(std::str::from_utf8(&self[..valid]).expect("valid_up_to is a char boundary"));
                    match error.error_len() {
                        // Truncated, not invalid: keep the tail for the next read.
                        None => {
                            self.drain(..valid);
                            return out;
                        }
                        Some(len) => {
                            out.push('\u{fffd}');
                            self.drain(..valid + len);
                        }
                    }
                }
            }
        }
    }
}

/// Keep the last `cap` bytes of `text`, cutting on a character boundary.
///
/// This slices bytes, so a buffer holding wide characters keeps somewhat fewer
/// than `cap` of them. The cap is a memory bound, not part of the contract.
pub(super) trait ReplayTextExt {
    /// Keep the last `cap` bytes, cutting on a character boundary.
    fn truncate_front(&mut self, cap: usize);
}

impl ReplayTextExt for String {
    fn truncate_front(&mut self, cap: usize) {
        if self.len() <= cap {
            return;
        }
        let mut cut = self.len() - cap;
        while cut < self.len() && !self.is_char_boundary(cut) {
            cut += 1;
        }
        self.drain(..cut);
    }
}
