//! The client half of ACP: what an agent asks of the program driving it.
//!
//! An ACP agent may run its shell and file tools through the client rather
//! than itself — `terminal/*` and `fs/*` requests — so that an editor can show
//! the terminal and the edit. Some insist on it: an agent may swap its shell
//! and file tools for client-routed versions inside every turn, with no
//! fallback, so a client that cannot answer them leaves it with no way to run
//! a command or touch a file at all.
//!
//! This server answers them on the machine the agent runs on, as the user the
//! agent runs as: the same reach the agent's own built-in tools have, and
//! nothing more. A terminal is a process group of its own, so killing one
//! takes the commands its shell started with it, and every terminal still
//! running when the agent's process goes is killed with it.
//!
//! Each request is answered on a task of its own (see [`super::conn`]),
//! because `terminal/wait_for_exit` is answered when the command ends —
//! minutes later, perhaps.

use std::collections::HashMap;
use std::future::Future;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol_schema::v1::{
    CreateTerminalResponse, KillTerminalResponse, ReadTextFileResponse, ReleaseTerminalResponse, RequestPermissionOutcome,
    RequestPermissionResponse, TerminalExitStatus, TerminalOutputResponse, WaitForTerminalExitResponse, WriteTextFileResponse,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, oneshot, watch};

use crate::protocol::{CreateTerminalParams, ReadTextFileParams, RequestPermissionParams, TerminalParams, WriteTextFileParams};
use droppen_base::process_env::Env;

/// How much of a terminal's output is kept when the agent names no limit.
const DEFAULT_OUTPUT_LIMIT: usize = 1024 * 1024;
/// The most a terminal may keep, whatever the agent asks for.
const MAX_OUTPUT_LIMIT: usize = 16 * 1024 * 1024;
/// The most terminals one session may hold open.
const MAX_TERMINALS: usize = 32;
/// How long a kill waits for the group to go before signalling it again.
const KILL_RETRY: Duration = Duration::from_millis(5);
/// How long a kill keeps signalling a group with a member still alive.
const KILL_PATIENCE: Duration = Duration::from_secs(1);

/// JSON-RPC's codes for the refusals below, and ACP's for a missing resource.
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const INTERNAL_ERROR: i32 = -32603;
const RESOURCE_NOT_FOUND: i32 = -32002;

/// A refusal, as a JSON-RPC error carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// JSON-RPC error code.
    pub code: i32,
    /// Human-readable error message.
    pub message: String,
}

impl Error {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// A request's parameters, read as `T`.
fn params<T: DeserializeOwned>(params: Value) -> Result<T, Error> {
    serde_json::from_value(params).map_err(|error| Error::new(INVALID_PARAMS, error.to_string()))
}

/// An answer, as the JSON its reply carries.
fn answer(answer: impl Serialize) -> Result<Value, Error> {
    serde_json::to_value(answer).map_err(|error| Error::new(INTERNAL_ERROR, error.to_string()))
}

/// How a terminal's command ended.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Exit {
    code: Option<i32>,
    signal: Option<String>,
}

impl Exit {
    /// As the protocol has it. Its exit code is unsigned, so a negative one is
    /// left out, beside the signal where there is one, rather than wrapped. No
    /// Unix exit status is negative, but some APIs report -1 for a kill.
    fn status(&self) -> TerminalExitStatus {
        TerminalExitStatus::new()
            .exit_code(self.code.and_then(|code| u32::try_from(code).ok()))
            .signal(self.signal.clone())
    }
}

/// One command the agent started.
struct Terminal {
    /// The process group, which is the command's own pid.
    group: Option<u32>,
    /// What it printed, newest kept, and whether anything was dropped.
    output: Arc<Mutex<(Vec<u8>, bool)>>,
    exit: watch::Receiver<Option<Exit>>,
}

impl Terminal {
    /// Kill the command and every process in its group.
    ///
    /// One `SIGKILL` to the group can miss one: on macOS a child the shell is
    /// forking at that moment is not yet among the members the signal reaches,
    /// and lives on in the group with the terminal's pipes open (#430). So the
    /// group is signalled again every [`KILL_RETRY`] until no live member is
    /// left to take the signal, the command's exit is recorded, or
    /// [`KILL_PATIENCE`] has passed.
    ///
    /// The first signal goes out when this is called, so a caller that does
    /// not wait for the rest has still sent it; the future is the rest.
    fn kill(self: Arc<Self>) -> impl Future<Output = ()> + Send + 'static {
        let delivered = self.signal();
        async move {
            if !delivered {
                return;
            }
            let deadline = tokio::time::Instant::now() + KILL_PATIENCE;
            let mut exit = self.exit.clone();
            loop {
                // Woken early when the exit is recorded. A closed channel is a
                // reaper that is gone, with nothing more to report.
                if let Ok(Err(_)) = tokio::time::timeout(KILL_RETRY, exit.changed()).await {
                    return;
                }
                if tokio::time::Instant::now() >= deadline || !self.signal() {
                    return;
                }
            }
        }
    }

    /// One `SIGKILL` to the group while the command's exit is unrecorded, and
    /// whether a live member took it. A group whose only member left is its
    /// leader, dead but not yet reaped, answers `EPERM` on macOS; a group with
    /// no member at all answers `ESRCH`.
    fn signal(&self) -> bool {
        if self.exit.borrow().is_some() {
            return false;
        }
        let Some(group) = self.group else {
            return false;
        };
        // SAFETY: a signal to a process group this server created, whose
        // leader it has not reaped (the exit is recorded right after), so the
        // group's id is still this group's; a failure is only reported.
        unsafe { libc::kill(-(group as libc::pid_t), libc::SIGKILL) == 0 }
    }
}

/// A `session/request_permission` handed off to the session driver so a user
/// can approve or reject it on any connected device.
pub struct IncomingPermission {
    /// The permission request payload from the agent.
    pub params: RequestPermissionParams,
    /// Channel to send the user's decision back to the agent.
    pub reply: oneshot::Sender<RequestPermissionOutcome>,
}

