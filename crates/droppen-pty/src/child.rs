//! The shim process: `remote-hand-server pty-shim --socket … --exit-file … -- <shell> …`.
//!
//! One shim owns one pty and one shell. It is spawned detached and in its own
//! process group, so when the server that started it exits — cleanly, on
//! `SIGKILL`, or because it was upgraded — the shim, the pty and the shell are
//! all still there. A new server finds the socket and reattaches.
//!
//! That is the whole feature, and it is why almost everything here is about
//! *order*:
//!
//! * the slave fd is dropped immediately after the spawn, so the master reaches
//!   EOF when the shell dies rather than when the shim feels like it;
//! * the tombstone is written **before** the `x` frame goes out, so a server
//!   that dies while reading the frame still learns the shell exited;
//! * the socket is unlinked **last**, and only after checking the path still
//!   points at the socket this process bound — a successor may already have
//!   bound a fresh one there.
//!
//! The shim never interprets the stream. It records bytes and it repaints
//! screens; deciding what the browser sees is the server's job.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtyPair, PtySize};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};

use super::proto::{self, Exit, Frame, Hello, Hello2, Resize};
use super::ring::{Parsed, Recorder, DEFAULT_COLS, DEFAULT_ROWS};

mod os;
mod reader;
mod supervise;

pub use os::{kill_shell, path_identity, unlink_if_ours};

#[cfg(test)]
use os::is_fallback_socket_dir;
use os::{terminate_shell, write_tombstone, NOT_EXITED};
use reader::{spawn_writer, start_reader, Reader, ReaderEnd};
use supervise::{keep_serving, Ending, Faults, FrameSink};
#[cfg(test)]
use supervise::{snapshot_frames, ACCEPT_RESTARTS, MAX_SNAPSHOT_FRAME};

/// How long the shim waits for clients to hang up after announcing the exit.
const LINGER: Duration = Duration::from_secs(15);
/// How long the reader is given to drain a dead shell's last output before the
/// exit is announced anyway and the reader is woken by force. A grandchild
/// holding the tty open would otherwise keep it — and the whole shim — alive
/// indefinitely.
const DRAIN_GRACE: Duration = Duration::from_millis(500);
/// How often the linger loop checks whether the last client has gone.
const LINGER_POLL: Duration = Duration::from_millis(25);
/// One read from the master fd.
const READ_CHUNK: usize = 64 * 1024;

/// What the shim was told to do.
#[derive(Debug, Clone)]
pub struct Args {
    /// Where to bind the unix socket.
    pub socket: PathBuf,
    /// Where to write the tombstone.
    pub exit_file: PathBuf,
    /// The program to run under the pty.
    pub command: String,
    /// Its arguments, `argv[0]` excluded.
    pub args: Vec<String>,
    /// The pty's size, if the server asked for one.
    ///
    /// Given at `openpty` rather than sent as a resize afterwards, because the
    /// child reads its width the moment it starts: a terminal widened a
    /// millisecond later has already wrapped whatever it printed first. The
    /// account wizards depend on that ordering — see `droppen_provider_claude_code::setup_token`.
    pub size: Option<(u16, u16)>,
}

/// The `pty-shim` command line: its flags, then the mandatory `--` and the
/// command it runs. This is the argv the server spawns.
#[derive(Debug, PartialEq, Eq, clap::Args)]
#[command(name = "pty-shim", disable_help_subcommand = true, args_override_self = true)]
pub struct PtyShimArgs {
    /// Where to bind the unix socket.
    #[arg(long, allow_hyphen_values = true)]
    pub socket: PathBuf,
    /// Where to write the tombstone.
    #[arg(long, allow_hyphen_values = true)]
    pub exit_file: PathBuf,
    /// The pty's width, if the server asked for one.
    #[arg(long, allow_hyphen_values = true)]
    pub cols: Option<String>,
    /// The pty's height, if the server asked for one.
    #[arg(long, allow_hyphen_values = true)]
    pub rows: Option<String>,
    /// The program and its arguments, after the mandatory `--`.
    #[arg(last = true, num_args = 1.., required = true)]
    pub command: Vec<String>,
}

impl PtyShimArgs {
    /// The pty size the command line asked for: both or neither, and a value
    /// that cannot be read as a number is the same as one that was not given.
    fn size(&self) -> Option<(u16, u16)> {
        self.cols
            .as_deref()
            .and_then(|value| value.parse::<u16>().ok())
            .zip(self.rows.as_deref().and_then(|value| value.parse::<u16>().ok()))
            .filter(|(cols, rows)| *cols > 0 && *rows > 0)
    }

