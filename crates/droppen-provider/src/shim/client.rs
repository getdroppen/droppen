//! Server-side client, sidecar management, spawning, and reattachment for the
//! session shim.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::mpsc;

use droppen_base::process_env::Env;
use droppen_base::procs;
use droppen_pty::client::PeerUserExt;

#[cfg(doc)]
use super::protocol::DEFAULT_BUFFER_BYTES;
use super::protocol::{Exit, Output, CLOSE_STDIN, HANDSHAKE_TIMEOUT, HELLO};
use super::reader;

/// How long a client waits between dials of a socket that is not there yet.
const DIAL_RETRY: Duration = Duration::from_millis(50);

/// How long [`attach`] gives a socket to answer.
///
/// Short: this runs at boot with a whole instance directory to get through, and
/// a shim that has wedged must not hold it up. A shim that is alive answers in
/// microseconds.
pub const ATTACH_PATIENCE: Duration = Duration::from_millis(800);

/// How long [`spawn_via_shim`] waits for a shim it just started to bind.
///
/// Long, and for one reason: the shim binds *after* it has spawned claude, so
/// this covers a cold `claude` binary being paged in on a loaded machine.
pub const SPAWN_PATIENCE: Duration = Duration::from_secs(10);

// --------------------------------------------------------------- the sidecars

/// The three files one resident claude leaves in the instance directory.
///
/// ```text
/// <instance>/session-shims/<id>.stderr    claude's last words   (shim-owned)
/// <instance>/session-shims/<id>.exit      the tombstone         (shim-owned)
/// <instance>/session-shims/<short>.sock   the shim's socket     (shim-owned)
/// ```
///
/// All three belong to the shim, which is the difference from
/// [`droppen_pty::sidecar::Sidecars`]: a terminal's identity is the server's
/// to record because a browser has to be shown a list of them, whereas a
/// session's identity is already a session, recorded where sessions are. What is
/// here is only what the shim itself writes.
///
/// The socket's name is short and its directory is sometimes not this one — see
/// [`droppen_pty::sidecar`] for the `sun_path` budget that forces it.
#[derive(Debug, Clone)]
pub struct Sidecars {
    dir: PathBuf,
    id: String,
    socket: PathBuf,
}

impl Sidecars {
    /// The sidecars for a session id in a `session-shims` directory.
    pub fn new(dir: impl Into<PathBuf>, id: impl Into<String>) -> Self {
        let dir = dir.into();
        let id = id.into();
        let socket = droppen_pty::sidecar::socket_path(&dir, &id);
        Self { dir, id, socket }
    }

    /// The session id these sidecars belong to.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The unix socket the shim binds.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Where claude's last words go if it dies.
    pub fn stderr(&self) -> PathBuf {
        self.dir.join(format!("{}.stderr", self.id))
    }

    /// The tombstone the shim writes when claude exits.
    pub fn exit(&self) -> PathBuf {
        self.dir.join(format!("{}.exit", self.id))
    }

    /// Whether a tombstone exists at all, however malformed.
    ///
    /// The corpse guard asks this rather than [`Sidecars::read_tombstone`]: a
    /// half-written exit file still means claude is gone, and attaching to a
    /// corpse is worse than reporting an unknown status.
    pub fn tombstoned(&self) -> bool {
        self.exit().exists()
    }

    /// The tombstone, if claude has exited and left a readable one.
    pub fn read_tombstone(&self) -> Option<Exit> {
        serde_json::from_slice(&std::fs::read(self.exit()).ok()?).ok()
    }

    /// claude's last words, if it left any.
    pub fn read_stderr(&self) -> Option<String> {
        std::fs::read_to_string(self.stderr()).ok()
    }

