//! Claude processes that outlive the server.
//!
//! [`super`] drives a CLI the obvious way: spawn `claude --print`, hold its
//! pipes, read until it exits. That works for a run that finishes before the
//! server does, and not otherwise — a pipe dies with whoever holds it, so every
//! self-upgrade takes every in-flight turn with it. A *resident* claude, one
//! process per session fed prompt after prompt over `--input-format
//! stream-json`, cannot be held that way at all: its whole point is to still be
//! there tomorrow.
//!
//! So it is held one process out, exactly as [`droppen_pty`] holds a shell:
//!
//! ```text
//!   server  ──unix socket──▶  session shim  ──pipes──▶  claude
//!   (restarts)                (does not)                (never notices)
//! ```
//!
//! The shim is this same binary under a hidden `session-shim` subcommand,
//! spawned detached and in its own process group. It owns claude's three pipes
//! and nothing else: bytes in one side, bytes out the other, no idea what
//! stream-json is. Deliberately so — the shim's version is pinned by whatever
//! spawned it, so a shim that needs changing is a session that has to die, and
//! the smallest thing that can work is the thing least likely to need changing.
//!
//! # The wire
//!
//! ```text
//!   client → shim, first line:  {"cursor":<stdout bytes already received>}
//!   shim → client, first line:  {"shim_hello":{"claude_pid":N,"total":T}}
//!   then: claude's stdout from that offset on, verbatim, forever.
//! ```
//!
//! Everything the client sends after its first line is claude's stdin, verbatim
//! — with one exception, [`CLOSE_STDIN`], which is how a caller asks for the
//! clean shutdown that a pipe close means and a disconnect must not.
//!
//! The cursor is in the protocol and [`attach`] always sends `0`. That is not an
//! oversight: resuming at a remembered offset trades a correctness anchor for
//! bandwidth nobody is short of, and the anchor — replay everything, let the
//! caller drop what it has already seen by message id — is what makes a
//! reattach after an unclean kill safe. The field stays because removing it
//! would be a protocol change later.
//!
//! # What a disconnected client misses
//!
//! Nothing, until it does. While no client is attached, claude's stdout goes
//! into a bounded ring ([`DEFAULT_BUFFER_BYTES`]) and a reattach replays it. A
//! ring that overflows drops **whole lines** and says so with a
//! `{"shim_gap":{"from":A,"to":B}}` line in the stream: a byte cursor that lands
//! mid-line hands the next reader a headless fragment, and one unparseable line
//! is worth more noise downstream than the loss it stands for.
//!
//! # Exit
//!
//! Order is the contract, and it runs from the record nothing can miss to the
//! one only an attached client sees:
//!
//! 1. claude's stderr tail lands in `--stderr-file` — its last words, which are
//!    the only explanation of a crash that survives;
//! 2. the tombstone lands in `--exit-file`;
//! 3. *then* the stdout stream is closed, so a client that sees EOF can read the
//!    tombstone and find it already there;
//! 4. a short linger, so an attached client drains the tail;
//! 5. the socket is unlinked, and only while the path still names the socket
//!    this shim bound.
//!
//! Steps 2 and 3 in that order are what makes [`attach`]'s corpse guard
//! airtight: a tombstone that exists means claude is gone, so a socket that is
//! still answering during the linger cannot be mistaken for a live session.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};
#[cfg(test)]
use tokio::sync::mpsc;
use tokio::sync::{watch, Mutex as AsyncMutex};

#[cfg(test)]
use droppen_base::procs;

mod client;
mod protocol;
mod reader;

#[cfg(test)]
use client::connect;
#[cfg(any(test, feature = "test-support"))]
pub use client::connect_in_process;
pub use client::{attach, spawn_via_shim, Link, LinkError, Sidecars, Spawn, ATTACH_PATIENCE, SPAWN_PATIENCE};
pub use protocol::{Exit, Output, CLOSE_STDIN, DEFAULT_BUFFER_BYTES, MAX_SHIM_LINE_BYTES};
use protocol::{GAP, HANDSHAKE_TIMEOUT, HELLO};

/// How much of claude's stderr is kept for the tombstone.
const STDERR_TAIL: usize = 64 * 1024;