/// Where an agent's file requests may not reach: Droppen's own state, its
/// config directory and its data directory, but for the uploads a session is
/// pointed at and the session's own working directory. It keeps the stored
/// credentials (accounts, extra MCP servers, the token signing secret) from an
/// agent that has only the file tools; one with a terminal runs as the same
/// user as this server, and this does not stop it (nor a hard link to one of
/// those files, which takes the same).
///
/// Directories are told apart by device and inode, not by their path, so a
/// second name for one (a macOS firmlink under `/System/Volumes/Data`, a bind
/// mount, another case) is the same directory. A file is judged where its
/// open descriptor says it is, after it is opened, so a link swapped in
/// between is judged as what was opened; `/dev` and `/proc` (a descriptor of
/// this server's own among them) are refused outright.
#[derive(Debug, Clone, Default)]
pub struct FsGuard {
    denied: Vec<PathBuf>,
    allowed: Vec<PathBuf>,
    /// Files never reached, wherever the session works: the databases with
    /// the stored credentials and the token signing secret, and what they
    /// absorbed. Told apart by device and inode, so a hard link to one is it.
    secrets: Vec<PathBuf>,
    /// Where each instance's directory, with its database, is.
    instances: PathBuf,
}

/// What a database file is accompanied by while it is open.
const DB_SIDECARS: [&str; 4] = ["", "-wal", "-shm", "-journal"];

/// What the config directory's database absorbed, if it is still there.
const ABSORBED: [&str; 4] = ["accounts.json", "users.json", "push.json", "notify.json"];

/// Paths no file request reaches, whatever they lead to.
const NEVER: [&str; 2] = ["/dev", "/proc"];

impl FsGuard {
    /// The guard for a session working in `workdir` of the server at `paths`:
    /// a session reaches its own directory, inside a state directory or not.
    pub fn of(paths: &droppen_instance::paths::Paths, workdir: &Path) -> Self {
        let mut secrets = vec![paths.config_db(), paths.instance_db()];
        secrets.extend(ABSORBED.iter().map(|name| paths.config_dir().join(name)));
        Self {
            denied: vec![paths.config_dir(), paths.data_dir()],
            allowed: vec![paths.uploads_dir(), workdir.to_path_buf()],
            secrets,
            instances: paths.instance_dir().parent().map(Path::to_path_buf).unwrap_or_default(),
        }
    }

    /// The device and inode of every file of [`FsGuard::secrets`], every
    /// instance's database and their sidecars included.
    fn secret_files(&self) -> Vec<(u64, u64)> {
        let mut bases = self.secrets.clone();
        if let Ok(instances) = std::fs::read_dir(&self.instances) {
            bases.extend(instances.flatten().map(|instance| instance.path().join("state.db")));
        }
        bases
            .iter()
            .flat_map(|base| DB_SIDECARS.map(|sidecar| PathBuf::from(format!("{}{sidecar}", base.display()))))
            .filter_map(|file| std::fs::metadata(file).ok())
            .map(|meta| (meta.dev(), meta.ino()))
            .collect()
    }

    /// Why the agent may not reach the file `meta` describes: it is one of
    /// the [`FsGuard::secrets`], under any name, or not a regular file.
    fn judge_file(&self, asked: &Path, meta: &std::fs::Metadata) -> Result<(), Error> {
        if !meta.is_file() {
            return Err(Error::new(INVALID_PARAMS, format!("refusing {}: not a regular file", asked.display())));
        }
        if self.secret_files().contains(&(meta.dev(), meta.ino())) {
            return Err(Error::new(INVALID_PARAMS, format!("refusing {}: it holds Droppen's credentials", asked.display())));
        }
        Ok(())
    }

    /// Why the agent may not reach the file at `real`, a path the filesystem
    /// resolved (an open descriptor's, or [`resolve`]'s): the nearest of its
    /// directories that is one of the guard's decides.
    fn judge(&self, asked: &Path, real: &Path) -> Result<(), Error> {
        let refuse = |why: &str| Err(Error::new(INVALID_PARAMS, format!("refusing {}: {why}", asked.display())));
        if [asked, real].iter().any(|path| NEVER.iter().any(|never| path.starts_with(never))) {
            return refuse("a device or process file");
        }
        let id = |dir: &Path| std::fs::metadata(dir).ok().map(|meta| (meta.dev(), meta.ino()));
        let allowed: Vec<(u64, u64)> = self.allowed.iter().filter_map(|dir| id(dir)).collect();
        let denied: Vec<(u64, u64)> = self.denied.iter().filter_map(|dir| id(dir)).collect();
        for dir in real.ancestors() {
            let Some(dir) = id(dir) else { continue };
            if allowed.contains(&dir) {
                return Ok(());
            }
            if denied.contains(&dir) {
                return refuse("it is in Droppen's own state directory");
            }
        }
        Ok(())
    }

    /// `path`, opened for reading, once it is judged by where it really is
    /// and found a regular file. Blocking: for `spawn_blocking`. Opened
    /// without waiting (`O_NONBLOCK`), so a FIFO or a device found only once
    /// it is open costs no thread.
    pub(super) fn open_to_read(&self, path: &Path) -> Result<(std::fs::File, PathBuf), Error> {
        self.open_to_read_with(path, || {})
    }

