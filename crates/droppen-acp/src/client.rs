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

/// Where an agent's file requests may not reach: Droppen's own state, its
/// config directory and its data directory, all of them but the uploads a
/// session is pointed at, wherever the session works (one working in a state
/// directory reaches the uploads there and nothing else).
///
/// Defense in depth, not a boundary: it judges the file requests an agent
/// sends through ACP (`fs/read_text_file`, `fs/write_text_file`) and nothing
/// else. A command an agent runs through ACP's terminal (`terminal/*`), which
/// this server runs as its own user, is not judged either, nor is a file or
/// shell tool of the agent's own, which works with the access of the user it
/// runs as. Either reaches the stored credentials (the databases, accounts,
/// the machine key, the cloud link, extra MCP servers, the token signing
/// secret) whatever this says: they sit within one trust boundary with the
/// agent, as Droppen's account credentials always have.
///
/// Directories are told apart by device and inode, not by their path, so a
/// second name for one (a macOS firmlink under `/System/Volumes/Data`, a bind
/// mount, another case) is the same directory. A file is judged where its
/// open descriptor says it is, after it is opened, so a link swapped in
/// between is judged as what was opened; `/dev` and `/proc` (a descriptor of
/// this server's own among them) are refused outright. A file with more than
/// one name is refused when one of them is in those directories
/// ([`StateFiles`]): a hard link made elsewhere to a file of theirs is it.
#[derive(Debug, Clone, Default)]
pub struct FsGuard {
    /// Droppen's own state directories.
    denied: Vec<PathBuf>,
    /// What of them a session reaches: the uploads.
    allowed: Vec<PathBuf>,
    /// How long a look through the state directories takes beyond its own
    /// time, once it listed them, for the tests to watch one under way.
    #[cfg(test)]
    pause: Duration,
    /// How far the guard's wall clock is set off from the system's, in
    /// nanoseconds, for the tests to set it back or ahead.
    #[cfg(test)]
    clock: Arc<std::sync::atomic::AtomicI64>,
    /// [`UNLISTED_FOR`], for the tests to shorten.
    #[cfg(test)]
    unlisted_for: Duration,
}

/// Paths no file request reaches, whatever they lead to.
const NEVER: [&str; 2] = ["/dev", "/proc"];

/// How much older than a look at the state directories a file must have
/// changed for the look to be sure to have seen it: the slack for a
/// filesystem that keeps times to the second.
const STATE_FILES_SLACK: Duration = Duration::from_secs(2);

/// How long a look that could not list a directory of theirs holds, from
/// when it ended: every file with more than one name it did not find is
/// refused meanwhile, with no look again; then the next such question looks
/// again.
const UNLISTED_FOR: Duration = Duration::from_secs(30);

/// Why a file is taken for one of Droppen's own state files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Theirs {
    /// It is one: it was found in their directories.
    Found,
    /// It might be: a directory of theirs, in the `config` or the `data`
    /// one, could not be listed.
    Unlisted(&'static str),
}

/// How far behind the monotonic clock the wall clock may fall, since a look
/// began, before the look's start by the wall clock is not taken at its word:
/// a clock set back would pass a change made after the look for one before.
const CLOCK_DRIFT: Duration = Duration::from_secs(1);

/// The device and inode of every regular file in some state directories,
/// the uploads aside, as of the last look through them, and whether a look
/// is under way.
#[derive(Debug, Default)]
struct StateFiles {
    last: Option<Look>,
    files: HashSet<(u64, u64)>,
    /// How many looks were begun: the number of the last one.
    begun: u64,
    looking: bool,
    /// How many looks there were.
    #[cfg(test)]
    looks: usize,
}

/// One look through the state directories.
#[derive(Debug, Clone, Copy)]
struct Look {
    /// Its place among the looks: one begun after a question has a higher
    /// number than any begun before it, whatever the clocks say.
    number: u64,
    /// When it began, by the wall clock, for the files' `ctime`s, and by the
    /// monotonic clock, to tell the wall clock was set back since.
    wall: std::time::SystemTime,
    steady: std::time::Instant,
    /// Which state directory had one it could not list, if one had: such a
    /// look refuses every file with more than one name it did not find.
    unlisted: Option<&'static str>,
    /// When it ended, by the monotonic clock: what such a look holds for
    /// ([`UNLISTED_FOR`]) is counted from then, however long it took.
    ended: std::time::Instant,
}