    /// Run the shim over the command this command line names.
    pub async fn run(self) -> Result<(), String> {
        let size = self.size();
        let mut rest = self.command;
        let command = rest.remove(0);
        Args {
            socket: self.socket,
            exit_file: self.exit_file,
            command,
            args: rest,
            size,
        }
        .run()
        .await
    }
}

/// What a connection's mixer task is told to do.
enum Command {
    /// A frame the client sent.
    Frame(Frame),
    /// The shell exited; drain, announce, half-close.
    Exit(i32),
}

/// Everything one shim shares between its tasks and threads.
struct Shim {
    recorder: Arc<Mutex<Recorder>>,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    input: std::sync::mpsc::Sender<Vec<u8>>,
    shell_pid: u32,
    /// Bumped every time the recorder grows, so mixers can wait rather than poll.
    total: watch::Sender<u64>,
    clients: Arc<Mutex<Vec<mpsc::UnboundedSender<Command>>>>,
    /// How many client sockets are still open, for the linger.
    live: Arc<AtomicUsize>,
    /// Whether anybody has ever attached.
    ///
    /// Without it, a shell that exits before its own server has finished
    /// connecting — `/usr/bin/true` is the everyday case — would find zero
    /// clients, linger for zero seconds and unlink a socket the server is at
    /// that moment dialling.
    attached: Arc<AtomicBool>,
    /// The shell's exit status once it has one, so a client that arrives *after*
    /// the exit is told at hello rather than left waiting for output that will
    /// never come. [`NOT_EXITED`] means it is still running.
    exit_code: Arc<AtomicI64>,
    /// Where this shim writes down what went wrong with it.
    faults: Faults,
}

impl Shim {
    /// Send a command to every attached client, dropping the ones that are gone.
    fn broadcast(&self, make: impl Fn() -> Command) {
        // Recovered rather than propagated, for the reason [`Shim::recorder`]
        // gives at length: this is called from the shutdown contract, and a
        // panic here would skip the exit frame every attached client is waiting
        // for. Nothing that can panic runs under this lock today — which is an
        // argument for it never being poisoned, not for handling it badly if it
        // is.
        let mut clients = self.clients.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        clients.retain(|client| client.send(make()).is_ok());
    }

    /// The recorder, taken back from a panic rather than propagating it.
    ///
    /// The house pattern, for the house reason — the server's `db::Db::lock` states
    /// it in full. A `vt100` parse that panicked inside [`read_pty`] *while it
    /// held this lock* would poison it: from then on every one of the five
    /// places that take it would panic in turn, the worst being the `HELLO` arm
    /// of [`Shim::mix`], which takes it one line before it writes the reply — so
    /// every client that dialled would have its task killed before a single
    /// byte went out, and nothing would get past the handshake, while the
    /// socket kept accepting connections the shim never answered.
    ///
    /// What is behind the poison is usable — [`Recorder::append`] rebuilds
    /// whatever the panic left — and even if it were not, a stale screen is a
    /// far smaller thing than a terminal nobody can attach to.
    fn recorder(&self) -> std::sync::MutexGuard<'_, Recorder> {
        self.recorder.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Run one shim to completion. Returns when the shell is gone and the socket is
/// cleaned up.
impl Args {
    /// Run the shim: bind, spawn the command, serve its clients.
    pub async fn run(self) -> Result<(), String> {
        let args = self;
        let (cols, rows) = args.size.unwrap_or((DEFAULT_COLS, DEFAULT_ROWS));
        let PtyPair { slave, master } = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| format!("pty-shim: cannot open a pty: {error}"))?;

        // The environment and working directory are the server's, inherited: it
        // scrubbed them once, and a second copy of that policy here could disagree
        // with it after an upgrade.
        let mut command = CommandBuilder::new(&args.command);
        command.args(&args.args);
        if let Ok(cwd) = std::env::current_dir() {
            command.cwd(cwd);
        }
        let mut child = slave
            .spawn_command(command)
            .map_err(|error| format!("pty-shim: cannot spawn {:?}: {error}", args.command))?;
        // `portable-pty` puts the child in a session of its own, so its pid is also
        // its process group id — which is what `k` signals.
        let shell_pid = child.process_id().unwrap_or(0);
        // The master only reaches EOF once every slave handle is closed, and this
        // process holding one would mean it never does.
        drop(slave);

