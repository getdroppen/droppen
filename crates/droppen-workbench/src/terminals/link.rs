//! Shim spawning, link loop, frame ingestion, reconnection and reaping.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

use droppen_base::process_env::Env;
use droppen_pty::client::{self, Link};
use droppen_pty::proto::{self, Frame, Meta};
use droppen_pty::sidecar::Sidecars;
use droppen_pty::{self as shim, gap_note};

use super::entry::{Entry, Utf8CarryExt};
use super::registry::Registry;
use super::{
    DataHook, EXIT_FRAME_GRACE, FLUSH_CAP, FLUSH_INTERVAL, REAP_AFTER, RECONNECT_MAX, RECONNECT_MIN, SNAPSHOT_TIMEOUT, SPAWN_TIMEOUT, TOMBSTONE_GRACE,
};

/// Starting a terminal's shim from the files it will leave: the argv the shim
/// parses is the pty crate's, the spawn is the terminals'.
pub(super) trait SpawnShimExt {
    async fn spawn_shim(&self, program: &str, args: &[String], workdir: &str, env: &Env, size: Option<(u16, u16)>) -> std::io::Result<u32>;
}

impl SpawnShimExt for Sidecars {
    /// Spawn a shim, detached, and return its pid.
    ///
    /// Every flag here is load-bearing. `process_group(0)` takes the shim out
    /// of the server's process group, so a `kill` aimed at the server — or a
    /// shell that signals the whole group on Ctrl-C — does not take the
    /// terminals with it. `kill_on_drop(false)` keeps tokio from tidying it
    /// away when the handle goes. Null stdio means the shim never holds a
    /// descriptor onto anything the server owns; it speaks over its socket and
    /// nothing else.
    async fn spawn_shim(&self, program: &str, args: &[String], workdir: &str, env: &Env, size: Option<(u16, u16)>) -> std::io::Result<u32> {
        let mut command = tokio::process::Command::new(shim::shim_program());
        command
            .arg("pty-shim")
            .arg("--socket")
            .arg(self.socket())
            .arg("--exit-file")
            .arg(self.exit());
        // Before the `--`, so the shim opens the pty at this size rather than
        // being resized into it after the child has already read its width.
        if let Some((cols, rows)) = size {
            command.arg("--cols").arg(cols.to_string()).arg("--rows").arg(rows.to_string());
        }
        command.arg("--").arg(program).args(args);
        // A working directory that does not exist would fail the spawn
        // outright, so the shim inherits the server's own. The recorded `cwd`
        // stays the requested one either way.
        if Path::new(workdir).is_dir() {
            command.current_dir(workdir);
        }
        command.env_clear();
        command.envs(env);
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            // stderr is kept, where the other two are not, because it is where
            // a panic goes. A shim that dies loudly is easy; one that loses a
            // thread and keeps running is the failure worth a log, and with
            // stderr pointed at `/dev/null` the message naming the line that
            // panicked would be gone. Best effort: a shim that cannot be given
            // a log file is still worth starting, so this falls back to
            // discarding it.
            .stderr(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.stderr())
                    .map(std::process::Stdio::from)
                    .unwrap_or_else(|_| std::process::Stdio::null()),
            )
            .kill_on_drop(false)
            .process_group(0);

        let mut child = command.spawn()?;
        let pid = child.id().unwrap_or(0);
        // Reaped explicitly rather than left to the orphan queue: while this
        // server lives the shim is its child, and an unreaped exit is a zombie
        // for as long as the server runs.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        Ok(pid)
    }
}

/// `SIGTERM` a shim by pid.
///
/// Killing the shim is what actually ends a terminal whose shell will not go on
/// its own: an interactive login shell ignores `SIGTERM`, but it cannot ignore
/// its pty master being closed by a shim that is no longer there.
pub(super) fn terminate_shim(pid: u32) {
    if pid <= 1 {
        return;
    }
    // SAFETY: a `SIGTERM` to a pid this process spawned, guarded above against
    // the two wildcard values.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
}

