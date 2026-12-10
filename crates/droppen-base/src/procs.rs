//! What a pid means once the process that spawned it is gone.
//!
//! Everything remote-hand adopts after a restart — an injected CLI run, an
//! embedded app, a pty shim — is remembered as a number in a file. A number in a
//! file is not a process. Between the write and the next boot the machine may
//! have rebooted, the child may have crashed, and — the case this module exists
//! for — the kernel may have handed that number to something else entirely. Pids
//! wrap: on a busy macOS box the counter is 15 bits by default, so "the pid we
//! wrote yesterday" and "somebody's `make`" are the same integer far more often
//! than the arithmetic suggests.
//!
//! `kill(pid, 0)` answers "some process has this pid", which is not the question
//! adoption asks. Adopting a stranger would mean reporting somebody else's build
//! as a live agent run, blocking the composer on it, and eventually `SIGTERM`ing
//! it when the idle watchdog gave up. So there are two stronger guards here, and
//! which one a caller wants depends on what its record remembers.
//!
//! # [`is_same_process`] — identity, when a token was recorded
//!
//! The exact guard. A record stores *two* things: the pid, and a token derived
//! from the process's start time — the one property a recycled pid cannot share,
//! because two processes with the same pid necessarily started at different
//! moments. Both must match.
//!
//! The token is deliberately opaque and platform-specific:
//!
//! * **macOS** — `proc_pidinfo(PROC_PIDTBSDINFO)`, whose `pbi_start_tvsec` /
//!   `pbi_start_tvusec` are the process's start time. A documented `libproc`
//!   call, not a guess at `kinfo_proc`'s layout.
//! * **Linux** — field 22 of `/proc/<pid>/stat`, the start time in clock ticks
//!   since boot.
//! * **anything else** — `None`, and the guard degrades to bare liveness. A
//!   token that could not be read is never treated as a mismatch, in either
//!   direction: refusing to adopt because a platform has no clock to check would
//!   throw away a live run on every restart, which is worse than the narrow
//!   reuse window it protects against.
//!
//! The tokens of two different boots are not comparable, and nothing tries to: a
//! token is only ever compared against one taken for the same pid.
//!
//! # [`is_running`] — recognition, when only a program name was recorded
//!
//! The guard in front of every *signal* aimed at a process this server did not
//! spawn. Adoption can afford to be wrong (it fails to adopt, and an app is left
//! running); killing cannot. So this one fails closed in both directions: a dead
//! pid is not running anything, and a live pid `ps` will not describe is assumed
//! to belong to somebody else. It loses an app and never a stranger.
//!
//! Neither guard is needed for a process the *running* server started: that one
//! is still its child, watched by a supervisor that stores the moment it exits,
//! and a pid cannot be recycled while its parent has yet to reap it.
//!
//! # [`start_time`] — a wall-clock start, for a record somebody else wrote
//!
//! A file another program wrote holds no token of ours, but it may say when its
//! process started, by the wall clock: Claude Code's live-session registration
//! does. The same start time as the token, as a [`SystemTime`], is what that
//! record can be held to: a process at its pid that started *after* the record
//! says its own did is somebody else.
//!
//! Only on macOS, whose kernel stamps the wall-clock start at fork and never
//! recomputes it. Linux keeps clock ticks since boot, and turning them into a
//! wall-clock time means adding the boot's own (`btime`), which jumps whenever
//! the clock is stepped — a VM resumed, NTP's first sync — while the time the
//! record wrote stays put: one forward step of a few seconds would read every
//! process started before it as a stranger. So Linux answers `None`, and a
//! caller falls back to liveness, as it does for a record with no time in it.

use std::time::{Duration, SystemTime};

/// How long a process group is given to stop before it is made to.
const KILL_GRACE: Duration = Duration::from_secs(3);

/// How long `ps` is given to answer before its answer is given up on.
const PS_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether a process is still there.
///
/// Pid 1 is refused as well as [`exists`]'s pid 0: `kill(1, …)` is init, which
/// is never a child this server is tracking.
pub fn alive(pid: u32) -> bool {
    pid != 1 && exists(pid)
}