        let master_fd = master.as_raw_fd().ok_or_else(|| "pty-shim: the master has no descriptor".to_string())?;
        let writer = master
            .take_writer()
            .map_err(|error| format!("pty-shim: cannot write to the pty: {error}"))?;

        // Bind before anything else can be told about this terminal: the server
        // connects the moment it returns from spawning us.
        let _ = std::fs::remove_file(&args.socket);
        let listener = UnixListener::bind(&args.socket).map_err(|error| format!("pty-shim: cannot bind {}: {error}", args.socket.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&args.socket, std::fs::Permissions::from_mode(0o600));
        }
        // Recorded now, compared at unlink time: see `unlink_if_ours`.
        let identity = path_identity(&args.socket);

        let (input, input_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let (total, _) = watch::channel(0u64);
        let shim = Arc::new(Shim {
            recorder: Arc::new(Mutex::new(Recorder::new(rows, cols))),
            master: Arc::new(Mutex::new(master)),
            input,
            shell_pid,
            total,
            clients: Arc::new(Mutex::new(Vec::new())),
            live: Arc::new(AtomicUsize::new(0)),
            attached: Arc::new(AtomicBool::new(false)),
            exit_code: Arc::new(AtomicI64::new(NOT_EXITED)),
            faults: Faults::beside(&args.exit_file),
        });

        spawn_writer(writer, input_rx);
        let mut reader = spawn_reader(master_fd, shim.clone())?;

        let (exited_tx, exited_rx) = tokio::sync::oneshot::channel::<i32>();
        std::thread::spawn(move || {
            let code = child.wait().map(|status| status.exit_code() as i32).unwrap_or(-1);
            let _ = exited_tx.send(code);
        });

        // Accepting runs for the shim's whole life, the linger included: a server
        // that connects *after* the shell died still has to be told that it did.
        // And it is *watched* for the shim's whole life, along with the reader,
        // because a shim that has stopped doing either looks exactly like one that
        // has not — see [`keep_serving`].
        let listener = Arc::new(listener);
        let mut accepting = tokio::spawn(accept_loop(listener.clone(), shim.clone()));
        // The id the server knows this terminal by. The tombstone is named after
        // it, so it is what turns the log lines below into something anybody can
        // match against a terminal that misbehaved.
        let id = args.exit_file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let respawn_accept = {
            let listener = listener.clone();
            let shim = shim.clone();
            move || tokio::spawn(accept_loop(listener.clone(), shim.clone()))
        };
        let respawn_reader = {
            let shim = shim.clone();
            // The master outlives every reader — it is owned by `shim` — so a fresh
            // `dup` of it is all a new thread needs.
            move || spawn_reader(master_fd, shim.clone())
        };
        let code = match keep_serving(exited_rx, &mut accepting, respawn_accept, &mut reader, respawn_reader, &shim.faults, &id).await {
            Ending::Shell(code) => code,
            // The shim can no longer do the one thing it exists for, so it stops
            // claiming to be a terminal: the exit path below writes the tombstone,
            // which is what makes the next boot sweep it (`Registry::readopt_one`)
            // instead of adopting a socket that will never answer, or a screen that
            // will never change again. The status is the one a shell whose end was
            // never observed already gets.
            //
            // The shell may still be alive, and it is deliberately not signalled:
            // when this process exits, the pty master closes with it and the kernel
            // hangs up the session, which is the same death a closed terminal
            // window is. Losing an unreachable shell that way is the cheaper half
            // of the trade. The other half is what a shim that stays up around an
            // idle shell shows the browser: a snapshot from its last adoption and
            // every keystroke swallowed, with no way out but killing it by hand.
            Ending::Deaf | Ending::Blind => -1,
        };

        // Order from here to the end of the function is the contract. Nothing below
        // may be reordered without breaking a restart that lands in the middle of it.

        // 1. The tombstone, first, because it is the only record a server that is
        //    not attached — or that dies mid-frame — will ever see.
        write_tombstone(&args.exit_file, code);

        // 2. Then, once the reader has recorded the shell's last output, the
        //    status a late client is told at hello and the exit every attached
        //    one is told through its mixer. See [`announce_exit`].
        shim.announce_exit(&mut reader, code, DRAIN_GRACE).await;

        // 3. The reader is the one thread that can outlive the shell: it sits in
        //    `poll(2)` on a master a grandchild may still hold open. It has had its
        //    grace already, inside the announcement.
        let _ = tokio::task::spawn_blocking(move || reader.stop()).await;

        // 4. Linger, so a client that is mid-read gets the exit frame — and so a
        //    server that has not managed to connect yet still can.
        let deadline = std::time::Instant::now() + LINGER;
        while std::time::Instant::now() < deadline {
            let waiting = shim.live.load(Ordering::SeqCst) > 0 || !shim.attached.load(Ordering::SeqCst);
            if !waiting {
                break;
            }
            tokio::time::sleep(LINGER_POLL).await;
        }

        // 5. And only now the socket — guarded, because by this point a successor
        //    terminal may have bound a fresh one at the same path.
        accepting.abort();
        drop(listener);
        unlink_if_ours(&args.socket, identity);
        Ok(())
    }
}

impl Shim {
    /// Tell every client the shell exited, but only after the reader has
    /// recorded the last of what it wrote — or `grace` has passed.
    ///
    /// The shell's status and its last output reach the shim by two roads that
    /// do not wait for each other: `waitpid` on one thread, `read(2)` on the
    /// master on another. A CLI that prints and exits at once — `claude
    /// setup-token` printing its token is exactly that — can have its status in
    /// hand, on a busy machine, while the reader has not yet read the final
    /// write. Announcing then sent every client the exit frame with the token
    /// still in the pty buffer, and since a mixer stops at the exit frame, the
    /// token never went out at all: the wizard saw a CLI that exited without
    /// printing one.
    ///
    /// So the reader is waited for first. It ends at EOF, which a pty master
    /// only reaches once its buffer is drained and every slave handle is
    /// closed, so everything the shell wrote is in the recorder by then and the
    /// mixer's last pump carries it ahead of the exit frame. `grace` bounds the
    /// wait for the case EOF never comes, a backgrounded grandchild still
    /// holding the tty.
    ///
    /// The exit code is published after the wait too, not before: a client
    /// that says hello during it would otherwise be handed the backlog so far
    /// and the exit straight after, short of the same final write.
    async fn announce_exit(&self, reader: &mut Reader, code: i32, grace: Duration) {
        // A reader that already ended has dropped its report sender, so this
        // returns at once whether or not `keep_serving` took the report.
        let _ = tokio::time::timeout(grace, reader.recv_ended()).await;
        self.exit_code.store(i64::from(code), Ordering::SeqCst);
        self.broadcast(|| Command::Exit(code));
    }
}

/// Accept clients for as long as the shim lives.
async fn accept_loop(listener: Arc<UnixListener>, shim: Arc<Shim>) {
    use crate::client::PeerUserExt;

    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                if !stream.is_same_user() {
                    tracing::warn!("pty-shim: refusing connection from another user");
                    continue;
                }
                serve_client(stream, shim.clone());
            }
            Err(error) => {
                tracing::warn!(%error, "pty-shim: accept failed");
                // A listener that cannot accept will not start again on its own;
                // the shell is still fine, so keep it and let the next boot
                // decide what to do about it.
                tokio::time::sleep(LINGER_POLL).await;
            }
        }
    }
}