    /// [`FsGuard::open_to_read`], `between` run after the name is judged and
    /// before it is opened: where a swapped link lands, for the tests.
    fn open_to_read_with(&self, path: &Path, between: impl FnOnce()) -> Result<(std::fs::File, PathBuf), Error> {
        use std::os::unix::fs::OpenOptionsExt;
        let resolved = resolve(path);
        self.judge(path, &resolved)?;
        if let Ok(meta) = std::fs::metadata(&resolved) {
            self.judge_file(path, &meta)?;
        }
        between();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&resolved)
            .map_err(|error| Error::new(RESOURCE_NOT_FOUND, format!("cannot read {}: {error}", path.display())))?;
        let meta = file
            .metadata()
            .map_err(|error| Error::new(RESOURCE_NOT_FOUND, format!("cannot read {}: {error}", path.display())))?;
        let real = opened_at(&file).unwrap_or(resolved);
        self.judge(path, &real)?;
        self.judge_file(path, &meta)?;
        blocking(&file);
        Ok((file, real))
    }

    /// `path`, opened for writing (made if missing, not yet truncated), once
    /// it is judged by where it really is and found a regular file; one made
    /// here and then refused is taken back. Blocking, and opened without
    /// waiting, as [`FsGuard::open_to_read`] is.
    pub(super) fn open_to_write(&self, path: &Path) -> Result<(std::fs::File, PathBuf), Error> {
        self.open_to_write_with(path, || {})
    }

    /// [`FsGuard::open_to_write`], `between` run after the name is judged and
    /// before it is opened.
    fn open_to_write_with(&self, path: &Path, between: impl FnOnce()) -> Result<(std::fs::File, PathBuf), Error> {
        use std::os::unix::fs::OpenOptionsExt;
        let resolved = resolve(path);
        self.judge(path, &resolved)?;
        if let Ok(meta) = std::fs::metadata(&resolved) {
            self.judge_file(path, &meta)?;
        }
        let cannot = |error: std::io::Error| Error::new(INTERNAL_ERROR, format!("cannot write {}: {error}", path.display()));
        if let Some(parent) = resolved.parent() {
            std::fs::create_dir_all(parent).map_err(|error| Error::new(INTERNAL_ERROR, format!("cannot create {}: {error}", parent.display())))?;
        }
        between();
        let open = |create: bool| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(create)
                .custom_flags(libc::O_NONBLOCK)
                .open(&resolved)
        };
        let (file, made) = match open(true) {
            Ok(file) => (file, true),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (open(false).map_err(cannot)?, false),
            Err(error) => return Err(cannot(error)),
        };
        let real = opened_at(&file).unwrap_or_else(|| resolved.clone());
        let verdict = file
            .metadata()
            .map_err(cannot)
            .and_then(|meta| self.judge(path, &real).and_then(|()| self.judge_file(path, &meta)));
        if let Err(refused) = verdict {
            drop(file);
            if made {
                let _ = std::fs::remove_file(&real);
            }
            return Err(refused);
        }
        blocking(&file);
        Ok((file, real))
    }
}

/// `file` waiting again on what it reads or writes, as a regular file's
/// reads and writes do anyway.
fn blocking(file: &std::fs::File) {
    use std::os::fd::AsRawFd;
    let fd = file.as_raw_fd();
    // SAFETY: `fcntl` on a descriptor `file` owns, reading then clearing one
    // of its status flags; a failure leaves it as it was.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags != -1 {
            libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
    }
}

/// Where the file open as `file` is, by its descriptor: `F_GETPATH` on macOS,
/// `/proc/self/fd` on Linux; `None` elsewhere, or when the system will not say.
fn opened_at(file: &std::fs::File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: `F_GETPATH` writes a NUL-terminated path of at most
        // `PATH_MAX` bytes into `buf`, which has room for that many.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
            return None;
        }
        let len = buf.iter().position(|&byte| byte == 0)?;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])))
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = file.as_raw_fd();
        None
    }
}

/// `path` as the filesystem resolves it, one component at a time: an existing
/// one with its symlinks followed, `..` taken from where that leads, a symlink
/// to nothing yet to where a write through it would land, and what does not
/// exist yet as written. An operation on the answer reaches the file an
/// operation on `path` would, as the tree stands now.
fn resolve(path: &Path) -> PathBuf {
    resolve_within(path, 0)
}

/// [`resolve`], `depth` dangling symlinks deep.
fn resolve_within(path: &Path, depth: u8) -> PathBuf {
    let mut real = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => real.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                real.pop();
            }
            std::path::Component::Normal(part) => {
                real.push(part);
                if let Ok(canonical) = std::fs::canonicalize(&real) {
                    real = canonical;
                } else if depth < 40 {
                    if let Ok(target) = std::fs::read_link(&real) {
                        let base = real.parent().map(Path::to_path_buf).unwrap_or_default();
                        real = resolve_within(&base.join(target), depth + 1);
                    }
                }
            }
        }
    }
    real
}

/// What one agent process may ask of this server.
pub struct Client {
    /// Where a terminal runs when the agent names no directory.
    workdir: PathBuf,
    /// Where its file requests may not reach.
    guard: FsGuard,
    /// The environment the agent itself was started with, which its commands
    /// inherit.
    env: Env,
    terminals: Mutex<HashMap<String, Arc<Terminal>>>,
    next: AtomicU64,
    /// Where incoming `session/request_permission` calls go once a session
    /// driver is attached. `None` during checks/probes, which immediately
    /// cancel any permission prompt.
    permissions: Mutex<Option<mpsc::UnboundedSender<IncomingPermission>>>,
}

impl Client {
    /// Create a new ACP client rooted at `workdir` with inherited `env`, its
    /// file requests judged by `guard`.
    pub fn new(workdir: PathBuf, env: Env, guard: FsGuard) -> Arc<Self> {
        Arc::new(Self {
            workdir,
            guard,
            env,
            terminals: Mutex::new(HashMap::new()),
            next: AtomicU64::new(0),
            permissions: Mutex::new(None),
        })
    }

    /// Route incoming `session/request_permission` calls to `tx`.
    pub fn attach_permissions(&self, tx: mpsc::UnboundedSender<IncomingPermission>) {
        *self.permissions.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    }