/// Whether some process has this pid, ours or not.
///
/// `kill(pid, 0)` performs the permission and existence checks and delivers
/// nothing, which is exactly the question a corpse guard asks. `EPERM` counts as
/// alive: the process exists, it simply is not ours — which is the case for a
/// shim adopted across a user switch, and refusing to attach then would be a
/// false negative.
///
/// Pid 0 is refused: `kill(0, …)` addresses this process's own group.
pub fn exists(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: signal 0 is the existence probe; it delivers nothing and touches
    // no memory.
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Whether `pid` is alive *and* is still the process `token` was taken from.
///
/// `None` for `token` means the record predates the guard or the platform has
/// none; liveness alone then decides.
pub fn is_same_process(pid: u32, token: Option<&str>) -> bool {
    if !alive(pid) {
        return false;
    }
    match (token, start_token(pid)) {
        (Some(recorded), Some(current)) => recorded == current,
        // Either side missing is "cannot tell", which reads as the same process:
        // see the module docs for why that direction is the safe one.
        _ => true,
    }
}

/// Strict fail-closed identity check for destructive signals such as `SIGKILL`.
///
/// Returns `true` ONLY when `pid > 1` is alive AND both the recorded start
/// token and the live kernel start token are present, non-empty, and equal.
/// Missing or unreadable tokens always return `false` so `SIGKILL` is never
/// sent to an unverified or recycled PID.
pub fn is_same_process_strict(pid: u32, token: Option<&str>) -> bool {
    if !alive(pid) {
        return false;
    }
    let Some(recorded) = token.filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(current) = start_token(pid).filter(|s| !s.is_empty()) else {
        return false;
    };
    recorded == current
}

/// An opaque token for when `pid` started, or `None` if it cannot be read.
#[cfg(target_os = "macos")]
pub fn start_token(pid: u32) -> Option<String> {
    let info = bsd_info(pid)?;
    Some(format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec))
}

/// When `pid` started, by the wall clock, or `None` if it cannot be read.
///
/// The moment [`start_token`] spells, to the microsecond: stamped at fork by
/// the clock of that moment, and never recomputed, so a clock set since does
/// not move it.
#[cfg(target_os = "macos")]
pub fn start_time(pid: u32) -> Option<SystemTime> {
    let info = bsd_info(pid)?;
    let micros = u32::try_from(info.pbi_start_tvusec).ok().filter(|&us| us < 1_000_000)?;
    Some(SystemTime::UNIX_EPOCH + Duration::new(info.pbi_start_tvsec, micros * 1_000))
}

/// The kernel's BSD description of `pid`, which is where its start time is.
#[cfg(target_os = "macos")]
fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    if pid == 0 {
        return None;
    }
    // SAFETY: `libc::proc_bsdinfo` is a plain-old-data C struct of integers and
    // fixed byte arrays for which an all-zero bit pattern is valid.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is a live, correctly sized `proc_bsdinfo` this call fills
    // in; `proc_pidinfo` writes at most `size` bytes into it and touches
    // nothing else.
    let read = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut libc::proc_bsdinfo as *mut libc::c_void,
            size,
        )
    };
    // A short read means the kernel did not fill the struct — a process that
    // exited between the liveness probe and here, or one this uid may not
    // inspect. Either way there is no start time to compare.
    if read != size {
        return None;
    }
    Some(info)
}

/// An opaque token for when `pid` started, or `None` if it cannot be read.
#[cfg(target_os = "linux")]
pub fn start_token(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 2 is the executable name in parentheses and may itself contain
    // spaces and parentheses, so the split has to start after the *last* `)`
    // rather than at the first space.
    let after_comm = raw.rsplit_once(')')?.1;
    // What follows `)` begins at field 3, so field 22 is the 20th token.
    let starttime = after_comm.split_whitespace().nth(19)?;
    Some(starttime.to_string())
}