/// Wire up one client: a socket reader, a mixer and a socket writer.
///
/// Three tasks rather than one because a framed read is not cancellation-safe:
/// polling it inside the mixer's `select!` would eat a frame every time the
/// other arm won. The reader owns the read half and does nothing but hand whole
/// frames on.
fn serve_client(stream: UnixStream, shim: Arc<Shim>) {
    let (mut rd, mut wr) = stream.into_split();
    let (commands, command_rx) = mpsc::unbounded_channel::<Command>();
    let (frames, mut frame_rx) = mpsc::unbounded_channel::<Option<Frame>>();

    // Recovered rather than `expect`ed, like [`Shim::recorder`] and for the
    // neighbouring reason: this one is taken *inside* [`accept_loop`], where a
    // panic does not end a client but the shim's whole ability to accept one,
    // and leaves the socket bound and unserved for as long as the shell lives.
    // What the lock guards
    // is a list of senders with no invariant a panic could have left half
    // built, so taking it back is both safe and better than dying.
    let mut clients = shim.clients.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    clients.retain(|tx| !tx.is_closed());
    clients.push(commands.clone());
    drop(clients);
    shim.live.fetch_add(1, Ordering::SeqCst);
    shim.attached.store(true, Ordering::SeqCst);

    // Writer: frames out, and `None` to half-close.
    tokio::spawn(async move {
        while let Some(frame) = frame_rx.recv().await {
            match frame {
                Some(frame) => {
                    if proto::write_frame(&mut wr, &frame).await.is_err() {
                        break;
                    }
                }
                // Half-close: the client sees EOF, we still read whatever it has
                // left to say.
                None => break,
            }
        }
        drop(wr);
    });

    // Reader: whole frames in.
    let live = shim.live.clone();
    tokio::spawn(async move {
        loop {
            match proto::read_frame(&mut rd).await {
                Ok(Some(frame)) => {
                    if commands.send(Command::Frame(frame)).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::debug!(%error, "pty-shim: client link ended");
                    break;
                }
            }
        }
        live.fetch_sub(1, Ordering::SeqCst);
    });

    tokio::spawn(shim.mix(command_rx, frames));
}

