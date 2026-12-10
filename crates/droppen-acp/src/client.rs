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
mod tests;