/// An opaque token for when `pid` started, or `None` if it cannot be read.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn start_token(_pid: u32) -> Option<String> {
    None
}

/// When `pid` started, by the wall clock: never known here.
///
/// On Linux the only wall-clock start there is moves with every clock step
/// (see the module docs), which is worse than none: a caller holding a record
/// to it would turn a step into a stranger. Elsewhere there is no clock to read.
#[cfg(not(target_os = "macos"))]
pub fn start_time(_pid: u32) -> Option<SystemTime> {
    None
}

/// The full command line of `pid`, as `ps(1)` reports it, or `None`.
///
/// `-o command=` rather than `-o comm=` deliberately. `code-server` is a node
/// script: the *executable* is `node`, and on Linux `comm` is additionally
/// truncated to 15 characters. The only place the name that identifies the
/// process survives is the argument vector.
pub async fn command_line(pid: u32) -> Option<String> {
    let output = tokio::process::Command::new("/bin/ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    // A `ps` that never returns must not hold a boot up; adoption runs before
    // the listener exists.
    let output = tokio::time::timeout(PS_TIMEOUT, output).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// One live (non-zombie) process entry read from `ps(1)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    /// Process id.
    pub pid: u32,
    /// Parent process id.
    pub ppid: u32,
    /// Process group id.
    pub pgid: u32,
    /// Full argument vector as reported by `ps -o args=`.
    pub command: String,
}

/// Snapshot every live (non-zombie) process visible to this user via `ps(1)`,
/// falling back to `/proc` on Linux when `/bin/ps` is absent or fails.
///
/// Returns `None` if neither source can be read.
pub async fn list_processes() -> Option<Vec<ProcessInfo>> {
    let output = tokio::process::Command::new("/bin/ps")
        .args(["-eo", "pid=,ppid=,pgid=,stat=,args="])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    if let Ok(Ok(output)) = tokio::time::timeout(PS_TIMEOUT, output).await {
        if output.status.success() {
            return Some(parse_ps_output(&String::from_utf8_lossy(&output.stdout)));
        }
    }
    #[cfg(target_os = "linux")]
    {
        tokio::task::spawn_blocking(list_processes_procfs).await.ok().flatten()
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Pure-Rust Linux `/proc` fallback for [`list_processes`] on minimal hosts
/// without `/bin/ps`.
#[cfg(target_os = "linux")]
fn list_processes_procfs() -> Option<Vec<ProcessInfo>> {
    let entries = std::fs::read_dir("/proc").ok()?;
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else { continue };
        let Ok(pid) = pid_str.parse::<u32>() else { continue };
        let dir = entry.path();
        let Ok(stat) = std::fs::read_to_string(dir.join("stat")) else { continue };
        let Some((comm_part, after_comm)) = stat.rsplit_once(')') else { continue };
        let mut fields = after_comm.split_whitespace();
        let Some(state) = fields.next() else { continue };
        if state.starts_with('Z') || state.starts_with('z') {
            continue;
        }
        let Some(ppid) = fields.next().and_then(|s| s.parse::<u32>().ok()) else { continue };
        let Some(pgid) = fields.next().and_then(|s| s.parse::<u32>().ok()) else { continue };
        let command = std::fs::read(dir.join("cmdline"))
            .ok()
            .map(|bytes| {
                bytes
                    .split(|&b| b == 0)
                    .filter(|part| !part.is_empty())
                    .map(|part| String::from_utf8_lossy(part).into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|cmd| !cmd.trim().is_empty())
            .unwrap_or_else(|| {
                comm_part
                    .split_once('(')
                    .map(|(_, comm)| comm.to_string())
                    .unwrap_or_default()
            });
        if command.trim().is_empty() {
            continue;
        }
        out.push(ProcessInfo {
            pid,
            ppid,
            pgid,
            command,
        });
    }
    (!out.is_empty()).then_some(out)
}

/// Parse lines emitted by `ps -eo pid=,ppid=,pgid=,stat=,args=`, skipping
/// zombies (`Z` / `z`) and malformed lines.
fn parse_ps_output(raw: &str) -> Vec<ProcessInfo> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        let Some((pid, rest)) = take_token(trimmed) else { continue };
        let Some((ppid, rest)) = take_token(rest) else { continue };
        let Some((pgid, rest)) = take_token(rest) else { continue };
        let Some((stat, rest)) = take_token(rest) else { continue };
        if stat.starts_with('Z') || stat.starts_with('z') {
            continue;
        }
        let command = rest.trim();
        if command.is_empty() {
            continue;
        }
        let (Ok(pid), Ok(ppid), Ok(pgid)) = (pid.parse::<u32>(), ppid.parse::<u32>(), pgid.parse::<u32>()) else {
            continue;
        };
        out.push(ProcessInfo {
            pid,
            ppid,
            pgid,
            command: command.to_string(),
        });
    }
    out
}

fn take_token(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    match s.find(char::is_whitespace) {
        Some(idx) => Some((&s[..idx], &s[idx..])),
        None => Some((s, "")),
    }
}

/// Whether `pid` is still running something whose command line names `program`.
///
/// Fails closed in both directions — see the module docs.
pub async fn is_running(pid: u32, program: &str) -> bool {
    if !alive(pid) {
        return false;
    }
    match command_line(pid).await {
        Some(line) => line.contains(program),
        None => {
            tracing::warn!(pid, "cannot read the command line of an adopted pid; treating it as not ours");
            false
        }
    }
}

/// Signal a whole process group.
///
/// An app is spawned into a group of its own (`process_group(0)`) precisely so
/// this reaches every node process `code-server` started, and not one of ours.
///
/// The `<= 1` guard matters because these are the two wildcard values: a pid
/// that was never learned is `0`, and `kill(-0, …)` means "my own process
/// group" — the server's — while `kill(-1, …)` means "every process I may
/// signal". Both are the accident, not the intent. It is a `libc::kill` rather
/// than a `kill(1)` for the same reason: a computed pid put into a string that
/// another program re-parses is how a missing `--` becomes an outage.
pub fn signal_group(pid: u32, signal: libc::c_int) {
    let group = pid as libc::pid_t;
    if group <= 1 {
        tracing::warn!(pid, "refusing to signal an implausible process group");
        return;
    }
    // SAFETY: a signal to a process group id derived from a pid this server
    // spawned, guarded above against the two wildcard values.
    unsafe {
        libc::kill(-group, signal);
    }
}

/// Kill process group `pid` at once (`SIGKILL`), for a caller that cannot wait:
/// a guard dropped with what it guards.
pub fn kill_group(pid: u32) {
    signal_group(pid, libc::SIGKILL);
}

/// Whether any process in process group `pid` is still alive (`kill(-pid, 0)`).
pub fn group_alive(pid: u32) -> bool {
    let group = pid as libc::pid_t;
    if group <= 1 {
        return false;
    }
    // SAFETY: signal 0 checks whether any member of process group `pid` exists.
    let rc = unsafe { libc::kill(-group, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Stop a whole process group and wait for it: `SIGTERM`, up to `grace` for
/// every member to go, then `SIGKILL`.
///
/// For a short-lived helper spawned into a group of its own, whose wrapper
/// (`sh -c`, `npx`, `uvx`) may have started children that outlive it. Unlike
/// [`terminate_group`] the caller waits, so nothing of the group is left
/// running once this returns.
pub async fn stop_group(pid: u32, grace: Duration) {
    if !group_alive(pid) {
        return;
    }
    signal_group(pid, libc::SIGTERM);
    let deadline = tokio::time::Instant::now() + grace;
    while group_alive(pid) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if group_alive(pid) {
        signal_group(pid, libc::SIGKILL);
    }
}

/// [`stop_group`] for a group whose leader is the caller's own child: `reap`
/// is called between looks, so the leader, once it exited and the caller
/// reaped it, stops counting as a member still there.
pub async fn stop_group_reaping(pid: u32, grace: Duration, mut reap: impl FnMut()) {
    reap();
    if !group_alive(pid) {
        return;
    }
    signal_group(pid, libc::SIGTERM);
    let deadline = tokio::time::Instant::now() + grace;
    loop {
        reap();
        if !group_alive(pid) || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if group_alive(pid) {
        signal_group(pid, libc::SIGKILL);
    }
}

/// Stop several process groups at once, the caller's thread blocked
/// meanwhile: `SIGTERM` to every one, up to `grace` for all their members to
/// go, then `SIGKILL` to what is left, and up to [`KILLED_WAIT`] more for it
/// to be gone. For a server on its way out, which must leave nothing of them
/// behind and has no runtime left to wait on; `reap` is called between
/// looks, as for [`stop_group_reaping`].
pub fn stop_groups_now(pids: &[u32], grace: Duration, mut reap: impl FnMut()) {
    let mut left: Vec<u32> = pids.iter().copied().filter(|&pid| group_alive(pid)).collect();
    let mut wait = |left: &mut Vec<u32>, deadline: std::time::Instant| {
        while !left.is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            reap();
            left.retain(|&pid| group_alive(pid));
        }
    };
    for &pid in &left {
        signal_group(pid, libc::SIGTERM);
    }
    wait(&mut left, std::time::Instant::now() + grace);
    for &pid in &left {
        signal_group(pid, libc::SIGKILL);
    }
    wait(&mut left, std::time::Instant::now() + KILLED_WAIT);
}

/// How long a group sent `SIGKILL` is waited for, its members to be reaped.
const KILLED_WAIT: Duration = Duration::from_secs(1);

/// What a child is to run between fork and exec (`pre_exec`) to be killed
/// (`SIGKILL`) when this process dies: `PR_SET_PDEATHSIG`, and an end of its
/// own if this process died before the child could ask. The signal follows
/// the *thread* that started the child, so a child is to be started from one
/// that lives as long as the process (a runtime's worker, not a blocking
/// thread that exits once idle). It reaches the child only, not what the
/// child starts.
#[cfg(target_os = "linux")]
pub fn die_with_parent() -> impl FnMut() -> std::io::Result<()> + Send + Sync + 'static {
    // SAFETY: `getpid` has no preconditions.
    let parent = unsafe { libc::getpid() };
    move || {
        // SAFETY: `prctl` and `getppid` are async-signal-safe, as a
        // `pre_exec` closure must be.
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
        }
        Ok(())
    }
}

/// Whether a member of process group `pgid` has `marker` (a `NAME=value`)
/// in its environment, as it was started with it: what tells a group a
/// server started from a stranger's that took its number, whose members a
/// marker it never set does not reach. Only processes of the same user are
/// read; `false` where it cannot be told.
#[cfg(target_os = "linux")]
pub fn group_marked(pgid: u32, marker: &str) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else { return false };
    let group = pgid.to_string();
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            // Field 5, after the name in parentheses (which may hold anything).
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(2).map(|pgrp| pgrp == group)))
                .unwrap_or(false)
        })
        .any(|pid| std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|environ| environ.split(|&byte| byte == 0).any(|var| var == marker.as_bytes())))
}