    /// Make both directories, and clear the tombstone of whatever was here
    /// before.
    ///
    /// The tombstone has to go *before* the shim is spawned, not after it
    /// answers: a stale exit file from the last claude that used this id would
    /// make [`attach`]'s corpse guard — and the guard in [`spawn_via_shim`]
    /// itself — condemn a session that has only just started.
    pub fn prepare(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        droppen_pty::sidecar::ensure_socket_dir(&self.socket, &self.dir)?;
        match std::fs::remove_file(self.exit()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

// ------------------------------------------------------------- the server end

/// Why a link to a session shim could not be established.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// The shim could not be started at all.
    #[error("cannot start a session shim: {0}")]
    Spawn(std::io::Error),
    /// Its sidecar directory could not be prepared.
    #[error("cannot prepare the session shim files: {0}")]
    Sidecars(std::io::Error),
    /// The socket is not there, or refused the connection.
    #[error("cannot reach the session shim: {0}")]
    Connect(std::io::Error),
    /// The socket accepted but the handshake did not complete.
    #[error("the session shim did not complete its handshake")]
    Handshake,
    /// The shim is still answering, but the claude behind it is dead.
    ///
    /// A shim lingers after claude exits so an attached client can drain the
    /// tail, which means a socket alone proves nothing. Attaching to one of
    /// these would replay a stale exit and report a session as having just died
    /// when it in fact died before the restart.
    #[error("the session shim is minding a dead claude: {0}")]
    Corpse(String),
}

/// A live link to one session shim.
pub struct Link {
    claude_pid: u32,
    shim_pid: Option<u32>,
    socket: PathBuf,
    total: u64,
    /// How far through claude's stdout the last [`Link::recv`] left this client.
    ///
    /// Carried on the channel rather than kept by the reader task, because the
    /// two run at different speeds: the reader is normally several lines ahead
    /// of whoever is draining it, and a counter it bumped as it read would say
    /// "caught up" while the backlog was still in the channel. See
    /// [`Link::at`], which is the reason any of this is counted.
    at: u64,
    inbound: mpsc::UnboundedReceiver<(Output, u64)>,
    writer: OwnedWriteHalf,
    /// The task that owns the read half. Aborted with this struct, so dropping a
    /// link really does close the socket — a reader parked on a shim that has
    /// nothing to say would otherwise hold it open, and the shim would wait out
    /// its whole linger for a client that is already gone.
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link")
            .field("claude_pid", &self.claude_pid)
            .field("shim_pid", &self.shim_pid)
            .field("socket", &self.socket)
            .field("total", &self.total)
            .field("at", &self.at)
            .finish()
    }
}

impl Link {
    /// The pid of the claude on the other end, which is also its process group.
    pub fn claude_pid(&self) -> u32 {
        self.claude_pid
    }

    /// The shim's own pid, when this link came from [`spawn_via_shim`].
    ///
    /// `None` after an [`attach`]: the shim that answered was started by a
    /// server that is gone, and the wire says nothing about it. Nothing needs
    /// it — killing a session goes through [`Link::kill_claude`], which is aimed
    /// at claude's process group and not at the shim.
    pub fn shim_pid(&self) -> Option<u32> {
        self.shim_pid
    }

    /// The socket this link is over.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// How much claude had written when this link was made.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// How far through claude's stdout the last [`Link::recv`] left this client.
    ///
    /// The offset **after** the item just delivered, so a caller telling replay
    /// from live compares it against [`Link::total`]: everything up to and
    /// including the item that reaches `total` is history, and the next item is
    /// the first thing claude has said since this link was made.
    ///
    /// An [`attach`] asks for cursor zero, so the first thing a reattached
    /// client sees is claude's whole stdout from the beginning of the session —
    /// every `result`, every notification, replayed. Acting on those a second
    /// time would mean a phone buzzing once per turn the session ever had, which
    /// is why the boundary has to be exact rather than nearly right. A fresh
    /// [`spawn_via_shim`] has `total` zero and is therefore never replaying.
    pub fn at(&self) -> u64 {
        self.at
    }

    /// The next thing claude said, or `None` once the link is gone.
    ///
    /// `None` after an exit means the shim half-closed the stream, and by the
    /// contract in the module docs the tombstone is already on disk.
    ///
    /// Cancellation-safe: the line framing happens in the reader task, so what
    /// is polled here is a channel.
    pub async fn recv(&mut self) -> Option<Output> {
        let (output, at) = self.inbound.recv().await?;
        self.at = at;
        Some(output)
    }

    /// Maximum time a single stdin write to the shim socket may block before
    /// the link is treated as wedged.
    const LINK_WRITE_TIMEOUT: Duration = Duration::from_secs(30);

    /// Send one line to claude's stdin. An error means the link must be rebuilt.
    ///
    /// The newline is added here if the caller did not bring one: a stream-json
    /// request that arrives without its terminator leaves claude waiting for the
    /// rest of a line that will never come.
    pub async fn send_line(&mut self, line: &str) -> std::io::Result<()> {
        let trimmed = line.trim_end_matches('\n').as_bytes();
        tokio::time::timeout(Self::LINK_WRITE_TIMEOUT, async {
            self.writer.write_all(trimmed).await?;
            self.writer.write_all(b"\n").await?;
            self.writer.flush().await
        })
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out writing line to session shim"))?
    }