/// One read from claude's stdout.
const READ_CHUNK: usize = 64 * 1024;

/// The most the shim will hand a client in one write.
const SEND_CHUNK: usize = 256 * 1024;

/// How long the shim waits for clients to drain after claude exits.
const LINGER: Duration = Duration::from_secs(15);

/// How often the linger loop looks again.
const LINGER_POLL: Duration = Duration::from_millis(25);

/// How long an idle replay task waits before checking it is still the client.
const STALE_CHECK: Duration = Duration::from_secs(1);

/// How long claude's pipes are given to reach EOF after it exits.
///
/// Bounded, because they may never: a `Bash` tool call that left something
/// running in the background holds the write end of claude's stdout open for as
/// long as *it* lives, and the shim cannot wait that out — a client waiting for
/// the stream to close would wait with it.
const DRAIN_GRACE: Duration = Duration::from_millis(500);

// ------------------------------------------------------------ the shim process

/// What the shim was told to do.
#[derive(Debug, Clone)]
pub struct Args {
    /// Where to bind the unix socket.
    pub socket: PathBuf,
    /// Where to write claude's stderr tail.
    pub stderr_file: PathBuf,
    /// Where to write the tombstone.
    pub exit_file: PathBuf,
    /// How much stdout to keep for a client that is not attached.
    pub buffer_bytes: usize,
    /// The program to run.
    pub command: String,
    /// Its arguments, `argv[0]` excluded.
    pub args: Vec<String>,
}

/// The `session-shim` command line: its flags, then the mandatory `--` and the
/// command it runs. This is the argv the server spawns.
#[derive(Debug, PartialEq, Eq, clap::Args)]
#[command(name = "session-shim", disable_help_subcommand = true, args_override_self = true)]
pub struct SessionShimArgs {
    /// Where to bind the unix socket.
    #[arg(long, allow_hyphen_values = true)]
    pub socket: PathBuf,
    /// Where to write claude's stderr tail.
    #[arg(long, allow_hyphen_values = true)]
    pub stderr_file: PathBuf,
    /// Where to write the tombstone.
    #[arg(long, allow_hyphen_values = true)]
    pub exit_file: PathBuf,
    /// How much stdout to keep for a client that is not attached.
    #[arg(long, allow_hyphen_values = true)]
    pub buffer_bytes: Option<String>,
    /// The program and its arguments, after the mandatory `--`.
    #[arg(last = true, num_args = 1.., required = true)]
    pub command: Vec<String>,
}

impl SessionShimArgs {
    /// The ring size the command line asked for; a value that cannot be read as
    /// a number is the same as one that was not given.
    fn buffer_bytes(&self) -> usize {
        self.buffer_bytes
            .as_deref()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(DEFAULT_BUFFER_BYTES)
    }

    /// Run the shim over the command this command line names.
    pub async fn run(self) -> Result<(), String> {
        let buffer_bytes = self.buffer_bytes();
        let mut rest = self.command;
        let command = rest.remove(0);
        Args {
            socket: self.socket,
            stderr_file: self.stderr_file,
            exit_file: self.exit_file,
            buffer_bytes,
            command,
            args: rest,
        }
        .run()
        .await
    }
}

/// What one client's replay task is looking at.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// The client's cursor fell out of the ring; tell it so and move it on.
    Gap {
        /// The offset it was at.
        from: u64,
        /// The offset the ring now starts at.
        to: u64,
    },
    /// Bytes to send.
    Bytes(Vec<u8>),
    /// Nothing to send, and there may be more later.
    Idle,
    /// Nothing to send, and there never will be.
    Done,
}

/// claude's stdout, as much of it as is kept.
struct Ring {
    data: VecDeque<u8>,
    /// The absolute stream offset of `data[0]`.
    base: u64,
    /// How many bytes claude has ever written.
    total: u64,
    /// The cap `data` is trimmed back to.
    cap: usize,
    /// Whether the stream is closed for good.
    done: bool,
}

impl Ring {
    /// An empty ring holding at most `cap` bytes.
    fn new(cap: usize) -> Self {
        Self {
            data: VecDeque::new(),
            base: 0,
            total: 0,
            // A zero cap would make every push drop everything it just wrote and
            // the arithmetic below meaningless; one byte is the smallest ring
            // that still behaves like one.
            cap: cap.max(1),
            done: false,
        }
    }

