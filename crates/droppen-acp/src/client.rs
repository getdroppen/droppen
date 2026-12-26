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
//! nothing more. [`FsGuard`] keeps Droppen's own state from the file requests
//! (`fs/*`) and only from them: a command run through a terminal request
//! (`terminal/*`) runs as that user, Droppen's state within its reach. A
//! terminal is a process group of its own, so killing one takes the commands
//! its shell started with it, and every terminal still running when the
//! agent's process goes is killed with it.
//!
//! Each request is answered on a task of its own (see [`super::conn`]),
//! because `terminal/wait_for_exit` is answered when the command ends —
//! minutes later, perhaps.

use std::collections::{HashMap, HashSet};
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
mod tests;