    /// Ask the shim to close claude's stdin.
    ///
    /// The polite end of a session: claude finishes what it is doing, writes its
    /// last result and exits zero. There is no way back — a shim that has
    /// dropped the handle cannot get another one — so this is the last thing a
    /// caller says over a link.
    pub async fn close_stdin(&mut self) -> std::io::Result<()> {
        tokio::time::timeout(Self::LINK_WRITE_TIMEOUT, async {
            self.writer.write_all(CLOSE_STDIN.as_bytes()).await?;
            self.writer.write_all(b"\n").await?;
            self.writer.flush().await
        })
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out closing session shim stdin"))?
    }

    /// Signal claude's whole process group.
    ///
    /// The group, not the pid, because a turn's real work is in the processes a
    /// tool call started; and through [`procs::signal_group`], which refuses the
    /// two pids that are not pids — `kill(-0, …)` is this server's own group and
    /// `kill(-1, …)` is every process it may signal.
    pub fn kill_claude(&self, signal: libc::c_int) {
        procs::signal_group(self.claude_pid, signal);
    }
}

/// What [`spawn_via_shim`] needs to know.
#[derive(Debug)]
pub struct Spawn<'a> {
    /// Where the start's right to run comes from: the spawn gate, or the lease
    /// of a driver that already holds its session. The permit need not carry
    /// the claim: a new Codex thread is claimed once the app server names it,
    /// and a respawn's claim stays with its driver's lease.
    pub permit: &'a super::super::SpawnPermit<'a>,
    /// Where the shim's three files go.
    pub sidecars: &'a Sidecars,
    /// The claude binary to run.
    pub program: &'a str,
    /// Its arguments — the whole stream-json command line.
    pub args: &'a [String],
    /// The directory claude runs in.
    ///
    /// Applied as given. A caller that wants a fallback for a directory the user
    /// has since deleted has to name one — see `claude_code::resident::spawn::claude_recipe` — because
    /// the only fallback available *here* is the server's own working directory,
    /// and starting somebody's agent in the source tree of the server driving it
    /// is worse than not starting it at all.
    pub workdir: Option<&'a Path>,
    /// The environment claude runs with. Applied with `env_clear` first, so this
    /// is the whole of it.
    pub env: &'a Env,
    /// How much stdout to keep for a client that is not attached; the default is
    /// [`DEFAULT_BUFFER_BYTES`].
    pub buffer_bytes: Option<usize>,
}

/// Start a shim, and through it a claude, and connect to it.
///
/// Every flag on the spawn is load-bearing. `process_group(0)` takes the shim
/// out of the server's process group, so a `kill` aimed at the server — or a
/// shell that signals the whole group on Ctrl-C — does not take the sessions
/// with it. `kill_on_drop(false)` keeps tokio from tidying it away when the
/// handle goes. Null stdio means the shim never holds a descriptor onto anything
/// the server owns; it speaks over its socket and nothing else.
pub async fn spawn_via_shim(spawn: Spawn<'_>) -> Result<Link, LinkError> {
    spawn.sidecars.prepare().map_err(LinkError::Sidecars)?;

    let mut argv: Vec<OsString> = vec![
        "--socket".into(),
        spawn.sidecars.socket().into(),
        "--stderr-file".into(),
        spawn.sidecars.stderr().into(),
        "--exit-file".into(),
        spawn.sidecars.exit().into(),
    ];
    if let Some(bytes) = spawn.buffer_bytes {
        argv.extend(["--buffer-bytes".into(), bytes.to_string().into()]);
    }
    argv.push("--".into());
    argv.push(spawn.program.into());
    argv.extend(spawn.args.iter().map(OsString::from));
    let mut command = shim_command(&argv, spawn.env);
    // Set unconditionally. Skipping a directory that has gone missing would not
    // make the spawn fail — it would make it *succeed somewhere else*, namely
    // wherever the server happens to be running, which for a developer is the
    // checkout they are working in. A launch failure is the honest answer, and
    // the caller has already substituted a directory it is willing to name.
    if let Some(dir) = spawn.workdir {
        command.current_dir(dir);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(false)
        .process_group(0);

    let mut child = command.spawn().map_err(LinkError::Spawn)?;
    let shim_pid = child.id();
    // Reaped explicitly rather than left to the orphan queue: while this server
    // lives the shim is its child, and an unreaped exit is a zombie for as long
    // as the server runs.
    tokio::spawn(async move {
        let _ = child.wait().await;
    });

    let mut link = connect(spawn.sidecars.socket(), SPAWN_PATIENCE).await?;
    link.shim_pid = shim_pid;
    Ok(link)
}

/// The command that starts a shim told `argv`, in exactly `env`: this server
/// under its `session-shim` subcommand, with `env_clear` first. In a test that
/// says so, and in this crate's own, the test binary itself instead
/// (`crate::testing::shims_run_as`, behind `test-support`).
fn shim_command(argv: &[OsString], env: &Env) -> Command {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(command) = super::super::testing::shim_command(argv, env) {
        return command;
    }
    let mut command = Command::new(droppen_pty::shim_program());
    command.arg("session-shim").args(argv).env_clear().envs(env);
    command
}

/// Reconnect to the shim of a session that survived a restart.
///
/// The corpse guard is the whole of the difference from [`connect`], and it asks
/// twice for a reason. The tombstone is checked before dialling because a socket
/// that is only lingering is not worth the round trip, and again after the
/// handshake because claude may have exited during it — and only then can
/// claude's pid be probed at all, since the hello is where it comes from.
pub async fn attach(sidecars: &Sidecars) -> Result<Link, LinkError> {
    let corpse = |why: &str| LinkError::Corpse(format!("{}: {why}", sidecars.id()));
    if sidecars.tombstoned() {
        return Err(corpse("it has already written a tombstone"));
    }
    let socket = match droppen_pty::sidecar::adopted_socket(&sidecars.dir, &sidecars.id) {
        Some(socket) => socket,
        None => {
            let candidate = sidecars.socket().to_path_buf();
            if candidate.exists() {
                return Err(LinkError::Connect(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing the session shim socket {}: its /tmp folder is not this user's 0700 directory",
                        candidate.display()
                    ),
                )));
            }
            candidate
        }
    };
    let link = connect(&socket, ATTACH_PATIENCE).await?;
    if sidecars.tombstoned() {
        return Err(corpse("it wrote a tombstone while we were connecting"));
    }
    if !procs::alive(link.claude_pid) {
        return Err(corpse(&format!("claude {} is not running", link.claude_pid)));
    }
    Ok(link)
}