    /// Record what claude wrote, dropping the oldest whole lines if it no longer
    /// fits.
    ///
    /// Whole lines, and that is the entire subtlety here. Trimming to an exact
    /// byte count leaves `base` in the middle of a line, so the next client to
    /// reattach is handed a fragment with no beginning — which is not a
    /// truncated message, it is an unparseable one, and it arrives *before* the
    /// gap line that would explain it. So the trim runs on to the next newline
    /// and `base` always points at the start of a line.
    ///
    /// A ring with no newline in it at all is a single line longer than the
    /// whole buffer, which is pathological and is discarded outright: its
    /// beginning left the window long ago, so keeping the tail cannot make it
    /// parseable again.
    fn push(&mut self, bytes: &[u8]) {
        self.data.extend(bytes);
        self.total += bytes.len() as u64;
        if self.data.len() <= self.cap {
            return;
        }
        let over = self.data.len() - self.cap;
        let cut = self
            .data
            .iter()
            .skip(over)
            .position(|byte| *byte == b'\n')
            .map_or(self.data.len(), |index| over + index + 1);
        self.data.drain(..cut);
        self.base += cut as u64;
    }

    /// What a client sitting at `cursor` should be sent next.
    fn step(&self, cursor: u64, limit: usize) -> Step {
        if cursor < self.base {
            return Step::Gap { from: cursor, to: self.base };
        }
        let available = self.total.saturating_sub(cursor) as usize;
        if available > 0 {
            return Step::Bytes(self.slice_from((cursor - self.base) as usize, available.min(limit)));
        }
        if self.done {
            Step::Done
        } else {
            Step::Idle
        }
    }

    /// `take` bytes from offset `start` within the ring.
    ///
    /// Through `as_slices` rather than the iterator, because a client that has
    /// fallen a hundred megabytes behind would otherwise pay for walking to its
    /// own position on every single read.
    fn slice_from(&self, start: usize, take: usize) -> Vec<u8> {
        let (head, tail) = self.data.as_slices();
        let mut out = Vec::with_capacity(take);
        if start < head.len() {
            let n = take.min(head.len() - start);
            out.extend_from_slice(&head[start..start + n]);
        }
        if out.len() < take {
            let from = start.saturating_sub(head.len());
            let n = (take - out.len()).min(tail.len().saturating_sub(from));
            out.extend_from_slice(&tail[from..from + n]);
        }
        out
    }
}

/// Everything one shim shares between its tasks.
struct Shim {
    ring: Mutex<Ring>,
    /// claude's stdout total, resent on every change so replay tasks can wait
    /// rather than poll.
    grew: watch::Sender<u64>,
    /// claude's stdin, and the one thing in here a client can take away.
    stdin: AsyncMutex<Option<ChildStdin>>,
    /// Bumped for every client accepted, so a stale one stops writing.
    ///
    /// Two clients forwarding at once would interleave bytes mid-line into a
    /// stdin that is parsed as one JSON object per line. The newer connection
    /// wins, because the older one is by definition a server that has gone.
    generation: AtomicU64,
    /// The highest offset any client has been sent, for the exit linger.
    drained_to: AtomicU64,
    /// Whether anybody has ever attached.
    ///
    /// Without it, a claude that dies before its server has finished connecting
    /// — a bad `--resume` id is the everyday case — would find no clients, drain
    /// instantly and unlink a socket the server is at that moment dialling.
    attached: AtomicBool,
    /// claude's pid, which is also its process group.
    claude_pid: u32,
}

impl Shim {
    /// Record that a client has been sent everything up to `cursor`.
    fn note_drained(&self, cursor: u64) {
        self.drained_to.fetch_max(cursor, Ordering::SeqCst);
    }

    /// Close the stream for good and wake everyone waiting on it.
    fn finish(&self) {
        let total = {
            let mut ring = self.ring.lock().expect("session-shim ring poisoned");
            ring.done = true;
            ring.total
        };
        self.grew.send_replace(total);
    }
}