/// What was last seen in each set of state directories, by them, and the
/// call for those waiting on a look.
struct Seen {
    by: Mutex<HashMap<Vec<PathBuf>, StateFiles>>,
    looked: std::sync::Condvar,
}

fn seen() -> &'static Seen {
    static SEEN: std::sync::OnceLock<Seen> = std::sync::OnceLock::new();
    SEEN.get_or_init(|| Seen {
        by: Mutex::default(),
        looked: std::sync::Condvar::new(),
    })
}

/// The time a look must have begun after, by the wall clock, to have seen a
/// file whose `ctime` is `secs`.`nanos`: [`STATE_FILES_SLACK`] after the
/// change. `None` when the change is past telling (before 1970, or the
/// slack past the last time there is): no look but one begun after the
/// question will do (fail closed).
fn seen_by_a_look_after(secs: i64, nanos: i64) -> Option<std::time::SystemTime> {
    u64::try_from(secs)
        .ok()
        .and_then(|secs| std::time::UNIX_EPOCH.checked_add(Duration::new(secs, u32::try_from(nanos).unwrap_or(0))))
        .and_then(|changed| changed.checked_add(STATE_FILES_SLACK))
}

impl FsGuard {
    /// The guard for the sessions of the server at `paths`.
    pub fn of(paths: &droppen_instance::paths::Paths) -> Self {
        Self {
            denied: vec![paths.config_dir(), paths.data_dir()],
            allowed: vec![paths.uploads_dir()],
            #[cfg(test)]
            pause: Duration::ZERO,
            #[cfg(test)]
            clock: Arc::default(),
            #[cfg(test)]
            unlisted_for: UNLISTED_FOR,
        }
    }

    /// [`UNLISTED_FOR`], as the guard has it.
    fn unlisted_for(&self) -> Duration {
        #[cfg(test)]
        let held = self.unlisted_for;
        #[cfg(not(test))]
        let held = UNLISTED_FOR;
        held
    }

    /// The wall clock, as the guard reads it.
    fn wall(&self) -> std::time::SystemTime {
        let now = std::time::SystemTime::now();
        #[cfg(test)]
        let now = {
            let offset = self.clock.load(std::sync::atomic::Ordering::SeqCst);
            let by = Duration::from_nanos(offset.unsigned_abs());
            if offset < 0 {
                now - by
            } else {
                now + by
            }
        };
        now
    }

    /// Whether `look` began after a change whose slack ends at `changed`, by
    /// the wall clock, the wall clock not having been set back since it
    /// began (by more than [`CLOCK_DRIFT`] against the monotonic clock).
    fn saw_change(&self, look: Look, changed: Option<std::time::SystemTime>) -> bool {
        let Some(changed) = changed else { return false };
        let steady = look.steady.elapsed();
        let trusted = match self.wall().duration_since(look.wall) {
            Ok(wall) => wall + CLOCK_DRIFT >= steady,
            Err(behind) => steady + behind.duration() <= CLOCK_DRIFT,
        };
        trusted && look.wall > changed
    }