    /// Whether any client-managed terminal spawned by the agent is still
    /// running (has not yet recorded an exit status).
    pub fn has_running_terminals(&self) -> bool {
        self.terminals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|terminal| terminal.exit.borrow().is_none())
    }

    /// Kill every terminal still running: the agent's process is gone, and
    /// nothing is left to read them or to stop them later. Each is signalled
    /// here; the signals after the first, for a child it missed, go on a task
    /// of their own.
    pub fn kill_all(&self) {
        for terminal in self
            .terminals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(_, terminal)| terminal)
        {
            tokio::spawn(terminal.kill());
        }
    }

    /// Answer one request the agent made.
    pub async fn handle(&self, method: &str, request: Value) -> Result<Value, Error> {
        match method {
            "fs/read_text_file" => self.read_text_file(params(request)?).await,
            "fs/write_text_file" => self.write_text_file(params(request)?).await,
            "terminal/create" => self.create_terminal(params(request)?),
            "terminal/output" => self.terminal_output(&params::<TerminalParams>(request)?.terminal_id),
            "terminal/wait_for_exit" => self.wait_for_terminal_exit(&params::<TerminalParams>(request)?.terminal_id).await,
            "terminal/kill" => {
                self.terminal(&params::<TerminalParams>(request)?.terminal_id)?.kill().await;
                answer(KillTerminalResponse::new())
            }
            "terminal/release" => {
                let id = params::<TerminalParams>(request)?.terminal_id;
                let terminal = self.terminals.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                if let Some(terminal) = terminal {
                    terminal.kill().await;
                }
                answer(ReleaseTerminalResponse::new())
            }
            "session/request_permission" => self.request_permission(request).await,
            other => Err(Error::new(METHOD_NOT_FOUND, format!("{other} is not supported by Droppen"))),
        }
    }

    async fn request_permission(&self, request: Value) -> Result<Value, Error> {
        let tx = self.permissions.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(tx) = tx else {
            return answer(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
        };
        let parsed: RequestPermissionParams = serde_json::from_value(request).unwrap_or_default();
        if parsed.options.is_empty() {
            return answer(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
        }
        let (reply, outcome) = oneshot::channel();
        if tx.send(IncomingPermission { params: parsed, reply }).is_err() {
            return answer(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled));
        }
        let outcome = outcome.await.unwrap_or(RequestPermissionOutcome::Cancelled);
        answer(RequestPermissionResponse::new(outcome))
    }

    async fn read_text_file(&self, request: ReadTextFileParams) -> Result<Value, Error> {
        use tokio::io::AsyncReadExt;

        /// Maximum bytes `fs/read_text_file` will read into memory from a single file.
        const MAX_READ_TEXT_BYTES: u64 = 16 * 1024 * 1024;

        let guard = self.guard.clone();
        let asked = absolute(&request.path)?.to_path_buf();
        let (file, real) = tokio::task::spawn_blocking(move || guard.open_to_read(&asked))
            .await
            .map_err(|_| Error::new(INTERNAL_ERROR, "the read did not finish"))??;
        let path = &real;
        let meta = file
            .metadata()
            .map_err(|error| Error::new(RESOURCE_NOT_FOUND, format!("cannot read {}: {error}", path.display())))?;
        if !meta.is_file() {
            return Err(Error::new(
                INVALID_PARAMS,
                format!("refusing to read non-regular file {}", path.display()),
            ));
        }
        if meta.len() > MAX_READ_TEXT_BYTES {
            return Err(Error::new(
                INVALID_PARAMS,
                format!("{} exceeds the {} byte read limit", path.display(), MAX_READ_TEXT_BYTES),
            ));
        }
        let file = tokio::fs::File::from_std(file);
        let mut bytes = Vec::with_capacity(meta.len().min(MAX_READ_TEXT_BYTES) as usize);
        file.take(MAX_READ_TEXT_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| Error::new(RESOURCE_NOT_FOUND, format!("cannot read {}: {error}", path.display())))?;
        if bytes.len() as u64 > MAX_READ_TEXT_BYTES {
            return Err(Error::new(
                INVALID_PARAMS,
                format!("{} exceeds the {} byte read limit", path.display(), MAX_READ_TEXT_BYTES),
            ));
        }
        let text = String::from_utf8_lossy(&bytes);
        // `line` is 1-based; both it and `limit` count lines.
        let start = request.line.map_or(0, |line| line.saturating_sub(1) as usize);
        let content = if start == 0 && request.limit.is_none() {
            text.into_owned()
        } else {
            let lines = text.split_inclusive('\n').skip(start);
            match request.limit {
                Some(limit) => lines.take(limit as usize).collect(),
                None => lines.collect(),
            }
        };
        answer(ReadTextFileResponse::new(content))
    }

    async fn write_text_file(&self, request: WriteTextFileParams) -> Result<Value, Error> {
        use tokio::io::AsyncWriteExt;
        let guard = self.guard.clone();
        let asked = absolute(&request.path)?.to_path_buf();
        let (file, path) = tokio::task::spawn_blocking(move || guard.open_to_write(&asked))
            .await
            .map_err(|_| Error::new(INTERNAL_ERROR, "the write did not finish"))??;
        let cannot = |error: std::io::Error| Error::new(INTERNAL_ERROR, format!("cannot write {}: {error}", path.display()));
        let mut file = tokio::fs::File::from_std(file);
        file.set_len(0).await.map_err(cannot)?;
        file.write_all(request.content.as_bytes()).await.map_err(cannot)?;
        file.flush().await.map_err(cannot)?;
        answer(WriteTextFileResponse::new())
    }

    fn create_terminal(&self, request: CreateTerminalParams) -> Result<Value, Error> {
        if request.command.is_empty() {
            return Err(Error::new(INVALID_PARAMS, "no command"));
        }
        if self.terminals.lock().unwrap_or_else(|e| e.into_inner()).len() >= MAX_TERMINALS {
            return Err(Error::new(
                INTERNAL_ERROR,
                format!("more than {MAX_TERMINALS} terminals are open; release one first"),
            ));
        }
        let cwd = request.cwd.clone().unwrap_or_else(|| self.workdir.clone());
        let mut env = self.env.clone();
        for var in &request.env {
            env.insert(var.name.clone(), var.value.clone());
        }
        let limit = request.output_byte_limit.map_or(DEFAULT_OUTPUT_LIMIT, |limit| {
            usize::try_from(limit).unwrap_or(usize::MAX).min(MAX_OUTPUT_LIMIT)
        });
        let mut child = tokio::process::Command::new(&request.command)
            .args(&request.args)
            .current_dir(&cwd)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|error| Error::new(INTERNAL_ERROR, format!("cannot run {}: {error}", request.command)))?;
        let output = Arc::new(Mutex::new((Vec::new(), false)));
        let (exit_tx, exit) = watch::channel(None);
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let group = child.id();
        let collected = output.clone();
        tokio::spawn(async move {
            tokio::join!(collect(stdout, &collected, limit), collect(stderr, &collected, limit));
            let exit = match child.wait().await {
                Ok(status) => {
                    use std::os::unix::process::ExitStatusExt;
                    Exit {
                        code: status.code(),
                        signal: status.signal().map(droppen_provider::signal_name),
                    }
                }
                Err(_) => Exit { code: None, signal: None },
            };
            let _ = exit_tx.send(Some(exit));
        });
        let id = format!("term-{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        self.terminals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), Arc::new(Terminal { group, output, exit }));
        answer(CreateTerminalResponse::new(id))
    }

    fn terminal_output(&self, id: &str) -> Result<Value, Error> {
        let terminal = self.terminal(id)?;
        let (bytes, truncated) = &*terminal.output.lock().unwrap_or_else(|e| e.into_inner());
        let status = terminal.exit.borrow().as_ref().map(Exit::status);
        answer(TerminalOutputResponse::new(String::from_utf8_lossy(bytes), *truncated).exit_status(status))
    }

    async fn wait_for_terminal_exit(&self, id: &str) -> Result<Value, Error> {
        let mut exit = self.terminal(id)?.exit.clone();
        let ended = exit.wait_for(Option::is_some).await.map(|exit| exit.clone());
        match ended {
            Ok(Some(exit)) => answer(WaitForTerminalExitResponse::new(exit.status())),
            _ => Err(Error::new(INTERNAL_ERROR, "the terminal is gone")),
        }
    }

    fn terminal(&self, id: &str) -> Result<Arc<Terminal>, Error> {
        self.terminals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| Error::new(INVALID_PARAMS, format!("no terminal {id}")))
    }
}