/// Whether a member of process group `pgid` has `marker` (a `NAME=value`)
/// in its environment, as it was started with it (`KERN_PROCARGS2`); see the
/// Linux one.
#[cfg(target_os = "macos")]
pub fn group_marked(pgid: u32, marker: &str) -> bool {
    let Ok(group) = libc::pid_t::try_from(pgid) else { return false };
    let mut pids: Vec<libc::pid_t> = vec![0; 4096];
    let room = libc::c_int::try_from(pids.len() * std::mem::size_of::<libc::pid_t>()).unwrap_or(libc::c_int::MAX);
    // SAFETY: `proc_listpgrppids` writes at most `room` bytes into `pids`,
    // which has that many. What it answers is not read for a length (a
    // count of pids or of bytes, by version): the buffer starts zeroed, and
    // every pid it wrote is not.
    let written = unsafe { libc::proc_listpgrppids(group, pids.as_mut_ptr().cast(), room) };
    if written <= 0 {
        return false;
    }
    pids.iter()
        .filter(|&&pid| pid > 0)
        .any(|&pid| environment(pid).is_some_and(|environ| environ.iter().any(|var| var == marker.as_bytes())))
}

/// The environment process `pid` was started with, as `NAME=value`s: what
/// `KERN_PROCARGS2` gives after its argument count, its executable's path
/// and its arguments.
#[cfg(target_os = "macos")]
fn environment(pid: libc::pid_t) -> Option<Vec<Vec<u8>>> {
    let mut most: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut name = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: `sysctl` writes at most `size` bytes, an int's, into `most`.
    let rc = unsafe { libc::sysctl(name.as_mut_ptr(), 2, (&mut most as *mut libc::c_int).cast(), &mut size, std::ptr::null_mut(), 0) };
    if rc != 0 {
        return None;
    }
    let mut buffer = vec![0u8; usize::try_from(most).ok()?];
    let mut size = buffer.len();
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: `sysctl` writes at most `size` bytes, `buffer`'s length, into it.
    let rc = unsafe { libc::sysctl(name.as_mut_ptr(), 3, buffer.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) };
    if rc != 0 {
        return None;
    }
    buffer.truncate(size);
    let argc = usize::try_from(i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?)).ok()?;
    let rest = &buffer[4..];
    // The executable's path, then NULs up to the first argument.
    let rest = &rest[rest.iter().position(|&byte| byte == 0)?..];
    let rest = &rest[rest.iter().position(|&byte| byte != 0)?..];
    let environ = rest.split(|&byte| byte == 0).skip(argc).take_while(|var| !var.is_empty()).map(<[u8]>::to_vec).collect();
    Some(environ)
}