    /// Whether the file `meta` describes is one in the state directories,
    /// the uploads aside. They are looked through once, and again for a file
    /// not found that changed since the last look began (its `ctime`): a new
    /// state file, or a new link to one, which gives its inode a new `ctime`.
    /// One unchanged since is not among them, at once (a package manager's
    /// links made long ago). A look that could not list every directory
    /// counts every file with more than one name it did not find as one of
    /// theirs (fail closed), for [`UNLISTED_FOR`] without looking again, and
    /// the next such question after looks again.
    ///
    /// A look runs outside the lock, one at a time: what is found, or seen
    /// unchanged, meanwhile is answered at once. A question that needs a look
    /// waits for the one under way if that began after the change, and
    /// otherwise for the next, which one of those waiting starts once it is
    /// done, and which counts as begun after the question by its number, not
    /// by a clock: a clock set back costs one more look, never one after
    /// another.
    fn in_state(&self, meta: &std::fs::Metadata) -> Option<Theirs> {
        if self.denied.is_empty() {
            return None;
        }
        let id = (meta.dev(), meta.ino());
        let changed = seen_by_a_look_after(meta.ctime(), meta.ctime_nsec());
        let seen = seen();
        let mut by = seen.by.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // The looks begun before the question.
        let asked = by.entry(self.denied.clone()).or_default().begun;
        loop {
            let state = by.entry(self.denied.clone()).or_default();
            if state.files.contains(&id) {
                return Some(Theirs::Found);
            }
            if let Some(look) = state.last {
                let held = look.unlisted.is_some() && look.ended.elapsed() < self.unlisted_for();
                if held || look.number > asked || (look.unlisted.is_none() && self.saw_change(look, changed)) {
                    return look.unlisted.map(Theirs::Unlisted);
                }
            }
            if state.looking {
                by = seen.looked.wait(by).unwrap_or_else(|poisoned| poisoned.into_inner());
                continue;
            }
            state.begun += 1;
            state.looking = true;
            let (number, wall, steady) = (state.begun, self.wall(), std::time::Instant::now());
            drop(by);
            let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.state_files()));
            by = seen.by.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let state = by.entry(self.denied.clone()).or_default();
            state.looking = false;
            seen.looked.notify_all();
            match found {
                Ok((files, unlisted)) => {
                    state.files = files;
                    state.last = Some(Look {
                        number,
                        wall,
                        steady,
                        unlisted,
                        ended: std::time::Instant::now(),
                    });
                    #[cfg(test)]
                    {
                        state.looks += 1;
                    }
                }
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    }

    /// How many looks through its state directories there were.
    #[cfg(test)]
    fn looks(&self) -> usize {
        seen().by.lock().unwrap().get(&self.denied).map_or(0, |state| state.looks)
    }