impl Shim {
    /// One client's state machine: the only place its cursor is read or
    /// written.
    ///
    /// Keeping the cursor here — rather than in a separate output pump — is
    /// what makes the reattach sequence honest. A snapshot and the output it
    /// already reflects are taken under one lock, output first, so the client
    /// can never be shown a repaint and then the bytes that repaint already
    /// contained.
    async fn mix(self: Arc<Self>, mut commands: mpsc::UnboundedReceiver<Command>, out: mpsc::UnboundedSender<Option<Frame>>) {
        let mut total = self.total.subscribe();
        let mut cursor = 0u64;
        let mut attached = false;

        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(Command::Frame(frame)) => match frame.kind {
                        proto::HELLO => {
                            let Some(hello) = frame.parse::<Hello>() else { continue };
                            let (resume, gap, live) = {
                                let recorder = self.recorder();
                                let ring = recorder.ring();
                                let (resume, gap) = ring.resume_at(hello.cursor);
                                (resume, gap, ring.total())
                            };
                            if out.send(Some(Frame::json(proto::HELLO, &Hello2 { shell_pid: self.shell_pid, total: live }))).is_err() {
                                return;
                            }
                            // The gap goes out before the first byte of output, so
                            // the client can render it in the right place.
                            if let Some(gap) = gap {
                                if out.send(Some(Frame::json(proto::GAP, &gap))).is_err() {
                                    return;
                                }
                            }
                            cursor = resume;
                            attached = true;
                            if !self.pump(&mut cursor, &out) {
                                return;
                            }
                            // A client that arrived after the shell died gets the
                            // backlog and then the news, in that order.
                            let code = self.exit_code.load(Ordering::SeqCst);
                            if code != NOT_EXITED {
                                let _ = out.send(Some(Frame::json(proto::EXIT, &Exit { code: code as i32 })));
                                let _ = out.send(None);
                                return;
                            }
                        }
                        proto::INPUT => {
                            let _ = self.input.send(frame.payload);
                        }
                        proto::RESIZE => {
                            let Some(size) = frame.parse::<Resize>() else { continue };
                            self.resize(size);
                        }
                        proto::SNAPSHOT => {
                            // Output first, then the repaint, both from one lock.
                            let (pending, snapshot, live) = {
                                let recorder = self.recorder();
                                (recorder.ring().read_from(cursor), recorder.snapshot(), recorder.ring().total())
                            };
                            if !out.send_output(pending) {
                                return;
                            }
                            cursor = live;
                            if !out.send_snapshot(&snapshot) {
                                return;
                            }
                        }
                        proto::KILL => terminate_shell(self.shell_pid, self.exit_code.clone()),
                        _ => {}
                    },
                    Some(Command::Exit(code)) => {
                        // A client that has not said hello is owed a hello first,
                        // and the server's handshake reads nothing else: the exit
                        // frame in its place fails the handshake, the client hangs
                        // up, and a shim whose only client has come and gone
                        // unlinks its socket at once, so every retry finds none.
                        // That is how a shell that exits as it starts (`true`,
                        // `echo hi`) lost its terminal to a server that dialled in
                        // the same instant. Nothing is lost by waiting: the exit
                        // code was published before this was broadcast, so the
                        // hello that follows is answered with the backlog and then
                        // the exit (see the `HELLO` arm).
                        if !attached {
                            continue;
                        }
                        if !self.pump(&mut cursor, &out) {
                            return;
                        }
                        let _ = out.send(Some(Frame::json(proto::EXIT, &Exit { code })));
                        let _ = out.send(None);
                        return;
                    }
                    None => return,
                },
                changed = total.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    if attached && !self.pump(&mut cursor, &out) {
                        return;
                    }
                }
            }
        }
    }
}