/// Connect to a shim that may not have finished binding yet.
pub(super) async fn await_link(socket: &Path, cursor: u64) -> Result<Link, client::LinkError> {
    let deadline = Instant::now() + SPAWN_TIMEOUT;
    loop {
        match client::connect(socket, cursor).await {
            Ok(link) => return Ok(link),
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
}

/// Hand a link to its task.
pub(super) fn start_link(
    registry: Weak<Registry>,
    entry: Arc<Entry>,
    link: Link,
    outbound: mpsc::UnboundedReceiver<Frame>,
    on_data: Option<DataHook>,
    carry: Vec<u8>,
) {
    let id = entry.sidecars.id().to_string();
    tokio::spawn(
        LinkTask {
            registry,
            id,
            entry,
            link,
            outbound,
            on_data,
            carry,
        }
        .run(),
    );
}

/// Read the identity of every scanned id, in the order the user's tabs are in.
///
/// A pass of its own, ahead of the adoption itself, because it is the cheap half
/// — one small file read each, no shim involved — and everything the concurrent
/// half needs decided up front depends on having seen all of them: the cap, and
/// the sequence a terminal created later has to sort after.
///
/// An id with no meta file is not a terminal at all. It is debris from a crash
/// between spawning a shim and recording what it was, and is swept here rather
/// than being handed to a handshake that has nothing to identify.
pub(super) async fn identify(dir: &Path, ids: &[String]) -> Vec<(Meta, Sidecars)> {
    let mut candidates = Vec::with_capacity(ids.len());
    for id in ids {
        let sidecars = Sidecars::new(dir, id);
        let Some(meta) = sidecars.read_meta().await else {
            tracing::info!(%id, "sweeping pty-shim debris with no identity");
            sidecars.remove_all();
            continue;
        };
        candidates.push((meta, sidecars));
    }
    candidates.sort_by_key(|(meta, _)| meta.created_seq);
    candidates
}

impl Entry {
    /// Ask an adopted shim to repaint, and fold everything up to the reply into the
    /// replay buffer.
    ///
    /// The exchange is done here, synchronously, rather than left to the link task,
    /// because the terminal is about to be listed: `GET /api/terminals` promising a
    /// terminal whose pane is blank for another few hundred milliseconds is the
    /// restart looking broken at exactly the moment it worked.
    ///
    /// Bounded, though. A shim that will not answer must not stop the server from
    /// listening; the terminal is still adopted and simply gets its screen from the
    /// next output the shell produces.
    pub(super) async fn adopt_snapshot(self: &Arc<Self>, mut link: Link) -> (Link, Vec<u8>) {
        let mut carry = Vec::new();
        if link.send(&Frame::empty(proto::SNAPSHOT)).await.is_err() {
            return (link, carry);
        }
        let deadline = Instant::now() + SNAPSHOT_TIMEOUT;
        loop {
            let Ok(Some(frame)) = tokio::time::timeout_at(deadline, link.recv()).await else {
                tracing::warn!(id = self.sidecars.id(), "a shim did not repaint in time; adopting it anyway");
                break;
            };
            // Anything before the repaint is backlog the shim owed us, and it is
            // folded in exactly as the link task would have folded it.
            let ingested = self.ingest(frame, &mut carry, None);
            if matches!(ingested, Ingested::Repaint | Ingested::Exited(_)) {
                break;
            }
        }
        self.flush();
        (link, carry)
    }
}

/// State owned by one terminal's link task.
pub(super) struct LinkTask {
    /// Registry holding this terminal, upgraded on exit to reap the entry.
    pub(super) registry: Weak<Registry>,
    /// Terminal identifier used as the key in [`Registry`].
    pub(super) id: String,
    /// Shared per-terminal state (replay buffer, listeners, sidecars, detach token).
    pub(super) entry: Arc<Entry>,
    /// Live unix-socket connection to the terminal's pty shim.
    pub(super) link: Link,
    /// Outbound frames queued for the shim via [`Entry::tell`] (input, resize, snapshot, kill).
    pub(super) outbound: mpsc::UnboundedReceiver<Frame>,
    /// Optional raw output scanner invoked before flush coalescing.
    pub(super) on_data: Option<DataHook>,
    /// Trailing UTF-8 bytes split across frame boundaries, updated by [`Entry::ingest`]
    /// (seeded from [`Entry::adopt_snapshot`], empty for a newly spawned shim).
    pub(super) carry: Vec<u8>,
}

impl LinkTask {
    /// One terminal's link: frames in, frames out, and the reconnect in between.
    pub(super) async fn run(self) {
        let Self {
            registry,
            id,
            entry,
            mut link,
            mut outbound,
            on_data,
            mut carry,
        } = self;
        let mut flush_at: Option<Instant> = None;
        // When output last went out: a chunk after a quiet interval is flushed at
        // once, a chunk within one waits for the interval's end.
        let mut flushed_at: Option<Instant> = None;

        let exit_code = 'linked: loop {
            loop {
                tokio::select! {
                    biased;
                    () = entry.detach.cancelled() => {
                        entry.cut();
                        return;
                    }
                    frame = link.recv() => match frame {
                        Some(frame) => match entry.ingest( frame, &mut carry, on_data.as_ref()) {
                            Ingested::Nothing => {}
                            Ingested::Data => {
                                let now = Instant::now();
                                if entry.replay.lock().expect("terminal replay poisoned").pending.len() >= FLUSH_CAP {
                                    entry.flush();
                                    flush_at = None;
                                    flushed_at = Some(now);
                                    // A burst must not go out in one go. Frames
                                    // that piled up while this task waited for the
                                    // CPU are all ready at once, and one poll may
                                    // ingest a hundred of them at up to 256 KiB
                                    // each. That put more than `LISTENER_QUEUE_CAP`
                                    // into every client's queue before any socket
                                    // task had run, and cut off a client that was
                                    // keeping up perfectly well. Yielding after each
                                    // full flush gives every socket a turn, so the
                                    // cap measures the client, not the scheduler.
                                    tokio::task::yield_now().await;
                                } else if flush_at.is_none() {
                                    match flushed_at {
                                        Some(last) if now < last + FLUSH_INTERVAL => flush_at = Some(last + FLUSH_INTERVAL),
                                        _ => {
                                            entry.flush();
                                            flushed_at = Some(now);
                                        }
                                    }
                                }
                            }
                            // A repaint is the whole point of reattaching: it goes
                            // out now rather than in 16 ms.
                            Ingested::Repaint => {
                                entry.flush();
                                flush_at = None;
                            }
                            Ingested::Exited(code) => break 'linked code,
                        },
                        // The shim went away. It may be restarting nothing at all —
                        // a shim does not restart — so this is either a socket that
                        // dropped under us or a shell that died while we were not
                        // looking. `relink` decides which.
                        None => break,
                    },
                    Some(frame) = outbound.recv() => {
                        if link.send(&frame).await.is_err() {
                            break;
                        }
                    }
                    () = deadline(flush_at) => {
                        entry.flush();
                        flush_at = None;
                        flushed_at = Some(Instant::now());
                    }
                }
            }

            // Out of the inner loop means there is no link and, until there is one
            // again, nobody draining `outbound`. Say so *before* the backoff rather
            // than after it: those seconds are the whole window in which a user
            // types into a terminal that cannot hear them.
            entry.set_linked(false);
            entry.flush();
            match entry.relink().await {
                Relinked::Attached(fresh) => {
                    link = fresh;
                    entry.set_linked(true);
                }
                Relinked::Exited(code) => break 'linked code,
                Relinked::Detached => {
                    entry.cut();
                    return;
                }
            }
        };

        // Down for good, and for a different reason than a reconnect: the entry
        // lingers for [`REAP_AFTER`] so attached clients read the exit note, and it
        // must not spend that time claiming a link it will never have again.
        entry.set_linked(false);
        entry.flush();
        entry.note_exit();
        entry.finish(exit_code);
        // The shell is gone for good, so nothing here is adoptable any more.
        entry.sidecars.remove_all();

        // Keep the entry around briefly so attached clients see the exit note.
        tokio::time::sleep(REAP_AFTER).await;
        if let Some(registry) = registry.upgrade() {
            registry.entries.lock().expect("terminal registry poisoned").remove(&id);
        }
    }
}

/// What one inbound frame did.
pub(super) enum Ingested {
    /// Nothing the browser cares about.
    Nothing,
    /// Output was buffered.
    Data,
    /// A screen repaint was buffered, and should go out immediately.
    Repaint,
    /// The shell exited.
    Exited(i32),
}

impl Entry {
    /// Fold one frame from the shim into the browser-facing stream.
    pub(super) fn ingest(&self, frame: Frame, carry: &mut Vec<u8>, on_data: Option<&DataHook>) -> Ingested {
        match frame.kind {
            proto::OUTPUT => {
                self.advance(frame.payload.len() as u64);
                carry.extend_from_slice(&frame.payload);
                let text = carry.take_utf8();
                if text.is_empty() {
                    return Ingested::Nothing;
                }
                // Scanners see the raw stream: coalescing is a transport concern,
                // and a token could otherwise be split across two flushes for good.
                if let Some(hook) = on_data {
                    hook(&text);
                }
                self.push_pending(&text);
                Ingested::Data
            }
            proto::GAP => {
                let Some(gap) = frame.parse::<proto::Gap>() else {
                    return Ingested::Nothing;
                };
                // A partial character from before the gap cannot be completed by
                // anything after it.
                carry.clear();
                self.set_cursor(gap.to);
                let note = gap_note(gap.lost());
                tracing::warn!(lost = gap.lost(), "a terminal lost output to its shim's ring");
                if let Some(hook) = on_data {
                    hook(&note);
                }
                self.push_pending(&note);
                Ingested::Repaint
            }
            proto::SNAPSHOT => {
                // A repaint is self-contained escape sequences, not a continuation
                // of the output stream, so it neither uses the carry nor advances
                // the cursor — the shim already sent every byte it reflects.
                carry.clear();
                let text = String::from_utf8_lossy(&frame.payload).into_owned();
                if text.is_empty() {
                    return Ingested::Nothing;
                }
                self.push_pending(&text);
                Ingested::Repaint
            }
            proto::EXIT => Ingested::Exited(frame.parse::<proto::Exit>().map(|exit| exit.code).unwrap_or(-1)),
            _ => Ingested::Nothing,
        }
    }
}

/// What came of trying to get the link back.
enum Relinked {
    /// Reattached, with a repaint already requested.
    Attached(Link),
    /// The shell is gone; this is its status.
    Exited(i32),
    /// The server is shutting down.
    Detached,
}

impl Entry {
    /// Reconnect to a shim, backing off, until it answers or is proven gone.
    ///
    /// The two exits that are not "reconnected" are what keep this from spinning
    /// forever on a shim that will never come back: a tombstone is the shell saying
    /// how it ended, and a dead pid is the shim having been killed without getting
    /// the chance to. Everything else is a socket that may yet come back — a machine
    /// under load, a filesystem that stalled — and is worth waiting for, because on
    /// the other side of it is a live shell.
    async fn relink(self: &Arc<Self>) -> Relinked {
        let mut delay = RECONNECT_MIN;
        loop {
            if self.detach.is_cancelled() {
                return Relinked::Detached;
            }
            if let Some(tombstone) = self.sidecars.read_tombstone().await {
                return Relinked::Exited(tombstone.exit_code);
            }
            let shell = self.shell_pid.load(Ordering::SeqCst);
            if shell > 1 && !droppen_base::procs::alive(shell) {
                tracing::warn!(shell_pid = shell, "a terminal's shell is gone and its shim left no exit file");
                return Relinked::Exited(-1);
            }

            match client::connect(&self.sidecars.socket(), self.cursor.load(Ordering::SeqCst)).await {
                Ok(link) => {
                    self.shell_pid.store(link.shell_pid, Ordering::SeqCst);
                    self.tell(Frame::empty(proto::SNAPSHOT));
                    return Relinked::Attached(link);
                }
                Err(error) => tracing::debug!(%error, "retrying a pty shim link"),
            }

            tokio::select! {
                () = self.detach.cancelled() => return Relinked::Detached,
                () = tokio::time::sleep(delay) => {}
            }
            delay = (delay * 2).min(RECONNECT_MAX);
        }
    }
}

/// Sweep a killed terminal's sidecars once its shim has confirmed the death.
///
/// The `k` frame is the polite path and usually all it takes. The fallback is
/// for the case the frame could not be delivered at all — a link that was
/// reconnecting when the kill arrived — where the pids the hello handed over are
/// the only thing left to act on.
pub(super) async fn reap_killed(registry: Weak<Registry>, entry: Arc<Entry>) {
    let deadline = Instant::now() + TOMBSTONE_GRACE;
    while Instant::now() < deadline && !entry.sidecars.tombstoned() {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    if !entry.sidecars.tombstoned() {
        tracing::warn!(id = entry.sidecars.id(), "a killed terminal left no exit file; signalling it directly");
        entry.signal_directly();
    }
    // The tombstone is the shim's first act on the way out, not its last: the
    // `x` frame follows it once the shim's reader has drained the pty
    // (`droppen_pty::child::Args::run`, steps 1 and 2). Cancelling `detach` as soon as
    // the tombstone appears would beat that frame on a busy machine, and the
    // link task, which checks `detach` first, would stop without noting the
    // exit. So the link task is given time to carry the frame itself and is
    // only cut when it has not, and a cut on a killed terminal still notes
    // the exit (`Entry::cut`).
    let deadline = Instant::now() + EXIT_FRAME_GRACE;
    while Instant::now() < deadline && !entry.exited.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    entry.detach.cancel();
    entry.sidecars.remove_all();
    if let Some(registry) = registry.upgrade() {
        let mut dying = registry.dying.lock().expect("terminal registry poisoned");
        dying.retain(|other| !Arc::ptr_eq(other, &entry));
    }
}

/// Resolves at `deadline`, or never when there is none.
async fn deadline(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