/// Dial a shim this process is hosting itself.
///
/// The real path re-execs this binary under its `session-shim` subcommand, and a
/// unit-test harness binary has no such subcommand — so `claude_code::resident`'s
/// tests run [`run`] as a task for the process a harness starts with, and dial
/// it here. Everything above the fork is still the real thing: the wire, the
/// ring, the tombstone, and a real child process on the other end of the pipes.
/// (A respawn in those tests does get a shim process of its own, through
/// [`shim_command`].)
#[cfg(any(test, feature = "test-support"))]
pub async fn connect_in_process(socket: &Path) -> Result<Link, LinkError> {
    connect(socket, SPAWN_PATIENCE).await
}

/// Dial a shim and do the handshake.
///
/// The cursor is always zero — see the module docs on why replaying everything
/// is the correctness anchor rather than a cost.
pub(super) async fn connect(socket: &Path, patience: Duration) -> Result<Link, LinkError> {
    let deadline = tokio::time::Instant::now() + patience;
    let stream = loop {
        match UnixStream::connect(socket).await {
            Ok(stream) => {
                // Retrying would only ask the same attacker again: a socket
                // served by another user is refused outright, before the
                // hello — whose claude pid the corpse guard trusts — arrives.
                if !stream.is_same_user() {
                    return Err(LinkError::Connect(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("refusing the session shim socket {}: it is served by another user", socket.display()),
                    )));
                }
                break stream;
            }
            Err(error) if tokio::time::Instant::now() >= deadline => return Err(LinkError::Connect(error)),
            Err(_) => tokio::time::sleep(DIAL_RETRY).await,
        }
    };
    let (read, mut writer) = stream.into_split();
    let mut reader = BufReader::new(read);

    let handshake = async {
        writer.write_all(b"{\"cursor\":0}\n").await.ok()?;
        writer.flush().await.ok()?;
        let mut hello = String::new();
        reader.read_line(&mut hello).await.ok()?;
        let value = serde_json::from_str::<serde_json::Value>(&hello).ok()?;
        let hello = value.get(HELLO)?;
        let pid = hello.get("claude_pid").and_then(serde_json::Value::as_u64)?;
        let total = hello.get("total").and_then(serde_json::Value::as_u64).unwrap_or(0);
        Some((pid as u32, total))
    };
    let (claude_pid, total) = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake)
        .await
        .map_err(|_| LinkError::Handshake)?
        .ok_or(LinkError::Handshake)?;

    // A dedicated reader from here on, over the very `BufReader` the hello came
    // out of: the shim starts replaying the moment it has answered, so the
    // backlog is very often already sitting in that buffer. Rebuilding the
    // reader would drop it, and what it drops is the head of a line.
    let (inbound_tx, inbound) = mpsc::unbounded_channel();
    let task = tokio::spawn(reader::read_loop(reader, inbound_tx));

    Ok(Link {
        claude_pid,
        shim_pid: None,
        socket: socket.to_path_buf(),
        total,
        at: 0,
        inbound,
        writer,
        reader: task,
    })
}