    /// The device and inode of every regular file in the state directories,
    /// the uploads aside; no symlink followed, each directory looked in once.
    /// And which state directory had one that could not be listed (its
    /// mode; a race with its removal aside), if one had, which is logged by
    /// that, not by its name.
    fn state_files(&self) -> (HashSet<(u64, u64)>, Option<&'static str>) {
        let id = |meta: &std::fs::Metadata| (meta.dev(), meta.ino());
        // The uploads are not looked in, nor any directory twice.
        let mut looked: HashSet<(u64, u64)> = self
            .allowed
            .iter()
            .filter_map(|dir| std::fs::metadata(dir).ok())
            .map(|meta| id(&meta))
            .collect();
        let mut files = HashSet::new();
        let mut unlisted = None;
        let gone = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
        let mut dirs: Vec<(PathBuf, usize)> = self.denied.iter().cloned().zip(0..).collect();
        while let Some((dir, root)) = dirs.pop() {
            let mut failed = |error: &std::io::Error| {
                if !gone(error) && unlisted.is_none() {
                    let within = if root == 0 { "config" } else { "data" };
                    unlisted = Some(within);
                    tracing::warn!(within, kind = ?error.kind(), "acp file guard: a directory of Droppen's own state could not be listed; files with more than one name are refused until it can");
                }
            };
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(error) => {
                    failed(&error);
                    continue;
                }
            };
            for entry in entries {
                let meta = match entry.and_then(|entry| entry.metadata().map(|meta| (entry.path(), meta))) {
                    Ok(found) => found,
                    Err(error) => {
                        failed(&error);
                        continue;
                    }
                };
                let (path, meta) = meta;
                if meta.is_file() {
                    files.insert(id(&meta));
                } else if meta.is_dir() && looked.insert(id(&meta)) {
                    dirs.push((path, root));
                }
            }
        }
        #[cfg(test)]
        std::thread::sleep(self.pause);
        (files, unlisted)
    }

    /// Why the agent may not reach the file `meta` describes: it is not a
    /// regular file, or it has another name in the state directories.
    fn judge_file(&self, asked: &Path, meta: &std::fs::Metadata) -> Result<(), Error> {
        if !meta.is_file() {
            return Err(Error::new(INVALID_PARAMS, format!("refusing {}: not a regular file", asked.display())));
        }
        if meta.nlink() <= 1 {
            return Ok(());
        }
        match self.in_state(meta) {
            Some(Theirs::Found) => Err(Error::new(
                INVALID_PARAMS,
                format!("refusing {}: it is a file of Droppen's own state directory", asked.display()),
            )),
            Some(Theirs::Unlisted(within)) => Err(Error::new(
                INVALID_PARAMS,
                format!(
                    "refusing {}: it has more than one name, and a directory in Droppen's own {within} directory could not be listed to tell whether it is one of Droppen's files; fix that directory's permissions",
                    asked.display()
                ),
            )),
            None => Ok(()),
        }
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
        let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths));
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
        let guard = FsGuard::of(&paths);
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
        let guard = FsGuard::of(&paths);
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

    /// r2 N2, r3 L-a: a session working in a state directory itself, the data
    /// directory or this instance's, reaches the uploads there and nothing
    /// else: not the databases or their sidecars, the machine key, an
    /// account's credentials, a setup token, the cloud link, nor a file of its
    /// own made there. A hard link to one of them, made where a session works
    /// or among the uploads, is refused, read or written.
    #[tokio::test]
    async fn only_the_uploads_are_reached_even_from_a_state_directory_itself() {
        let home = tempfile::tempdir().unwrap();
        let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
        let state = paths.instance_dir();
        let other = state.with_file_name("other");
        let account = paths.data_dir().join("accounts").join("example-account");
        let capture = paths.data_dir().join("setup-token").join("example-capture");
        let upload = paths.uploads_dir().join("one");
        let work = home.path().join("work");
        for dir in [state.join("agent"), other.clone(), account.clone(), capture.clone(), upload.clone(), paths.config_dir(), work.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let key = state.join("agent").join("machine-key.json");
        let secrets = [
            (paths.instance_db(), "example-state-aaaaaaaa"),
            (PathBuf::from(format!("{}-wal", paths.instance_db().display())), "example-wal-bbbbbbbb"),
            (other.join("state.db"), "example-other-cccccccc"),
            (paths.config_db(), "example-config-dddddddd"),
            (key.clone(), "example-key-eeeeeeee"),
            (account.join(".credentials.json"), "example-oauth-ffffffff"),
            (capture.join("token"), "example-setup-gggggggg"),
            (state.join("cloud.json"), "example-cloud-hhhhhhhh"),
        ];
        for (file, content) in &secrets {
            std::fs::write(file, content).unwrap();
        }
        std::fs::write(upload.join("notes.txt"), "an upload").unwrap();
        let read = |client: &Arc<Client>, path: &Path| {
            let (client, path) = (client.clone(), path.to_path_buf());
            async move { client.handle("fs/read_text_file", json!({"sessionId": "s", "path": path})).await }
        };
        let write = |client: &Arc<Client>, path: &Path| {
            let (client, path) = (client.clone(), path.to_path_buf());
            async move { client.handle("fs/write_text_file", json!({"sessionId": "s", "path": path, "content": "x"})).await }
        };

        for workdir in [paths.data_dir(), state.clone()] {
            let client = Client::new(workdir.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths));
            for (file, content) in &secrets {
                let refused = read(&client, file).await.expect_err("refused");
                assert_eq!(refused.code, INVALID_PARAMS, "{} from {}", file.display(), workdir.display());
                assert!(!refused.message.contains(&content[content.len() - 8..]));
                assert_eq!(write(&client, file).await.expect_err("refused").code, INVALID_PARAMS, "{}", file.display());
            }
            assert_eq!(write(&client, &workdir.join("mine.txt")).await.expect_err("refused").code, INVALID_PARAMS);
            assert!(!workdir.join("mine.txt").exists());
            assert_eq!(read(&client, &upload.join("notes.txt")).await.expect("an upload")["content"], "an upload");
        }

        let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths));
        for link in [work.join("key.json"), upload.join("key.json")] {
            std::fs::hard_link(&key, &link).unwrap();
            let refused = read(&client, &link).await.expect_err("refused");
            assert_eq!(refused.code, INVALID_PARAMS, "{}", link.display());
            assert!(!refused.message.contains("eeeeeeee"));
            assert_eq!(write(&client, &link).await.expect_err("refused").code, INVALID_PARAMS, "{}", link.display());
        }
        for (file, content) in &secrets {
            assert_eq!(std::fs::read_to_string(file).unwrap(), *content, "never written: {}", file.display());
        }
        // A file of the session's own with a second name of its own is not one.
        std::fs::write(work.join("mine.txt"), "mine").unwrap();
        std::fs::hard_link(work.join("mine.txt"), work.join("also-mine.txt")).unwrap();
        assert_eq!(read(&client, &work.join("also-mine.txt")).await.expect("its own")["content"], "mine");
    }

    /// r4 R4-1, R4-2: a state file made after the state directories were
    /// looked through, reached by a hard link made then too, is refused at
    /// once, read or written: the link changed the file since the look.
    #[tokio::test]
    async fn a_state_file_made_after_the_look_is_refused_through_a_new_link_at_once() {
        let home = tempfile::tempdir().unwrap();
        let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
        let work = home.path().join("work");
        for dir in [paths.instance_dir().join("agent"), paths.config_dir(), work.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths));
        let read = |path: PathBuf| {
            let client = client.clone();
            async move { client.handle("fs/read_text_file", json!({"sessionId": "s", "path": path})).await }
        };
        // A file of the session's own with two names: the directories are
        // looked through for it, and it is none of theirs.
        std::fs::write(work.join("mine.txt"), "mine").unwrap();
        std::fs::hard_link(work.join("mine.txt"), work.join("also-mine.txt")).unwrap();
        assert_eq!(read(work.join("also-mine.txt")).await.expect("its own")["content"], "mine");

        let key = paths.instance_dir().join("agent").join("new-key.json");
        std::fs::write(&key, "example-key-ffffffff").unwrap();
        std::fs::hard_link(&key, work.join("new-key.json")).unwrap();
        let refused = read(work.join("new-key.json")).await.expect_err("refused");
        assert_eq!(refused.code, INVALID_PARAMS);
        assert!(!refused.message.contains("ffffffff"));
        let refused = client
            .handle("fs/write_text_file", json!({"sessionId": "s", "path": work.join("new-key.json"), "content": "x"}))
            .await
            .expect_err("refused");
        assert_eq!(refused.code, INVALID_PARAMS);
        assert_eq!(std::fs::read_to_string(&key).unwrap(), "example-key-ffffffff");
    }

    /// r5 R5-2: a change is seen by a look begun the slack after it; one
    /// past telling (before 1970, or the slack past the last time there is)
    /// by none but a look begun after the question.
    #[test]
    fn a_change_past_telling_asks_for_a_look_of_its_own() {
        let now = std::time::SystemTime::now();
        let at = |time: std::time::SystemTime| {
            let since = time.duration_since(std::time::UNIX_EPOCH).unwrap();
            (i64::try_from(since.as_secs()).unwrap(), i64::from(since.subsec_nanos()))
        };
        let long_ago = now - Duration::from_secs(3600);
        let (secs, nanos) = at(long_ago);
        assert_eq!(seen_by_a_look_after(secs, nanos), Some(long_ago + STATE_FILES_SLACK));
        assert_eq!(seen_by_a_look_after(-5, 0), None, "before 1970");
        assert_eq!(seen_by_a_look_after(i64::MAX - 1, 0), None, "the slack past the last time there is");
    }

    /// r5 R5-1: questions that need a look at once share one, and while it
    /// runs, a file seen unchanged since the last look is answered at once.
    #[test]
    fn questions_at_once_share_one_look_and_an_unchanged_file_does_not_wait_for_it() {
        let home = tempfile::tempdir().unwrap();
        let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
        let work = home.path().join("work");
        for dir in [paths.instance_dir().join("agent"), paths.config_dir(), work.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // A link of the session's own, unchanged since well before the first look.
        std::fs::write(work.join("old.txt"), "old").unwrap();
        std::fs::hard_link(work.join("old.txt"), work.join("old-link.txt")).unwrap();
        std::thread::sleep(STATE_FILES_SLACK + Duration::from_millis(100));
        let guard = FsGuard::of(&paths);
        assert!(guard.open_to_read(&work.join("old-link.txt")).is_ok());
        assert_eq!(guard.looks(), 1);

        // A state file made since, linked to from where the session works,
        // asked about once its change is older than the slack.
        let key = paths.instance_dir().join("agent").join("new-key.json");
        std::fs::write(&key, "example-key-gggggggg").unwrap();
        std::fs::hard_link(&key, work.join("new-key.json")).unwrap();
        std::thread::sleep(STATE_FILES_SLACK + Duration::from_millis(100));
        let slow = FsGuard {
            pause: Duration::from_millis(800),
            ..FsGuard::of(&paths)
        };
        let ready = Arc::new(std::sync::Barrier::new(5));
        let askers: Vec<_> = (0..4)
            .map(|_| {
                let (slow, ready, link) = (slow.clone(), Arc::clone(&ready), work.join("new-key.json"));
                std::thread::spawn(move || {
                    ready.wait();
                    slow.open_to_read(&link).is_err()
                })
            })
            .collect();
        ready.wait();
        std::thread::sleep(Duration::from_millis(200));
        let asked = std::time::Instant::now();
        assert!(guard.open_to_read(&work.join("old-link.txt")).is_ok(), "an unchanged link of its own");
        assert!(asked.elapsed() < Duration::from_millis(300), "not waiting for the look: {:?}", asked.elapsed());
        for asker in askers {
            assert!(asker.join().unwrap(), "the new state file is refused through its link");
        }
        assert_eq!(guard.looks(), 2, "one look for the four");
    }

    /// A link of the session's own (`name` and `name-link`) in `work`.
    fn linked(work: &Path, name: &str) -> PathBuf {
        std::fs::write(work.join(name), name).unwrap();
        std::fs::hard_link(work.join(name), work.join(format!("{name}-link"))).unwrap();
        work.join(format!("{name}-link"))
    }

    fn guard_home() -> (tempfile::TempDir, droppen_instance::paths::Paths, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let paths = droppen_instance::paths::Paths::for_instance(home.path().to_path_buf(), "default");
        let work = home.path().join("work");
        for dir in [paths.instance_dir().join("agent"), paths.config_dir(), work.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        (home, paths, work)
    }

    fn set_clock(guard: &FsGuard, by: i64) {
        guard.clock.store(by, std::sync::atomic::Ordering::SeqCst);
    }

    /// r6 R6-1: the clock set back while a question waits for a look costs
    /// one more look, not one after another until the clock catches up.
    #[test]
    fn a_clock_set_back_costs_one_more_look_at_most() {
        let (_home, paths, work) = guard_home();
        let guard = FsGuard::of(&paths);
        let slow = FsGuard {
            pause: Duration::from_millis(600),
            ..guard.clone()
        };
        let link = linked(&work, "fresh");
        // A look under way, begun before the question.
        let first = {
            let (slow, link) = (slow.clone(), link.clone());
            std::thread::spawn(move || slow.open_to_read(&link).is_ok())
        };
        std::thread::sleep(Duration::from_millis(100));
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let (guard, link) = (guard.clone(), link.clone());
            std::thread::spawn(move || tx.send(guard.open_to_read(&link).is_ok()));
        }
        std::thread::sleep(Duration::from_millis(100));
        set_clock(&guard, -10_000_000_000);
        let answered = rx.recv_timeout(Duration::from_secs(3));
        set_clock(&guard, 0);
        assert_eq!(answered, Ok(true), "answered after one more look, not looking until the clock catches up");
        assert!(first.join().unwrap());
    }

    /// r6 R6-1: a look whose start reads later by the wall clock than it
    /// was (the clock set back after it began) does not pass a link made
    /// after it for one it saw.
    #[test]
    fn a_clock_set_back_does_not_pass_a_new_link_for_one_seen() {
        let (_home, paths, work) = guard_home();
        let guard = FsGuard::of(&paths);
        let own = linked(&work, "own");
        set_clock(&guard, 10_000_000_000);
        assert!(guard.open_to_read(&own).is_ok());
        set_clock(&guard, 0);
        let key = paths.instance_dir().join("agent").join("later-key.json");
        std::fs::write(&key, "example-key-hhhhhhhh").unwrap();
        std::fs::hard_link(&key, work.join("later-key.json")).unwrap();
        assert!(guard.open_to_read(&work.join("later-key.json")).is_err());
        assert_eq!(guard.looks(), 2);
    }

    /// r6 V3: a look counts from when it began: a state file made, and linked
    /// to, while it ran, after it listed its directory, is looked for again.
    #[test]
    fn a_state_file_made_while_a_look_runs_is_looked_for_again() {
        let (_home, paths, work) = guard_home();
        let slow = FsGuard {
            pause: STATE_FILES_SLACK + Duration::from_millis(500),
            ..FsGuard::of(&paths)
        };
        // Unchanged since well before the look: it asks for none after it.
        let own = linked(&work, "own");
        std::thread::sleep(STATE_FILES_SLACK + Duration::from_millis(100));
        let looking = {
            let (slow, own) = (slow.clone(), own.clone());
            std::thread::spawn(move || slow.open_to_read(&own).is_ok())
        };
        std::thread::sleep(Duration::from_millis(200));
        let key = paths.instance_dir().join("agent").join("meanwhile-key.json");
        std::fs::write(&key, "example-key-iiiiiiii").unwrap();
        std::fs::hard_link(&key, work.join("meanwhile-key.json")).unwrap();
        assert!(looking.join().unwrap());
        assert!(FsGuard::of(&paths).open_to_read(&work.join("meanwhile-key.json")).is_err());
    }

    /// r6 R6-2, r7 R7-1: a directory of theirs that cannot be listed makes
    /// every file with more than one name not found refused, the session's
    /// own links included, saying why; for a while without looking again,
    /// then looked through again: still not listed, refused for another
    /// while after one look; listed, the session's own link is its own again.
    /// A file with one name is not asked about.
    #[test]
    fn a_directory_of_theirs_that_cannot_be_listed_refuses_every_link_not_found_for_a_while() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            // Root lists every directory whatever its mode.
            return;
        }
        let (_home, paths, work) = guard_home();
        let locked = paths.instance_dir().join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("secret.json"), "example-secret-jjjjjjjj").unwrap();
        std::fs::hard_link(locked.join("secret.json"), work.join("secret.json")).unwrap();
        // Unchanged since well before the first look: only the look's not
        // listing a directory keeps it from being taken for the session's own.
        let own = linked(&work, "own");
        std::fs::write(work.join("single.txt"), "single").unwrap();
        std::thread::sleep(STATE_FILES_SLACK + Duration::from_millis(100));
        let held = Duration::from_millis(400);
        let guard = FsGuard {
            unlisted_for: held,
            ..FsGuard::of(&paths)
        };
        let mode = |mode: u32| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode)).unwrap();

        mode(0o111);
        let secret = guard.open_to_read(&work.join("secret.json"));
        let own_held = guard.open_to_read(&own);
        let single = guard.open_to_read(&work.join("single.txt"));
        let looks_held = guard.looks();
        std::thread::sleep(held + Duration::from_millis(100));
        let own_again = guard.open_to_read(&own);
        let looks_again = guard.looks();
        mode(0o755);
        let own_still_held = guard.open_to_read(&own);
        let looks_still = guard.looks();
        std::thread::sleep(held + Duration::from_millis(100));
        let own_listed = guard.open_to_read(&own);
        let secret_listed = guard.open_to_read(&work.join("secret.json"));

        let why = secret.expect_err("the link into the directory not listed");
        assert!(why.message.contains("could not be listed") && why.message.contains("own data directory"), "{}", why.message);
        assert!(!why.message.contains("locked"), "the directory not named");
        assert!(own_held.is_err(), "fail closed: every link not found");
        assert!(single.is_ok());
        assert_eq!(looks_held, 1, "no look again meanwhile");
        assert!(own_again.is_err(), "still not listed");
        assert_eq!(looks_again, 2, "one look once the while is over");
        assert!(own_still_held.is_err() && looks_still == 2, "listed now, but held for its while");
        assert!(own_listed.is_ok(), "listed: its own link is its own again");
        assert!(secret_listed.expect_err("found").message.contains("own state directory"));
    }

    /// r8 R8-2: a look that could not list a directory holds from when it
    /// ended, so one that took longer than its while still holds after.
    #[test]
    fn a_look_longer_than_its_while_still_holds_after_it() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            // Root lists every directory whatever its mode.
            return;
        }
        let (_home, paths, work) = guard_home();
        let locked = paths.instance_dir().join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        let own = linked(&work, "own");
        let slow = FsGuard {
            pause: Duration::from_millis(600),
            unlisted_for: Duration::from_millis(300),
            ..FsGuard::of(&paths)
        };
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o111)).unwrap();
        let first = slow.open_to_read(&own);
        let second = slow.open_to_read(&own);
        let looks = slow.looks();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(first.is_err() && second.is_err());
        assert_eq!(looks, 1, "the second held by the first");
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
        let client = Client::new(work.clone(), droppen_base::process_env::clean_env_bare(), FsGuard::of(&paths));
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