impl Shim {
    /// Send everything the client has not seen. `false` means the client is gone.
    fn pump(&self, cursor: &mut u64, out: &mpsc::UnboundedSender<Option<Frame>>) -> bool {
        let (pending, live) = {
            let recorder = self.recorder();
            (recorder.ring().read_from(*cursor), recorder.ring().total())
        };
        *cursor = live;
        out.send_output(pending)
    }
}

impl Shim {
    /// Resize the pty and the parser that models it.
    fn resize(&self, size: Resize) {
        if size.cols == 0 || size.rows == 0 || size.cols >= 1000 || size.rows >= 1000 {
            return;
        }
        {
            // Same reasoning as the two locks above. A poisoned master costs a
            // resize, and a resize must never be the thing that takes a
            // terminal down.
            let master = self.master.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = master.resize(PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
        if self.recorder().resize(size.rows, size.cols) == Parsed::Reset {
            // The same fault as in [`read_pty`], reached through the other door:
            // a resize is the only other thing that reaches into the parser.
            tracing::error!(?size, "pty-shim: the screen model was rebuilt after a resize that panicked");
            self.faults.note("the screen model was rebuilt after a resize that panicked");
        }
    }
}

/// Read the master fd into the recorder until EOF or [`Reader::stop`].
///
/// `poll(2)` on a private `dup` rather than a plain blocking read, for the same
/// reason the in-process engine did it: a pty master only reports EOF once every
/// slave handle is closed, and a backgrounded grandchild holding the tty would
/// otherwise strand this thread for the life of the machine.
fn spawn_reader(master_fd: RawFd, shim: Arc<Shim>) -> Result<Reader, String> {
    // SAFETY: `master_fd` belongs to a master the shim owns for its whole life,
    // so it is open across the call; the dup is this thread's to close.
    let fd = unsafe { libc::dup(master_fd) };
    if fd < 0 {
        return Err(format!("pty-shim: cannot dup the master: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: `dup` returned a fresh descriptor nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };

    start_reader(move |wake| read_pty(&fd, wake, &shim))
}

/// The reader thread's body: poll, read, record, publish.
fn read_pty(fd: &OwnedFd, wake: &OwnedFd, shim: &Shim) -> ReaderEnd {
    let mut buffer = vec![0u8; READ_CHUNK];
    loop {
        let mut watched = [
            libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: both descriptors are owned and open for the whole call, and
        // the array is exactly the length passed.
        let ready = unsafe { libc::poll(watched.as_mut_ptr(), 2, -1) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            // Not an end anybody asked for: a `poll` that fails on descriptors
            // this thread owns is this thread losing them, not a shell exiting.
            // Reported as a fault, so the supervisor starts a reader on a fresh
            // `dup` rather than leaving the pty with nobody on it.
            tracing::error!(%error, "pty-shim: the reader cannot poll the master");
            return ReaderEnd::Fault;
        }
        if watched[1].revents != 0 {
            return ReaderEnd::Closed;
        }
        if watched[0].revents == 0 {
            continue;
        }

        // SAFETY: `buffer` is owned and `read` writes at most its length.
        let read = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        if read < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            // `EIO` is how a pty master reports that the last slave closed —
            // the ordinary end of a shell. Anything else is this thread's own
            // descriptor going wrong, which a restart on a fresh one may fix.
            if error.raw_os_error() == Some(libc::EIO) {
                return ReaderEnd::Closed;
            }
            tracing::error!(%error, "pty-shim: the reader cannot read the master");
            return ReaderEnd::Fault;
        }
        if read == 0 {
            return ReaderEnd::Closed;
        }

        // The ring and the parser advance together, under one lock, so no
        // snapshot can ever describe a screen that never existed. A parse that
        // panics does not take this thread — and the lock — with it; what it
        // costs instead is the screen model, and that is said out loud.
        let (total, parsed) = {
            let mut recorder = shim.recorder();
            let parsed = recorder.append(&buffer[..read as usize]);
            (recorder.ring().total(), parsed)
        };
        if parsed == Parsed::Reset {
            tracing::error!("pty-shim: the screen model was rebuilt after a parse that panicked; the output is intact and the repaint is not");
            shim.faults.note("the screen model was rebuilt after a parse that panicked");
        }
        let _ = shim.total.send(total);
    }
}

#[cfg(test)]
mod tests;