/// Whether a member of process group `pgid` has `marker` in its
/// environment: never known here.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn group_marked(_pgid: u32, _marker: &str) -> bool {
    false
}

/// An opaque token for this boot of the machine, or `None` if it cannot be
/// read: a record that names a process group of an earlier boot names
/// nothing of this one.
#[cfg(target_os = "linux")]
pub fn boot_token() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(id.trim().to_string()).filter(|id| !id.is_empty())
}

/// An opaque token for this boot of the machine: when it booted
/// (`kern.boottime`), or `None` if that cannot be read.
#[cfg(target_os = "macos")]
pub fn boot_token() -> Option<String> {
    // SAFETY: a zeroed `timeval` is a valid value of it.
    let mut booted: libc::timeval = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::timeval>();
    // SAFETY: `sysctlbyname` writes at most `size` bytes into `booted`, which
    // is that big, and reads the NUL-terminated name.
    let rc = unsafe {
        libc::sysctlbyname(
            b"kern.boottime\0".as_ptr().cast(),
            (&mut booted as *mut libc::timeval).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && booted.tv_sec > 0).then(|| format!("{}.{:06}", booted.tv_sec, booted.tv_usec))
}

/// An opaque token for this boot of the machine: never known here.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn boot_token() -> Option<String> {
    None
}