impl Args {
    /// Run one shim to completion: spawn claude, serve it, bury it.
    pub async fn run(self) -> Result<(), String> {
        let args = self;
        // The environment and working directory are this process's, inherited:
        // whoever spawned the shim scrubbed them once, and a second copy of that
        // policy here could disagree with it after an upgrade. Scrubbing again
        // would also drop the session's own notify channel, which the server adds
        // after its scrub (`notify::inject::decorate`).
        let mut command = Command::new(&args.command);
        command
            .args(&args.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // claude gets a process group of its own, so the interrupt ladder can
            // reach every process a tool call started and nothing of the shim's, and
            // so a signal aimed at the shim never takes claude down implicitly.
            .process_group(0);
        let mut child = command
            .spawn()
            .map_err(|error| format!("session-shim: cannot spawn {:?}: {error}", args.command))?;
        let claude_pid = child.id().unwrap_or(0);
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        // Bind before anything else can be told about this session: whoever spawned
        // us starts dialling the moment `spawn` returns.
        let _ = std::fs::remove_file(&args.socket);
        let listener = bind_socket(&args.socket, args.stderr_file.parent())?;
        // Recorded now, compared at unlink time: see `unlink_if_ours`.
        let identity = droppen_pty::child::path_identity(&args.socket);

        let (grew, _) = watch::channel(0u64);
        let shim = Arc::new(Shim {
            ring: Mutex::new(Ring::new(args.buffer_bytes)),
            grew,
            stdin: AsyncMutex::new(Some(stdin)),
            generation: AtomicU64::new(0),
            drained_to: AtomicU64::new(0),
            attached: AtomicBool::new(false),
            claude_pid,
        });

        let mut recording = tokio::spawn(record_stdout(stdout, shim.clone()));
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let keeping = tokio::spawn(keep_stderr_tail(stderr, tail.clone()));
        // Accepting runs for the shim's whole life, the linger included: a server
        // that connects *after* claude died still has to be told that it did.
        let accepting = tokio::spawn(accept_loop(listener, shim.clone()));

        let status = child
            .wait()
            .await
            .map_err(|error| format!("session-shim: cannot wait for {:?}: {error}", args.command))?;

        // Order from here to the end of the function is the contract. Nothing below
        // may be reordered without breaking a restart that lands in the middle of it.

        // 1. Both pipes get a bounded moment to reach EOF, so `total` is final and
        //    the stderr tail is whole before either is reported. Bounded because a
        //    grandchild that inherited them may hold either open indefinitely.
        let _ = tokio::time::timeout(DRAIN_GRACE, &mut recording).await;
        let _ = tokio::time::timeout(DRAIN_GRACE, keeping).await;

        // 2. claude's last words, which are the only account of a crash that
        //    survives the process that crashed.
        write_stderr_tail(&args.stderr_file, &tail);

        // 3. The tombstone, before the stream closes, so a client that reacts to EOF
        //    by reading it always finds it there.
        write_tombstone(&args.exit_file, &status);

        // 4. And only now the half-close, which is how an attached client learns
        //    claude is gone.
        recording.abort();
        shim.finish();

        // 5. Linger, so an attached client drains the tail — and so a server that
        //    has not managed to connect yet still can.
        let deadline = std::time::Instant::now() + LINGER;
        while std::time::Instant::now() < deadline {
            let total = shim.ring.lock().expect("session-shim ring poisoned").total;
            let waiting = !shim.attached.load(Ordering::SeqCst) || shim.drained_to.load(Ordering::SeqCst) < total;
            if !waiting {
                break;
            }
            tokio::time::sleep(LINGER_POLL).await;
        }

        // 6. The socket last, and guarded: by this point a successor shim may have
        //    bound a fresh one at the same path, and unlinking by name would strand
        //    a session that nothing is wrong with.
        accepting.abort();
        droppen_pty::child::unlink_if_ours(&args.socket, identity);
        Ok(())
    }
}

/// Bind the session socket, making its directory again if it has just gone.
///
/// The spawner made the directory a moment ago, so the ordinary path is one
/// `bind`. The retry is for the same race [`droppen_pty::sidecar::
/// ensure_socket_dir`] documents from the other side: the `/tmp` directory is
/// shared by an instance's shims and its last user removes it on the way out, so
/// an outgoing shim can take it between the spawner making it and this `bind`.
/// Losing a whole session — that is what a shim failing to start costs — to a
/// tidy-up two processes away is not a trade worth making.
fn bind_socket(socket: &Path, beside: Option<&Path>) -> Result<UnixListener, String> {
    let failed = |error: std::io::Error| format!("session-shim: cannot bind {}: {error}", socket.display());
    match UnixListener::bind(socket) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            droppen_pty::sidecar::ensure_socket_dir(socket, beside.unwrap_or(Path::new("")))
                .map_err(|error| format!("session-shim: cannot make the directory for {}: {error}", socket.display()))?;
            UnixListener::bind(socket).map_err(failed)
        }
        settled => settled.map_err(failed),
    }
}

