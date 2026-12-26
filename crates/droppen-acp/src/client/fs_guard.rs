//! File-request guard for the ACP client ([`FsGuard`]).
//!
//! Keeps ACP `fs/*` requests out of Droppen's own state directories (aside
//! from uploads), `/dev`, `/proc`, and non-regular files.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use super::{Error, INTERNAL_ERROR, INVALID_PARAMS, RESOURCE_NOT_FOUND};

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

#[cfg(test)]
mod tests;