/// Ask a process group to stop, and insist if it does not.
///
/// `code-server` handles `SIGTERM` and takes a moment over it — it has a
/// workspace state database to close — so the polite signal is the one that
/// matters and the escalation is the backstop. Requires a runtime: the
/// escalation is a timer, not a sleep on the caller's thread.
pub fn terminate_group(pid: u32) {
    signal_group(pid, libc::SIGTERM);
    tokio::spawn(async move {
        tokio::time::sleep(KILL_GRACE).await;
        if alive(pid) {
            tracing::info!(pid, "an app ignored SIGTERM; killing its process group");
            signal_group(pid, libc::SIGKILL);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A group is told by a marker its members were started with: not by
    /// another value of it, and not one none of whose members has it.
    #[test]
    fn a_group_is_told_by_a_marker_its_members_were_started_with() {
        use std::os::unix::process::CommandExt;
        const MARK: &str = "DROPPEN_TEST_GROUP_MARK=example-mark-1";
        let sleeper = |marked: bool| {
            let mut sleep = std::process::Command::new("sleep");
            sleep.arg("30").process_group(0);
            if marked {
                sleep.env("DROPPEN_TEST_GROUP_MARK", "example-mark-1");
            }
            sleep.spawn().expect("sleep")
        };
        let (mut marked, mut unmarked) = (sleeper(true), sleeper(false));
        // Read once the new program runs, with its own environment.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !group_marked(marked.id(), MARK) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let told = (
            group_marked(marked.id(), MARK),
            group_marked(marked.id(), "DROPPEN_TEST_GROUP_MARK=example-mark-2"),
            group_marked(unmarked.id(), MARK),
        );
        for sleeper in [&mut marked, &mut unmarked] {
            let _ = sleeper.kill();
            let _ = sleeper.wait();
        }
        assert_eq!(told, (true, false, false));
    }

    #[test]
    fn a_process_is_identified_by_its_pid_and_when_it_started() {
        let me = std::process::id();
        let token = start_token(me);
        assert!(token.is_some(), "this platform is macOS or Linux, so a start time must be readable");
        assert_eq!(token, start_token(me), "the token of one process never changes");
        assert!(is_same_process(me, token.as_deref()));

        // The guard's whole point: same pid, a token from some other moment.
        assert!(!is_same_process(me, Some("0.000000")), "a recycled pid is not the same process");

        // A pid that cannot exist is not alive, whatever token is offered.
        assert!(!is_same_process(u32::MAX - 1, None));
        assert!(!is_same_process(u32::MAX - 1, token.as_deref()));

        // A record written before the guard existed still adopts on liveness.
        assert!(is_same_process(me, None));
    }

    /// What a registration written by another program is held to, on macOS:
    /// the process at its pid started no later than the registration says its
    /// own did.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_is_dated_by_the_wall_clock() {
        let me = start_time(std::process::id()).expect("macOS dates every process it can describe");
        let now = SystemTime::now();
        assert!(me <= now, "this process started before now");
        assert!(now.duration_since(me).expect("in the past") < Duration::from_secs(24 * 3600), "and recently: {me:?}");

        // A process started after a moment is dated after it, give or take
        // the clock's own rounding.
        let before = SystemTime::now();
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn");
        let started = start_time(child.id());
        child.kill().expect("kill");
        child.wait().expect("reap");
        let started = started.expect("a live child is dated");
        assert!(started + Duration::from_secs(2) >= before, "{started:?} is not before {before:?}");
        assert!(start_time(child.id()).is_none(), "a reaped child is not dated at all");
        assert!(start_time(0).is_none());
    }

    /// Linux has a start in ticks since boot, but no wall-clock start that a
    /// clock step leaves alone, so it gives none: a record is then held to
    /// liveness, never to a time that may have jumped.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn no_wall_clock_start_is_offered_where_a_clock_step_would_move_it() {
        let me = std::process::id();
        assert!(alive(me));
        assert!(start_time(me).is_none(), "not even for this live process");
        #[cfg(target_os = "linux")]
        assert!(start_token(me).is_some(), "while the exact token is still there for `is_same_process`");
    }

    #[test]
    fn a_dead_child_is_neither_alive_nor_identifiable() {
        let child = std::process::Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().expect("spawn");
        let pid = child.id();
        let mut child = child;
        child.wait().expect("reap");
        assert!(!alive(pid), "a reaped child is gone");
        assert!(!is_same_process(pid, None));
    }

    #[tokio::test]
    async fn a_process_is_recognised_by_its_arguments_and_not_its_executable() {
        let mine = std::process::id();
        assert!(alive(mine), "this process is alive");

        let line = command_line(mine).await.expect("ps describes this process");
        assert!(!line.is_empty());
        // The test binary's own command line is the one thing that is certainly
        // in it, and it is an *argument*, not the interpreter's name.
        let exe = std::env::current_exe().expect("current exe");
        let stem = exe.file_name().expect("file name").to_string_lossy().into_owned();
        assert!(line.contains(&stem), "{line} should name {stem}");

        assert!(is_running(mine, &stem).await, "the guard lets through what it recognises");
        assert!(!is_running(mine, "definitely-not-this-program").await, "and refuses what it does not");
    }

    #[tokio::test]
    async fn a_pid_that_is_not_there_is_never_running_anything() {
        // Above every platform's `pid_max`, so no test can be unlucky enough to
        // have been handed it.
        let absent = u32::MAX - 1;
        assert!(!alive(absent));
        assert!(command_line(absent).await.is_none(), "ps has nothing to say about it");
        assert!(!is_running(absent, "code-server").await);
    }

    #[test]
    fn liveness_is_a_signal_probe_and_never_a_wildcard() {
        assert!(alive(std::process::id()), "this process is alive");
        assert!(!alive(0), "pid 0 is `my own process group`, not a process");
        assert!(!alive(1), "pid 1 is never a shell of ours");
        // A pid that cannot exist: the reserved maximum on every platform this
        // runs on is well below it.
        assert!(!alive(u32::MAX - 1));
    }

    #[test]
    fn is_same_process_strict_fails_closed_on_missing_or_mismatched_token() {
        let me = std::process::id();
        assert!(!is_same_process_strict(0, Some("any")), "pid 0 must fail closed");
        assert!(!is_same_process_strict(1, Some("any")), "pid 1 must fail closed");
        assert!(!is_same_process_strict(me, None), "missing recorded token must fail closed");
        assert!(!is_same_process_strict(me, Some("")), "empty recorded token must fail closed");
        assert!(
            !is_same_process_strict(me, Some("definitely-wrong-token")),
            "mismatched token must fail closed"
        );
        if let Some(tok) = start_token(me) {
            assert!(
                is_same_process_strict(me, Some(&tok)),
                "matching live start token must succeed"
            );
        }
    }

    #[test]
    fn the_wildcard_process_groups_are_never_signalled() {
        // `kill(-0, SIGKILL)` would take down this test binary, and `kill(-1, …)`
        // every process the user owns. Reaching either is the bug; that this
        // test returns at all is the assertion.
        for wildcard in [0, 1] {
            signal_group(wildcard, libc::SIGKILL);
        }
    }

    #[test]
    fn parse_ps_output_parses_columns_and_skips_zombies() {
        let sample = "\
  100    1  100 Ss   claude --resume abc --model sonnet
  101  100  100 S    droppen-server mcp-agents
  102  100  100 Z+   (sh) <defunct>
  103  100  100 S    /bin/sh -c sleep 60 && echo hi
";
        let parsed = parse_ps_output(sample);
        assert_eq!(
            parsed,
            vec![
                ProcessInfo {
                    pid: 100,
                    ppid: 1,
                    pgid: 100,
                    command: "claude --resume abc --model sonnet".into(),
                },
                ProcessInfo {
                    pid: 101,
                    ppid: 100,
                    pgid: 100,
                    command: "droppen-server mcp-agents".into(),
                },
                ProcessInfo {
                    pid: 103,
                    ppid: 100,
                    pgid: 100,
                    command: "/bin/sh -c sleep 60 && echo hi".into(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn list_processes_sees_a_live_child_of_this_process() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let child_pid = child.id();
        let me = std::process::id();
        let procs = list_processes().await.expect("ps output");
        let found = procs.iter().find(|p| p.pid == child_pid).expect("child listed");
        assert_eq!(found.ppid, me);
        assert!(found.command.contains("sleep"), "{}", found.command);
        let _ = child.kill();
        let _ = child.wait();
    }
}