/// Read claude's stdout into the ring for as long as it produces any.
///
/// Deliberately does not close the stream when the pipe ends: only [`Args::run`]
/// does that, and only after the tombstone is on disk.
async fn record_stdout(mut stdout: ChildStdout, shim: Arc<Shim>) {
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        let read = match stdout.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let total = {
            let mut ring = shim.ring.lock().expect("session-shim ring poisoned");
            ring.push(&buf[..read]);
            ring.total
        };
        shim.grew.send_replace(total);
    }
}

/// Keep the last [`STDERR_TAIL`] bytes of claude's stderr.
async fn keep_stderr_tail(mut stderr: ChildStderr, tail: Arc<Mutex<VecDeque<u8>>>) {
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        let read = match stderr.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let mut tail = tail.lock().expect("session-shim stderr tail poisoned");
        tail.extend(&buf[..read]);
        let len = tail.len();
        if len > STDERR_TAIL {
            tail.drain(..len - STDERR_TAIL);
        }
    }
}

/// Write what was kept of claude's stderr.
fn write_stderr_tail(path: &Path, tail: &Mutex<VecDeque<u8>>) {
    let bytes: Vec<u8> = tail.lock().expect("session-shim stderr tail poisoned").iter().copied().collect();
    if let Err(error) = std::fs::write(path, bytes) {
        tracing::error!(path = %path.display(), %error, "session-shim: cannot write the stderr file");
    }
}

/// Write the tombstone, the one record that outlives everything else.
fn write_tombstone(path: &Path, status: &ExitStatus) {
    use std::os::unix::process::ExitStatusExt;
    let exit = Exit {
        status: status.code(),
        signal: status.signal(),
        at: droppen_base::time::iso8601(std::time::SystemTime::now()),
    };
    match serde_json::to_vec(&exit) {
        Ok(encoded) => {
            if let Err(error) = std::fs::write(path, encoded) {
                tracing::error!(path = %path.display(), %error, "session-shim: cannot write the exit file");
            }
        }
        Err(error) => tracing::error!(%error, "session-shim: cannot encode the exit file"),
    }
}

/// Accept clients for as long as the shim lives.
async fn accept_loop(listener: UnixListener, shim: Arc<Shim>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(serve_client(stream, shim.clone()));
            }
            Err(error) => {
                tracing::warn!(%error, "session-shim: accept failed");
                // A listener that cannot accept will not start again on its own;
                // claude is still fine, so keep it and let the next boot decide.
                tokio::time::sleep(LINGER_POLL).await;
            }
        }
    }
}

/// Serve one client: handshake, then a stream in each direction.
async fn serve_client(stream: UnixStream, shim: Arc<Shim>) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);

    let mut first = String::new();
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, reader.read_line(&mut first)).await {
        Ok(Ok(read)) if read > 0 => {}
        _ => return,
    }
    let (cursor, total) = {
        let ring = shim.ring.lock().expect("session-shim ring poisoned");
        let asked = serde_json::from_str::<serde_json::Value>(&first)
            .ok()
            .and_then(|value| value.get("cursor").and_then(serde_json::Value::as_u64))
            .unwrap_or(0);
        // Clamped, because a cursor past the end of the stream is a client whose
        // record disagrees with reality, and the only defensible answer is
        // "everything from here on".
        (asked.min(ring.total), ring.total)
    };
    let hello = format!("{{\"{HELLO}\":{{\"claude_pid\":{},\"total\":{total}}}}}\n", shim.claude_pid);
    if write.write_all(hello.as_bytes()).await.is_err() {
        return;
    }
    let _ = write.flush().await;

    // Only now does this connection count as the client — after it has proved it
    // speaks the protocol. Taking the generation at accept time instead would let
    // anything that opens the socket and says nothing lock the live server out of
    // claude's stdin for as long as it holds the connection.
    let generation = shim.generation.fetch_add(1, Ordering::SeqCst) + 1;
    shim.attached.store(true, Ordering::SeqCst);

    let replaying = tokio::spawn(replay(shim.clone(), write, cursor, generation));
    // The same `BufReader` the hello line came out of: a client that pipelines
    // its first prompt behind the handshake has already been read into that
    // buffer, and rebuilding the reader here would drop it on the floor.
    forward(reader, &shim, generation).await;
    // `forward` returns when the client is gone, and a replay task with nothing
    // to say would otherwise wait for output that has nobody left to go to.
    replaying.abort();
}