/// Append everything `pipe` yields to `output`, keeping the newest `limit` bytes.
async fn collect(mut pipe: impl AsyncRead + Unpin, output: &Mutex<(Vec<u8>, bool)>, limit: usize) {
    let mut buffer = [0u8; 8192];
    while let Ok(read) = pipe.read(&mut buffer).await {
        if read == 0 {
            return;
        }
        let mut output = output.lock().unwrap_or_else(|e| e.into_inner());
        output.0.extend_from_slice(&buffer[..read]);
        if output.0.len() > limit {
            // Cut on a character boundary, so what is kept is still text.
            let mut cut = output.0.len() - limit;
            while cut < output.0.len() && (output.0[cut] & 0b1100_0000) == 0b1000_0000 {
                cut += 1;
            }
            output.0.drain(..cut);
            output.1 = true;
        }
    }
}

/// The path a file request names: absolute, as ACP requires.
fn absolute(path: &Path) -> Result<&Path, Error> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(Error::new(INVALID_PARAMS, "the path must be absolute"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn client(dir: &Path) -> Arc<Client> {
        Client::new(dir.to_path_buf(), droppen_base::process_env::clean_env_bare(), FsGuard::default())
    }

    #[tokio::test]
    async fn the_file_tools_never_reach_droppens_own_state() {
        let home = tempfile::tempdir().unwrap();
        let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
        let work = home.path().join("work");
        let state = paths.instance_dir();
        let uploads = paths.uploads_dir().join("one");
        for dir in [&work, &state, &uploads, &paths.config_dir()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(state.join("state.db"), "example-state-aaaaaaaa").unwrap();
        std::fs::write(paths.config_dir().join("state.db"), "example-config-bbbbbbbb").unwrap();
        std::fs::write(uploads.join("notes.txt"), "an upload").unwrap();
        std::os::unix::fs::symlink(&state, work.join("link")).unwrap();
        let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths, &work));
        let read = |path: PathBuf| {
            let client = client.clone();
            async move { client.handle("fs/read_text_file", json!({"sessionId": "s", "path": path})).await }
        };

        for path in [
            state.join("state.db"),
            paths.config_dir().join("state.db"),
            work.join("link").join("state.db"),
            work.join("nope").join("..").join("link").join("state.db"),
            work.join("..").join(state.strip_prefix(home.path()).unwrap()).join("state.db"),
        ] {
            let refused = read(path.clone()).await.expect_err("refused");
            assert_eq!(refused.code, INVALID_PARAMS, "{}", path.display());
            assert!(!refused.message.contains("aaaaaaaa"));
        }
        // A link to something not there yet in the state directory: where a
        // write through it would land.
        std::os::unix::fs::symlink(paths.config_dir().join("planted.txt"), work.join("dangling")).unwrap();
        for path in [
            state.join("planted.txt"),
            work.join("link").join("planted.txt"),
            work.join("new").join("..").join("link").join("x"),
            work.join("dangling"),
        ] {
            let refused = client
                .handle("fs/write_text_file", json!({"sessionId": "s", "path": path, "content": "x"}))
                .await
                .expect_err("refused");
            assert_eq!(refused.code, INVALID_PARAMS, "{}", path.display());
        }
        assert!(!state.join("planted.txt").exists());
        assert!(!paths.config_dir().join("planted.txt").exists());
        assert!(!work.join("new").exists(), "nothing was created on the way to a refusal");

        // The session's own directory and the uploads stay reachable.
        assert_eq!(read(uploads.join("notes.txt")).await.expect("upload")["content"], "an upload");
        client
            .handle("fs/write_text_file", json!({"sessionId": "s", "path": work.join("out.txt"), "content": "fine"}))
            .await
            .expect("own directory");
        assert_eq!(std::fs::read_to_string(work.join("out.txt")).unwrap(), "fine");

        // r1 L1: a session working inside a state directory reaches its own
        // directory there, and nothing else of it.
        let project = paths.data_dir().join("some-project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("mine.txt"), "mine").unwrap();
        let inside = FsGuard::of(&paths, &project);
        assert!(inside.open_to_read(&project.join("mine.txt")).is_ok());
        assert!(inside.open_to_read(&state.join("state.db")).is_err(), "the rest of the data directory");
        assert!(inside.open_to_read(&paths.config_dir().join("state.db")).is_err());
    }

    /// r1 H1: another name for a state directory, one the resolver leaves as
    /// it is (as macOS's `realpath` leaves a firmlink under
    /// `/System/Volumes/Data`), is the same directory; and a device or process
    /// file, a name for one of this server's own descriptors among them, is
    /// refused.
    #[tokio::test]
    async fn another_name_for_a_state_directory_or_a_descriptor_is_refused() {
        use std::os::fd::AsRawFd;
        let home = tempfile::tempdir().unwrap();
        let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
        let work = home.path().join("work");
        let state = paths.instance_dir();
        for dir in [&work, &state] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(state.join("state.db"), "example-state-aaaaaaaa").unwrap();
        let guard = FsGuard::of(&paths, &work);
        let alias = home.path().join("alias");
        std::os::unix::fs::symlink(paths.data_dir(), &alias).unwrap();
        let named = alias.join(state.strip_prefix(paths.data_dir()).unwrap()).join("state.db");
        assert!(guard.judge(&named, &named).is_err(), "judged by device and inode, not by name");
        assert!(guard.judge(&work.join("x"), &work.join("x")).is_ok());

        let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), guard);
        let held = std::fs::File::open(state.join("state.db")).unwrap();
        let fd = held.as_raw_fd();
        for path in [format!("/dev/fd/{fd}"), format!("/proc/self/fd/{fd}"), "/dev/null".to_string()] {
            let refused = client
                .handle("fs/read_text_file", json!({"sessionId": "s", "path": path}))
                .await
                .expect_err("refused");
            assert_eq!(refused.code, INVALID_PARAMS, "{path}");
            assert!(!refused.message.contains("aaaaaaaa"));
            let refused = client
                .handle("fs/write_text_file", json!({"sessionId": "s", "path": path, "content": "x"}))
                .await
                .expect_err("refused");
            assert_eq!(refused.code, INVALID_PARAMS, "{path}");
        }
        assert_eq!(std::fs::read_to_string(state.join("state.db")).unwrap(), "example-state-aaaaaaaa", "never written");
    }

    fn mkfifo(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: makes a FIFO at a path in the calling test's own directory.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo {}", path.display());
    }

    /// r2 N1: a FIFO is refused at once, read or written, and holds no
    /// thread waiting for the other end; one that only turns out to be a FIFO
    /// once it is opened too.
    #[tokio::test]
    async fn a_fifo_is_refused_without_waiting_for_its_other_end() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        mkfifo(&fifo);
        let client = client(dir.path());
        for (method, params) in [
            ("fs/read_text_file", json!({"path": fifo})),
            ("fs/write_text_file", json!({"path": fifo, "content": "x"})),
        ] {
            let answer = tokio::time::timeout(Duration::from_secs(5), client.handle(method, params)).await.expect("answered at once");
            assert_eq!(answer.expect_err("refused").code, INVALID_PARAMS, "{method}");
        }
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "x").unwrap();
        let swapped = plain.clone();
        let read = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(move || {
                FsGuard::default()
                    .open_to_read_with(&swapped, || {
                        std::fs::remove_file(&swapped).unwrap();
                        mkfifo(&swapped);
                    })
                    .map(|_| ())
            }),
        )
        .await
        .expect("not waiting for a writer")
        .expect("joined");
        assert_eq!(read.expect_err("refused").code, INVALID_PARAMS);
    }

    /// r2 R9/R10: a directory swapped for a link into a state directory
    /// between judging a name and opening it is caught once it is open: a
    /// read gets nothing; a write leaves no new file there and truncates no
    /// file that was.
    #[test]
    fn a_swap_between_judging_and_opening_is_caught_once_open() {
        let home = tempfile::tempdir().unwrap();
        let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
        let work = home.path().join("work");
        let state = paths.instance_dir();
        for dir in [work.join("flip"), state.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(state.join("secret.txt"), "example-state-aaaaaaaa").unwrap();
        std::fs::write(state.join("keep.txt"), "kept").unwrap();
        for name in ["secret.txt", "keep.txt"] {
            std::fs::write(work.join("flip").join(name), "harmless").unwrap();
        }
        let guard = FsGuard::of(&paths, &work);
        let swap = || {
            std::fs::rename(work.join("flip"), work.join("flip.real")).unwrap();
            std::os::unix::fs::symlink(&state, work.join("flip")).unwrap();
        };
        let unswap = || {
            std::fs::remove_file(work.join("flip")).unwrap();
            std::fs::rename(work.join("flip.real"), work.join("flip")).unwrap();
        };

        assert!(guard.open_to_read_with(&work.join("flip").join("secret.txt"), swap).is_err(), "read");
        unswap();
        assert!(guard.open_to_write_with(&work.join("flip").join("new.txt"), swap).is_err(), "write anew");
        assert!(!state.join("new.txt").exists(), "the file made is taken back");
        unswap();
        assert!(guard.open_to_write_with(&work.join("flip").join("keep.txt"), swap).is_err(), "write over");
        assert_eq!(std::fs::read_to_string(state.join("keep.txt")).unwrap(), "kept", "nothing truncated");
    }

    /// r2 N2: a session working in a state directory itself reaches what is
    /// there, but never the databases, another instance's or their sidecars;
    /// nor one by a hard link from its own directory.
    #[test]
    fn the_databases_stay_out_of_reach_even_from_a_state_directory_itself() {
        let home = tempfile::tempdir().unwrap();
        let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
        let other = paths.instance_dir().with_file_name("other");
        for dir in [paths.instance_dir(), other.clone(), paths.config_dir(), home.path().join("work")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(paths.instance_db(), "example-state-aaaaaaaa").unwrap();
        std::fs::write(format!("{}-wal", paths.instance_db().display()), "example-wal-cccccccc").unwrap();
        std::fs::write(other.join("state.db"), "example-other-dddddddd").unwrap();
        std::fs::write(paths.config_db(), "example-config-bbbbbbbb").unwrap();
        std::fs::write(paths.data_dir().join("notes.txt"), "mine").unwrap();

        let in_data = FsGuard::of(&paths, &paths.data_dir());
        assert!(in_data.open_to_read(&paths.data_dir().join("notes.txt")).is_ok(), "its own directory");
        for file in [paths.instance_db(), PathBuf::from(format!("{}-wal", paths.instance_db().display())), other.join("state.db")] {
            assert!(in_data.open_to_read(&file).is_err(), "{}", file.display());
            assert!(in_data.open_to_write(&file).is_err(), "{}", file.display());
        }
        assert!(FsGuard::of(&paths, &paths.config_dir()).open_to_read(&paths.config_db()).is_err());

        let work = home.path().join("work");
        std::fs::hard_link(paths.instance_db(), work.join("copy.db")).unwrap();
        assert!(FsGuard::of(&paths, &work).open_to_read(&work.join("copy.db")).is_err(), "a hard link is the same file");
        assert_eq!(std::fs::read_to_string(paths.instance_db()).unwrap(), "example-state-aaaaaaaa");
    }

    /// r1 H1: a file is judged where its descriptor says it is, which is
    /// where it really is, whatever name opened it.
    #[test]
    fn an_open_file_says_where_it_really_is() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.txt");
        std::fs::write(&real, "x").unwrap();
        std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
        let file = std::fs::File::open(dir.path().join("link")).unwrap();
        assert_eq!(opened_at(&file), Some(real.canonicalize().unwrap()));
    }

    /// r1 H1 on macOS itself: the firmlink name of a state file, and
    /// `/dev/fd/N` for this server's own descriptor of one, are refused.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_firmlink_or_a_descriptor_of_a_state_file_is_refused_on_macos() {
        use std::os::fd::AsRawFd;
        let home = tempfile::tempdir().unwrap();
        // `/var/folders/…` is `/private/var/folders/…`, on the data volume.
        let home_path = home.path().canonicalize().unwrap();
        let paths = droppen_instance::paths::Paths::for_instance(home_path.clone(), "default");
        let work = home_path.join("work");
        let state = paths.instance_dir();
        for dir in [&work, &state] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(state.join("state.db"), "example-state-aaaaaaaa").unwrap();
        let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths, &work));
        let firmlink = Path::new("/System/Volumes/Data").join(state.join("state.db").strip_prefix("/").unwrap());
        assert!(firmlink.exists(), "{} is the same file", firmlink.display());
        let held = std::fs::File::open(state.join("state.db")).unwrap();
        for path in [firmlink.clone(), PathBuf::from(format!("/dev/fd/{}", held.as_raw_fd()))] {
            let refused = client
                .handle("fs/read_text_file", json!({"sessionId": "s", "path": path}))
                .await
                .expect_err("refused");
            assert_eq!(refused.code, INVALID_PARAMS, "{}", path.display());
            assert!(!refused.message.contains("aaaaaaaa"));
        }
        let refused = client
            .handle("fs/write_text_file", json!({"sessionId": "s", "path": firmlink, "content": "x"}))
            .await
            .expect_err("refused");
        assert_eq!(refused.code, INVALID_PARAMS);
        assert_eq!(std::fs::read_to_string(state.join("state.db")).unwrap(), "example-state-aaaaaaaa");
    }

    #[tokio::test]
    async fn read_text_file_rejects_non_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let client = client(dir.path());
        let err = client
            .handle("fs/read_text_file", json!({"path": dir.path()}))
            .await
            .expect_err("directory must be rejected");
        assert_eq!(err.code, INVALID_PARAMS);
    }

    #[tokio::test]
    async fn files_are_read_by_line_and_written_whole() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub/notes.txt");
        let client = client(dir.path());
        client
            .handle(
                "fs/write_text_file",
                json!({"sessionId": "s", "path": file, "content": "one\ntwo\nthree\n"}),
            )
            .await
            .expect("written");
        let all = client.handle("fs/read_text_file", json!({"path": file})).await.expect("read");
        assert_eq!(all["content"], "one\ntwo\nthree\n");
        let part = client
            .handle("fs/read_text_file", json!({"path": file, "line": 2, "limit": 1}))
            .await
            .expect("read");
        assert_eq!(part["content"], "two\n");
        assert_eq!(
            client
                .handle("fs/read_text_file", json!({"path": "relative.txt"}))
                .await
                .unwrap_err()
                .code,
            INVALID_PARAMS
        );
        assert_eq!(client.handle("fs/read_text_file", json!({})).await.unwrap_err().code, INVALID_PARAMS);
    }

    #[tokio::test]
    async fn a_terminal_runs_reports_and_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let client = client(dir.path());
        let created = client
            .handle(
                "terminal/create",
                json!({"command": "bash", "args": ["-c", "echo out; echo err >&2; exit 3"]}),
            )
            .await
            .expect("created");
        let id = created["terminalId"].clone();
        let exit = client.handle("terminal/wait_for_exit", json!({"terminalId": id})).await.expect("exited");
        assert_eq!(exit["exitCode"], 3);
        let output = client.handle("terminal/output", json!({"terminalId": id})).await.expect("output");
        let text = output["output"].as_str().unwrap();
        assert!(text.contains("out") && text.contains("err"), "{text}");
        assert_eq!(output["exitStatus"]["exitCode"], 3);
        client.handle("terminal/release", json!({"terminalId": id})).await.expect("released");
        assert!(client.handle("terminal/output", json!({"terminalId": id})).await.is_err());
    }

    #[tokio::test]
    async fn a_killed_terminal_takes_its_children_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let client = client(dir.path());
        let created = client
            .handle(
                "terminal/create",
                json!({"command": "bash", "args": ["-c", "sleep 30 & wait"], "cwd": dir.path()}),
            )
            .await
            .expect("created");
        let id = created["terminalId"].clone();
        client.handle("terminal/kill", json!({"terminalId": id})).await.expect("killed");
        let exit = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.handle("terminal/wait_for_exit", json!({"terminalId": id})),
        )
        .await
        .expect("the group died, so its pipes closed")
        .expect("exited");
        assert_eq!(exit["signal"], "SIGKILL");
    }

    /// A kill can land while the shell is still forking its children, and on
    /// macOS one signal to the group then misses the child being forked, which
    /// lives on holding the terminal's pipes (#430). Each round kills a shell
    /// that starts eight children, at a delay that sweeps its first four
    /// milliseconds, and every one must end with its pipes closed.
    #[tokio::test]
    async fn a_terminal_killed_while_its_shell_forks_takes_every_child() {
        let dir = tempfile::tempdir().unwrap();
        let client = client(dir.path());
        for round in 0..68u64 {
            let created = client
                .handle(
                    "terminal/create",
                    json!({"command": "bash", "args": ["-c", "for _ in 1 2 3 4 5 6 7 8; do sleep 30 & done; wait"], "cwd": dir.path()}),
                )
                .await
                .expect("created");
            let id = created["terminalId"].clone();
            // 0 to 4 ms in steps of 250 µs: across bash starting and forking.
            std::thread::sleep(std::time::Duration::from_micros(round % 17 * 250));
            client.handle("terminal/kill", json!({"terminalId": id})).await.expect("killed");
            let ended = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                client.handle("terminal/wait_for_exit", json!({"terminalId": id})),
            )
            .await;
            if ended.is_err() {
                // Signal what is left again, so a failed run leaves no child behind.
                client.kill_all();
            }
            assert!(ended.is_ok(), "round {round}: a child outlived the kill, holding the pipes");
            client.handle("terminal/release", json!({"terminalId": id})).await.expect("released");
        }
    }

    #[tokio::test]
    async fn output_keeps_the_newest_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let client = client(dir.path());
        let created = client
            .handle(
                "terminal/create",
                json!({"command": "bash", "args": ["-c", "printf 'abcdefghij'"], "outputByteLimit": 4}),
            )
            .await
            .expect("created");
        let id = created["terminalId"].clone();
        client.handle("terminal/wait_for_exit", json!({"terminalId": id})).await.expect("exited");
        let output = client.handle("terminal/output", json!({"terminalId": id})).await.expect("output");
        assert_eq!((output["output"].as_str(), output["truncated"].as_bool()), (Some("ghij"), Some(true)));
    }

    /// Each answer as the agent reads it, byte for byte: what is left out is
    /// left out, not `null`.
    #[tokio::test]
    async fn each_answer_in_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.txt");
        let client = client(dir.path());
        let ask = |method: &'static str, params: Value| {
            let client = client.clone();
            async move { client.handle(method, params).await.expect(method).to_string() }
        };
        let written = ask("fs/write_text_file", json!({"sessionId": "s", "path": file, "content": "one\ntwo\n"})).await;
        assert_eq!(written, "{}");
        let read = ask("fs/read_text_file", json!({"sessionId": "s", "path": file, "line": 2})).await;
        assert_eq!(read, r#"{"content":"two\n"}"#);
        let created = ask("terminal/create", json!({"command": "/bin/sh", "args": ["-c", "printf done; exit 3"]})).await;
        assert_eq!(created, r#"{"terminalId":"term-1"}"#);
        let exited = ask("terminal/wait_for_exit", json!({"terminalId": "term-1"})).await;
        assert_eq!(exited, r#"{"exitCode":3}"#);
        let output = ask("terminal/output", json!({"terminalId": "term-1"})).await;
        assert_eq!(output, r#"{"output":"done","truncated":false,"exitStatus":{"exitCode":3}}"#);
        assert_eq!(ask("terminal/kill", json!({"terminalId": "term-1"})).await, "{}");
        assert_eq!(ask("terminal/release", json!({"terminalId": "term-1"})).await, "{}");

        let running = ask("terminal/create", json!({"command": "/bin/sh", "args": ["-c", "sleep 30"]})).await;
        assert_eq!(running, r#"{"terminalId":"term-2"}"#);
        let early = ask("terminal/output", json!({"terminalId": "term-2"})).await;
        assert_eq!(early, r#"{"output":"","truncated":false}"#);
        assert_eq!(ask("terminal/kill", json!({"terminalId": "term-2"})).await, "{}");
        let killed = ask("terminal/wait_for_exit", json!({"terminalId": "term-2"})).await;
        assert_eq!(killed, r#"{"signal":"SIGKILL"}"#);

        let permission = ask("session/request_permission", json!({})).await;
        assert_eq!(permission, r#"{"outcome":{"outcome":"cancelled"}}"#);
        let refused = client.handle("nope", json!({})).await.unwrap_err();
        assert_eq!((refused.code, refused.message.as_str()), (METHOD_NOT_FOUND, "nope is not supported by Droppen"));
    }

    /// An exit code the protocol cannot hold is left out, never wrapped; the
    /// signal is kept.
    #[test]
    fn a_negative_exit_code_is_left_out_and_the_signal_kept() {
        let status = |code: Option<i32>, signal: Option<&str>| {
            let exit = Exit {
                code,
                signal: signal.map(str::to_owned),
            };
            serde_json::to_string(&exit.status()).unwrap()
        };
        assert_eq!(status(Some(-1), Some("SIGKILL")), r#"{"signal":"SIGKILL"}"#);
        assert_eq!(status(Some(-1), None), "{}");
        assert_eq!(status(Some(0), None), r#"{"exitCode":0}"#);
        assert_eq!(status(Some(i32::MAX), None), r#"{"exitCode":2147483647}"#);
    }

    #[tokio::test]
    async fn permission_is_declined_and_the_unknown_refused() {
        let dir = tempfile::tempdir().unwrap();
        let client = client(dir.path());
        let answer = client.handle("session/request_permission", json!({})).await.expect("answered");
        assert_eq!(answer["outcome"]["outcome"], "cancelled");
        assert_eq!(client.handle("nope", json!({})).await.unwrap_err().code, METHOD_NOT_FOUND);
    }
}