/// Send claude's stdout to one client, from `cursor` on, for as long as it will
/// take it.
async fn replay(shim: Arc<Shim>, mut write: OwnedWriteHalf, mut cursor: u64, generation: u64) {
    let mut grew = shim.grew.subscribe();
    loop {
        if shim.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        let step = shim.ring.lock().expect("session-shim ring poisoned").step(cursor, SEND_CHUNK);
        match step {
            Step::Gap { from, to } => {
                let note = format!("{{\"{GAP}\":{{\"from\":{from},\"to\":{to}}}}}\n");
                if write.write_all(note.as_bytes()).await.is_err() {
                    return;
                }
                cursor = to;
            }
            Step::Bytes(bytes) => {
                cursor += bytes.len() as u64;
                if write.write_all(&bytes).await.is_err() {
                    return;
                }
            }
            Step::Idle => {
                // Woken by the ring growing or closing, so the timeout is not how
                // output gets delivered — it is only how a task whose client has
                // been replaced finds out, on a session too quiet to wake it any
                // other way. Seconds rather than milliseconds because that is all
                // the urgency reaping a stale task deserves. (`changed` cannot end
                // any other way: the sender lives in the `Shim` this task holds an
                // `Arc` to.)
                let _ = tokio::time::timeout(STALE_CHECK, grew.changed()).await;
                continue;
            }
            Step::Done => {
                shim.note_drained(cursor);
                // Half-close rather than drop: the client learns claude is gone
                // now, not when the linger runs out.
                let _ = write.shutdown().await;
                return;
            }
        }
        let _ = write.flush().await;
        shim.note_drained(cursor);
    }
}

/// Send one client's input to claude's stdin, verbatim.
///
/// EOF here means the server went away, and claude's stdin must **never** be
/// closed because of it — that would end the session, which is the one thing
/// this whole module exists to prevent.
async fn forward(mut reader: BufReader<OwnedReadHalf>, shim: &Shim, generation: u64) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if shim.generation.load(Ordering::SeqCst) != generation {
            // Replaced by a newer client, which owns stdin now.
            return;
        }
        if String::from_utf8_lossy(&line).trim() == CLOSE_STDIN {
            // Taken, not just closed: dropping the handle is what claude sees as
            // EOF, and leaving `None` behind is what makes a second request, or
            // a later write from a reconnected client, a no-op rather than a
            // panic.
            shim.stdin.lock().await.take();
            continue;
        }
        let mut held = shim.stdin.lock().await;
        let Some(stdin) = held.as_mut() else { continue };
        if stdin.write_all(&line).await.is_err() {
            return;
        }
        let _ = stdin.flush().await;
    }
}

/// `session-shim`'s command line on its own, as the server reads it under
/// that subcommand.
#[cfg(any(test, feature = "test-support"))]
#[derive(clap::Parser)]
struct ShimCommandLine {
    #[command(flatten)]
    args: SessionShimArgs,
}

/// `words` read as `session-shim`'s command line.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn parse_command_line(words: &[String]) -> Result<SessionShimArgs, clap::Error> {
    use clap::Parser;
    ShimCommandLine::try_parse_from(std::iter::once("session-shim").chain(words.iter().map(String::as_str))).map(|line| line.args)
}

#[cfg(test)]
mod tests;
