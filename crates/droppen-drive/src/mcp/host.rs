//! Extra MCP servers that run a local command (`stdio`), hosted by this server
//! for the loopback proxy ([`super::proxy`]).
//!
//! An agent reaches such a server exactly as it reaches an HTTP one: through
//! `droppen mcp-bridge` and `/api/mcp-proxy/{id}`. The proxy starts the command
//! here, as a process of this server's own, with the server's stored
//! environment, so the credentials in it stay in this server's process tree:
//! never in the agent's environment, its `session/new`, or a command line.
//! They are in the process's own environment, though, which anything running
//! as the same OS user can read (`/proc/<pid>/environ`, `ps eww`). The file
//! guard refuses `/proc` to the files an agent asks for through ACP
//! (`fs/read_text_file`) and nothing more. A command an agent runs through
//! ACP's terminal (`terminal/*`), which this server runs as its own user, is
//! outside that guard, and so is a file or shell tool of the agent's own,
//! which works with the access of the user it runs as: either reads that
//! environment like any local command's.
//!
//! # Lifecycle
//!
//! * One process per upstream session. `initialize` starts one and names it
//!   with a fresh `Mcp-Session-Id`, and every later request carries that id.
//!   The id is bound to the session, its process (the nonce of the token that
//!   started it, [`super::lease`]), the server and the server's generation;
//!   for any other caller it does not exist (`404`),
//!   which is also what a client hears once the process is gone, and what
//!   makes the bridge initialize again.
//! * A process ends when its client sends `DELETE`, when it has had nothing to
//!   do for [`STDIO_IDLE`] (a request its client gave up on is nothing to
//!   do, and neither is what it says while no request is open, however
//!   much), when its session is revoked or the session's agent process that
//!   started it ends (found at the next idle check), when the server is
//!   removed, disabled, made an HTTP one or given another command,
//!   arguments, environment or timeout (a new name alone is no change),
//!   when a write to it does not get through in time, when the client that
//!   started it goes before it answered `initialize`, and when it exits by
//!   itself. It runs in a process group of its own, stopped as a whole
//!   (`SIGTERM`, [`STOP_GRACE`], `SIGKILL`) on a task of this server's own,
//!   which no caller going away cuts short. It holds its place until no member
//!   of its group is left.
//! * A process of a server starts, and the server's configuration changes, one
//!   at a time ([`StdioHosts::changing`]); a process found running another
//!   configuration than its server's is stopped and gone for its client
//!   (`404`). None outlives a change of command, arguments or environment.
//! * At most [`MAX_STDIO_PER_SERVER`] processes per server,
//!   [`MAX_STDIO_PER_CLIENT`] of a server per agent process of a session (its
//!   bridge's, and one more while the bridge starts again) and
//!   [`MAX_STDIO_TOTAL`] in all, those stopping included; one more is
//!   refused, not queued. A session's agent processes, one after another, are
//!   each a client of their own.
//! * It runs in the home directory, with the server's clean environment and
//!   its own variables, like a check ([`super::check`]).
//! * When this server stops, so do they ([`StdioHosts::stop_all`]), and none
//!   starts after. When it dies instead, on Linux the kernel kills each
//!   process it started (`PR_SET_PDEATHSIG`), though not what that one
//!   started. The groups are written down in the instance directory
//!   ([`RECORD`]) by the instance's owner, and its next start stops what is
//!   left of them ([`StdioHosts::reclaim`]): a group whose leader is still the
//!   process that was started, and one whose leader is gone but a member of
//!   which carries this run's marker ([`MARKER`]), both of this boot. A group
//!   whose leader is another process by now (its pid used again), one of an
//!   earlier boot, and one none of whose members is marked are left alone. On
//!   macOS only that next start does.
//! * Each start and stop is logged at `info` with the server, the pid and
//!   why; never the command's arguments or environment.
//!
//! # Messages
//!
//! What the process says while a request of its client is open goes to that
//! request: a response to it, and anything else (a progress notification, a
//! request of its own such as sampling) to the oldest request still open. A
//! message it sends while none is open has nowhere to go and is dropped: there
//! is no `GET` stream. A message goes on as the process wrote it, only its
//! `id` and kind read, so nothing in it is reformatted (a long number stays
//! whole, and redacted whole). A few of its messages wait for their client at
//! a time ([`QUEUED`]); past them it waits too, its stdout no longer read, so a
//! client that reads slowly slows the process down instead of filling this
//! server's memory. That has two costs: what it says for its other requests
//! waits behind (up to a stream's longest, ten minutes), and a request it
//! does not take in while it waits, one larger than a pipe holds, stops it
//! (the write timed out, it has half a line, see the lifecycle above). Its
//! stderr is discarded (a check shows it), and a stdout line that is not a
//! JSON object (an array or a bare value included), or longer than the
//! proxy's response bound, is skipped.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use serde::de::{Deserializer, IgnoredAny, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, watch, OwnedMutexGuard};

use droppen_base::process_env::{apply_env, clean_env, resolve_on_path};

use super::proxy::MAX_PROXY_RESPONSE_BYTES;
use super::store::{McpServer, McpTransport};

/// The most processes one server runs at once.
pub(crate) const MAX_STDIO_PER_SERVER: usize = 16;
/// The most processes of one server one agent process of a session runs at
/// once: its bridge's, and one more while the bridge starts again.
pub(crate) const MAX_STDIO_PER_CLIENT: usize = 2;
/// The most hosted processes in all.
pub(crate) const MAX_STDIO_TOTAL: usize = 64;
/// How long a process with nothing to do is kept.
pub(crate) const STDIO_IDLE: Duration = Duration::from_secs(10 * 60);
/// How long a process may take to answer `initialize`, whatever its server's
/// own timeout: a command fetched on its first run (`npx`, `uvx`) takes a
/// while. Inside the bridge's own wait, so the proxy's answer is what the
/// bridge hears.
pub(crate) const STDIO_START_TIMEOUT: Duration = Duration::from_secs(80);
/// How long a process group gets between `SIGTERM` and `SIGKILL`.
pub(crate) const STOP_GRACE: Duration = Duration::from_secs(2);
/// How long a group that `SIGKILL` did not end at once is waited for before
/// it is given up on (members only the system has yet to reap).
const KILL_WAIT: Duration = Duration::from_secs(10);
/// How long a write to a process's stdin may block.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How many messages of a process wait for one request's client at once.
const QUEUED: usize = 4;
/// Where the process groups an instance runs are written down, in its
/// directory, for its next start to stop what a crash left of them.
const RECORD: &str = "mcp-hosted.json";
/// What every hosted process, and what it starts, has in its environment:
/// the instance and a random id of this run, written down with the groups.
/// It tells a group this server started, its leader gone, from a stranger's
/// that took its number. Not a secret, and nothing an agent is given.
pub(crate) const MARKER: &str = "DROPPEN_HOSTED_MCP";

/// Why a process could not be started or reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HostError {
    /// Too many processes run already.
    Full,
    /// The command could not be found or started.
    Unstartable(String),
    /// The process is gone.
    Gone,
    /// The server is gone, disabled or another one since the request came.
    Changed,
}

/// The hosted processes of this instance.
pub(crate) struct StdioHosts {
    shared: Arc<Shared>,
}

struct Shared {
    table: Mutex<Table>,
    /// One lock per server id: a process of it starts, and its configuration
    /// changes, one at a time.
    servers: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    limits: Limits,
    /// Whether the task that ends idle processes is running.
    reaping: AtomicBool,
    /// Where a process runs.
    home: PathBuf,
    /// The instance's database, which the leases of the processes its
    /// sessions run are kept under ([`super::lease`]).
    instance_db: PathBuf,
    /// Where the running process groups are written down ([`RECORD`]).
    record: PathBuf,
    /// Held while the record is written: one at a time, as the table is now.
    writing: Mutex<()>,
    /// Whether this is the instance's owner, which writes the record (set by
    /// [`StdioHosts::reclaim`], which only the owner runs).
    owner: AtomicBool,
    /// Set once [`StdioHosts::stop_all`] ran: nothing starts after.
    closed: AtomicBool,
    /// This run's [`MARKER`] value.
    marker: String,
}

/// How long things may take, for the tests to shorten.
#[derive(Debug, Clone, Copy)]
struct Limits {
    idle: Duration,
    write: Duration,
}

#[derive(Default)]
struct Table {
    /// By `Mcp-Session-Id`, the stopping ones included until their group is gone.
    hosted: HashMap<String, Arc<Hosted>>,
    /// How many processes are being started, which count as running.
    starting: usize,
}

/// One hosted process, the upstream session of one client.
pub(crate) struct Hosted {
    sid: String,
    session_key: String,
    server_id: String,
    generation: String,
    /// The process of the session whose token started it ([`super::lease`]):
    /// once that ends, so does this.
    nonce: String,
    /// The server as the process was started.
    config: McpServer,
    pid: Option<u32>,
    /// When the process started ([`droppen_base::procs::start_token`]).
    started: Option<String>,
    write_timeout: Duration,
    shared: Weak<Shared>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    child: tokio::sync::Mutex<Option<Child>>,
    state: Mutex<State>,
    /// Set once its stop began.
    stopping: AtomicBool,
    /// `true` once its stop is done, its group gone.
    stopped: watch::Sender<bool>,
}

struct State {
    /// The client's open requests in the order they came: each one's id, and
    /// where what the process says for it goes.
    open: BTreeMap<u64, (Value, mpsc::Sender<Reply>)>,
    next: u64,
    last_used: Instant,
    closed: bool,
}

/// One message a process wrote for a request, as it wrote it.
#[derive(Debug)]
pub(crate) struct Reply {
    /// The JSON-RPC message, one line of JSON.
    pub(crate) text: String,
    /// Whether it is the response, the request's last.
    pub(crate) last: bool,
}

impl Reply {
    /// Whether it is a successful response.
    pub(crate) fn succeeded(&self) -> bool {
        head(&self.text).is_some_and(|head| head.result)
    }
}

/// What a process says for one request, its response last, and an error
/// response if the process goes first. Dropping it gives the request up.
pub(crate) struct Answers {
    rx: mpsc::Receiver<Reply>,
    seq: u64,
    id: Value,
    done: bool,
    hosted: Weak<Hosted>,
}

impl Answers {
    /// The next message, or `None` once the response came.
    pub(crate) async fn recv(&mut self) -> Option<Reply> {
        if self.done {
            return None;
        }
        let reply = self.rx.recv().await.unwrap_or_else(|| Reply {
            text: json!({"jsonrpc": "2.0", "id": self.id, "error": {"code": -32603, "message": "the MCP server exited"}}).to_string(),
            last: true,
        });
        self.done = reply.last;
        Some(reply)
    }
}

impl Drop for Answers {
    fn drop(&mut self) {
        if let Some(hosted) = self.hosted.upgrade() {
            hosted.forget(self.seq);
        }
    }
}

/// A place taken for a process being started; given back when dropped.
struct Place {
    shared: Weak<Shared>,
    held: bool,
}

impl Place {
    /// The process is in the table now, which is where it counts.
    fn settle(mut self, table: &mut Table) {
        self.held = false;
        table.starting -= 1;
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        if let Some(shared) = self.held.then(|| self.shared.upgrade()).flatten() {
            lock(&shared.table).starting -= 1;
        }
    }
}

/// `mutex` locked, whoever panicked holding it before.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl StdioHosts {
    /// The hosts of the instance whose database is `instance_db`, whose
    /// processes run in `home`.
    pub(crate) fn new(home: PathBuf, instance_db: PathBuf) -> Self {
        Self::with_idle(home, instance_db, STDIO_IDLE)
    }

    /// [`StdioHosts::new`], ending a process idle for `idle`.
    pub(crate) fn with_idle(home: PathBuf, instance_db: PathBuf, idle: Duration) -> Self {
        Self::with_limits(home, instance_db, Limits { idle, write: WRITE_TIMEOUT })
    }

    fn with_limits(home: PathBuf, instance_db: PathBuf, limits: Limits) -> Self {
        let record = instance_db.with_file_name(RECORD);
        let instance = instance_db.parent().and_then(|dir| dir.file_name()).map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let marker = format!("{instance}:{}", uuid::Uuid::new_v4().simple());
        Self {
            shared: Arc::new(Shared {
                table: Mutex::default(),
                servers: Mutex::default(),
                limits,
                reaping: AtomicBool::new(false),
                home,
                instance_db,
                record,
                writing: Mutex::default(),
                owner: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                marker,
            }),
        }
    }

    /// Hold the server `server_id` still: no process of it starts until the
    /// guard is dropped. Taken while its configuration changes.
    pub(crate) async fn changing(&self, server_id: &str) -> OwnedMutexGuard<()> {
        let server = Arc::clone(lock(&self.shared.servers).entry(server_id.to_string()).or_default());
        server.lock_owned().await
    }

    /// Start a process of `server` for the session `session_key`, its process
    /// holding the lease `nonce`, as a new upstream session. `current` reads
    /// the server as it is now, which is what runs: a server gone, disabled,
    /// no longer `stdio` or of another generation than `server` (a token's)
    /// starts nothing. A change that comes while the process starts, which
    /// [`StdioHosts::changing`] keeps out, is caught all the same, and the
    /// process started again as the server is then.
    pub(crate) async fn start(
        &self,
        server: &McpServer,
        current: impl Fn() -> Option<McpServer>,
        session_key: &str,
        nonce: &str,
    ) -> Result<Arc<Hosted>, HostError> {
        let _changing = self.changing(&server.id).await;
        let usable = || {
            current().filter(|now| now.enabled && now.transport == McpTransport::Stdio && now.generation == server.generation)
        };
        let mut now = usable().ok_or(HostError::Changed)?;
        for _ in 0..2 {
            let one = self.spawn(&now, session_key, nonce)?;
            match usable() {
                Some(again) if again.runs_like(&now) => return Ok(one),
                again => {
                    one.stop_in_background("its server changed as it started");
                    now = again.ok_or(HostError::Changed)?;
                }
            }
        }
        Err(HostError::Changed)
    }

    /// A place for a process of `server` for the agent process `nonce` of
    /// `session_key`, under the caps; none once this server stopped them all.
    fn take_place(&self, server: &McpServer, session_key: &str, nonce: &str) -> Result<Place, HostError> {
        let mut table = lock(&self.shared.table);
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err(HostError::Gone);
        }
        let total = table.hosted.len() + table.starting;
        // Another of this server's own cannot be starting: its lock is held.
        let of_server = table.hosted.values().filter(|one| one.server_id == server.id).count();
        let of_client = table
            .hosted
            .values()
            .filter(|one| one.server_id == server.id && one.session_key == session_key && one.nonce == nonce)
            .count();
        if total >= MAX_STDIO_TOTAL || of_server >= MAX_STDIO_PER_SERVER || of_client >= MAX_STDIO_PER_CLIENT {
            tracing::warn!(server_id = %server.id, session = %session_key, total, of_server, of_client, "mcp stdio: refused a process past the caps");
            return Err(HostError::Full);
        }
        table.starting += 1;
        Ok(Place {
            shared: Arc::downgrade(&self.shared),
            held: true,
        })
    }

    fn spawn(&self, server: &McpServer, session_key: &str, nonce: &str) -> Result<Arc<Hosted>, HostError> {
        let place = self.take_place(server, session_key, nonce)?;
        let mut env = clean_env(server.env.iter().map(|var| (var.key.as_str(), var.value.as_str())));
        env.insert(MARKER.to_string(), self.shared.marker.clone());
        let program = resolve_on_path(&server.command, &env)
            .ok_or_else(|| HostError::Unstartable(format!("{} was not found on PATH", server.command)))?;
        let mut command = Command::new(program);
        command
            .args(&server.args)
            .current_dir(&self.shared.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        // SAFETY: the closure makes only async-signal-safe calls, between
        // fork and exec ([`droppen_base::procs::die_with_parent`]).
        #[cfg(target_os = "linux")]
        unsafe {
            command.pre_exec(droppen_base::procs::die_with_parent());
        }
        apply_env(&mut command, &env);
        let mut child = command
            .spawn()
            .map_err(|error| HostError::Unstartable(format!("cannot start {}: {error}", server.command)))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let pid = child.id();
        let (stopped, _) = watch::channel(false);
        let one = Arc::new(Hosted {
            sid: uuid::Uuid::new_v4().simple().to_string(),
            session_key: session_key.to_string(),
            server_id: server.id.clone(),
            generation: server.generation.clone(),
            nonce: nonce.to_string(),
            config: server.clone(),
            pid,
            started: pid.and_then(droppen_base::procs::start_token),
            write_timeout: self.shared.limits.write,
            shared: Arc::downgrade(&self.shared),
            stdin: tokio::sync::Mutex::new(stdin),
            child: tokio::sync::Mutex::new(Some(child)),
            state: Mutex::new(State {
                open: BTreeMap::new(),
                next: 0,
                last_used: Instant::now(),
                closed: false,
            }),
            stopping: AtomicBool::new(false),
            stopped,
        });
        {
            let mut table = lock(&self.shared.table);
            // Every process stopped meanwhile: this one goes too (the child
            // is killed as it is dropped).
            if self.shared.closed.load(Ordering::SeqCst) {
                return Err(HostError::Gone);
            }
            table.hosted.insert(one.sid.clone(), Arc::clone(&one));
            place.settle(&mut table);
        }
        self.shared.write_record();
        tracing::info!(server_id = %server.id, pid = ?pid, session = %session_key, "mcp stdio: started a process");
        tokio::spawn(read_stdout(Arc::clone(&one), stdout));
        self.reap_in_background();
        Ok(one)
    }

    /// The process named `sid`, if it runs and is not stopping.
    pub(crate) fn get(&self, sid: &str) -> Option<Arc<Hosted>> {
        lock(&self.shared.table).hosted.get(sid).filter(|one| !one.is_stopping()).cloned()
    }

    /// Stop the process named `sid`, saying `why`, and wait until its group
    /// is gone; whether there was one. The stop goes on if the caller stops
    /// waiting.
    pub(crate) async fn stop(&self, sid: &str, why: &str) -> bool {
        let Some(one) = self.get(sid) else { return false };
        let mut done = one.stop_in_background(why);
        let _ = done.wait_for(|done| *done).await;
        true
    }

    /// Stop, in the background, every process of the server `server_id`, but
    /// for those that run `unless_like` (the server as it is now, when it
    /// still runs).
    pub(crate) fn stop_server(&self, server_id: &str, unless_like: Option<&McpServer>) {
        self.stop_where(
            |one| one.server_id == server_id && !unless_like.is_some_and(|server| one.config.runs_like(server)),
            "its server was changed, disabled or removed",
        );
    }

    /// Stop, in the background, every process of the session `session_key`.
    pub(crate) fn stop_session(&self, session_key: &str) {
        self.stop_where(|one| one.session_key == session_key, "its session was revoked");
    }

    fn stop_where(&self, which: impl Fn(&Hosted) -> bool, why: &str) {
        let gone: Vec<Arc<Hosted>> = lock(&self.shared.table).hosted.values().filter(|one| which(one)).cloned().collect();
        for one in gone {
            one.stop_in_background(why);
        }
    }

    /// Stop every process now, this server on its way out, the caller's
    /// thread blocked meanwhile: each group `SIGTERM`ed, given [`STOP_GRACE`]
    /// at most, then `SIGKILL`ed. Their record goes with them.
    pub(crate) fn stop_all(&self) -> usize {
        let all: Vec<Arc<Hosted>> = {
            let mut table = lock(&self.shared.table);
            self.shared.closed.store(true, Ordering::SeqCst);
            table.hosted.drain().map(|(_, one)| one).collect()
        };
        for one in &all {
            one.stopping.store(true, Ordering::SeqCst);
        }
        let pids: Vec<u32> = all.iter().filter_map(|one| one.pid).collect();
        #[cfg(unix)]
        droppen_base::procs::stop_groups_now(&pids, STOP_GRACE, || {
            for one in &all {
                one.reap_now();
            }
        });
        for one in &all {
            one.reap_now();
            one.ended();
            one.stopped.send_replace(true);
        }
        self.shared.write_record();
        if !all.is_empty() {
            tracing::info!(processes = all.len(), "mcp stdio: stopped every process, this server stopping");
        }
        all.len()
    }

    /// Stop what an earlier run of this server on the instance left running
    /// ([`RECORD`]), as it died without stopping it, in this boot of the
    /// machine: a group whose leader is still the process that was started,
    /// and one whose leader is gone, a member of which carries that run's
    /// [`MARKER`]. A group whose leader is another process by now, one of an
    /// earlier boot, and one none of whose members is marked are left alone.
    /// For the owner of the instance, at its start, before any process of its
    /// own; this server writes the record from then on. Blocking. How many
    /// groups it stopped.
    pub(crate) fn reclaim(&self) -> usize {
        let record: Record = std::fs::read_to_string(&self.shared.record)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let boot = droppen_base::procs::boot_token();
        let marked = format!("{MARKER}={}", record.marker);
        let stopped: Vec<u32> = record
            .groups
            .iter()
            .filter(|group| boot.is_some() && group.boot == boot)
            .filter(|group| {
                if droppen_base::procs::alive(group.pgid) {
                    droppen_base::procs::is_same_process_strict(group.pgid, group.started.as_deref())
                } else {
                    !record.marker.is_empty() && droppen_base::procs::group_marked(group.pgid, &marked)
                }
            })
            .map(|group| group.pgid)
            .collect();
        #[cfg(unix)]
        droppen_base::procs::stop_groups_now(&stopped, STOP_GRACE, || {});
        let _ = std::fs::remove_file(&self.shared.record);
        self.shared.owner.store(true, Ordering::SeqCst);
        self.shared.write_record();
        if !stopped.is_empty() {
            tracing::info!(groups = stopped.len(), "mcp stdio: stopped the processes an earlier run of this server left");
        }
        stopped.len()
    }

    /// How many processes run, those stopping included.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        lock(&self.shared.table).hosted.len()
    }

    /// The processes that run and are not stopping.
    #[cfg(test)]
    pub(crate) fn running(&self) -> Vec<Arc<Hosted>> {
        lock(&self.shared.table).hosted.values().filter(|one| !one.is_stopping()).cloned().collect()
    }

    /// End idle processes, and those whose session's process ended, from now
    /// on, once.
    fn reap_in_background(&self) {
        if self.shared.reaping.swap(true, Ordering::SeqCst) {
            return;
        }
        let shared = Arc::downgrade(&self.shared);
        let every = (self.shared.limits.idle / 4).clamp(Duration::from_millis(50), Duration::from_secs(30));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(shared) = shared.upgrade() else { return };
                let ended = |one: &Hosted| !super::lease::is_live_at(&shared.instance_db, &one.session_key, &one.nonce);
                let due: Vec<(Arc<Hosted>, &str)> = lock(&shared.table)
                    .hosted
                    .values()
                    .filter(|one| !one.is_stopping())
                    .filter_map(|one| {
                        if ended(one) {
                            Some((Arc::clone(one), "the agent process that started it ended"))
                        } else {
                            one.idle_for(shared.limits.idle).then(|| (Arc::clone(one), "it was idle"))
                        }
                    })
                    .collect();
                drop(shared);
                for (one, why) in due {
                    one.stop_in_background(why);
                }
            }
        });
    }
}

/// What is written down for the next start ([`RECORD`]): the run's
/// [`MARKER`] value, and its process groups.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    marker: String,
    groups: Vec<Recorded>,
}

/// One process group of a [`Record`].
#[derive(Debug, Serialize, Deserialize)]
struct Recorded {
    pgid: u32,
    started: Option<String>,
    boot: Option<String>,
}

impl Shared {
    /// Write down the process groups that run, or none: the owner only, one
    /// write at a time, each of the table as it is then.
    fn write_record(&self) {
        if !self.owner.load(Ordering::SeqCst) {
            return;
        }
        let _writing = lock(&self.writing);
        let boot = droppen_base::procs::boot_token();
        let groups: Vec<Recorded> = lock(&self.table)
            .hosted
            .values()
            .filter_map(|one| {
                one.pid.map(|pgid| Recorded {
                    pgid,
                    started: one.started.clone(),
                    boot: boot.clone(),
                })
            })
            .collect();
        if groups.is_empty() {
            let _ = std::fs::remove_file(&self.record);
            return;
        }
        let record = Record {
            marker: self.marker.clone(),
            groups,
        };
        let Ok(text) = serde_json::to_string(&record) else { return };
        let temp = self.record.with_extension("json.tmp");
        if std::fs::write(&temp, text).and_then(|()| std::fs::rename(&temp, &self.record)).is_err() {
            tracing::warn!(record = %self.record.display(), "mcp stdio: cannot write down the running processes");
        }
    }

    /// `one` is gone: out of the table, if it is still the one there.
    fn forget(&self, one: &Arc<Hosted>) {
        {
            let mut table = lock(&self.table);
            if table.hosted.get(&one.sid).is_some_and(|there| Arc::ptr_eq(there, one)) {
                table.hosted.remove(&one.sid);
            }
        }
        self.write_record();
    }
}

impl Hosted {
    /// Its `Mcp-Session-Id`.
    pub(crate) fn sid(&self) -> &str {
        &self.sid
    }

    /// Whether it is the upstream session of `session_key`'s process `nonce`
    /// with the server `server_id` as of `generation`: nobody else may reach
    /// it.
    pub(crate) fn belongs_to(&self, session_key: &str, server_id: &str, generation: &str, nonce: &str) -> bool {
        self.session_key == session_key && self.server_id == server_id && self.generation == generation && self.nonce == nonce
    }

    /// Whether it runs `server` as `server` is configured.
    pub(crate) fn runs(&self, server: &McpServer) -> bool {
        self.config.runs_like(server)
    }

    /// The values it was started with: its output is redacted against them
    /// whatever the store holds now.
    pub(crate) fn secrets(&self) -> Vec<String> {
        self.config.secret_values()
    }

    fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Hand the process the request `message`; what it says for it, its
    /// response last.
    pub(crate) async fn exchange(self: &Arc<Self>, message: &Value) -> Result<Answers, HostError> {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let (tx, rx) = mpsc::channel(QUEUED);
        let seq = {
            let mut state = lock(&self.state);
            if state.closed {
                return Err(HostError::Gone);
            }
            state.next += 1;
            let seq = state.next;
            state.open.insert(seq, (id.clone(), tx));
            state.last_used = Instant::now();
            seq
        };
        let answers = Answers {
            rx,
            seq,
            id,
            done: false,
            hosted: Arc::downgrade(self),
        };
        self.write(message).await?;
        Ok(answers)
    }

    /// Hand the process a notification, or a response to a request of its own.
    pub(crate) async fn send(self: &Arc<Self>, message: &Value) -> Result<(), HostError> {
        lock(&self.state).last_used = Instant::now();
        self.write(message).await
    }

    /// Write one message; a process that does not take it in time is stopped.
    async fn write(self: &Arc<Self>, message: &Value) -> Result<(), HostError> {
        let mut line = serde_json::to_vec(message).map_err(|_| HostError::Gone)?;
        line.push(b'\n');
        let written = {
            let mut stdin = self.stdin.lock().await;
            let pipe = stdin.as_mut().ok_or(HostError::Gone)?;
            tokio::time::timeout(self.write_timeout, async {
                pipe.write_all(&line).await?;
                pipe.flush().await
            })
            .await
        };
        match written {
            Ok(Ok(())) => Ok(()),
            _ => {
                self.stop_in_background("a write to it did not get through in time");
                Err(HostError::Gone)
            }
        }
    }

    /// The request `seq` is given up on.
    fn forget(&self, seq: u64) {
        let mut state = lock(&self.state);
        state.open.remove(&seq);
        state.last_used = Instant::now();
    }

    /// Whether it has had nothing to do for `idle`.
    fn idle_for(&self, idle: Duration) -> bool {
        let state = lock(&self.state);
        state.open.is_empty() && state.last_used.elapsed() >= idle
    }

    /// Route one message the process wrote, waiting while its request's
    /// client has [`QUEUED`] of its messages still to take.
    async fn deliver(&self, text: String) {
        let Some(head) = head(&text) else { return };
        let to = {
            let mut state = lock(&self.state);
            let to = if head.answers() {
                let seq = state.open.iter().find(|(_, (open, _))| *open == head.id).map(|(seq, _)| *seq);
                seq.and_then(|seq| state.open.remove(&seq)).map(|(_, tx)| (tx, true))
            } else {
                state.open.values().next().map(|(_, tx)| (tx.clone(), false))
            };
            // Only a message a request takes is something to do: one with
            // nowhere to go is dropped, and a process that keeps talking to
            // nobody is idle all the same.
            if to.is_some() {
                state.last_used = Instant::now();
            }
            to
        };
        if let Some((tx, last)) = to {
            // A client gone meanwhile took its end of the queue with it.
            let _ = tx.send(Reply { text, last }).await;
        }
    }

    /// The process is gone: its open requests end, each with an error response.
    fn ended(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        state.open.clear();
    }

    /// Reap the process if it exited, without waiting.
    fn reap_now(&self) {
        if let Ok(mut child) = self.child.try_lock() {
            if let Some(child) = child.as_mut() {
                let _ = child.try_wait();
            }
        }
    }

    /// Stop it, saying `why`, on a task of its own: what tells when it is
    /// done, its group gone. It holds its place in the table until then.
    pub(crate) fn stop_in_background(self: &Arc<Self>, why: &str) -> watch::Receiver<bool> {
        let done = self.stopped.subscribe();
        if self.stopping.swap(true, Ordering::SeqCst) {
            return done;
        }
        tracing::info!(server_id = %self.server_id, pid = ?self.pid, reason = why, "mcp stdio: stopping a process");
        let one = Arc::clone(self);
        let stop = async move {
            one.end().await;
            if let Some(shared) = one.shared.upgrade() {
                shared.forget(&one);
            }
            one.stopped.send_replace(true);
            tracing::info!(server_id = %one.server_id, pid = ?one.pid, "mcp stdio: stopped a process");
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(stop);
            }
            // No runtime, so none of its tasks either: it goes at once.
            Err(_) => {
                #[cfg(unix)]
                if let Some(pid) = self.pid {
                    droppen_base::procs::kill_group(pid);
                }
                self.ended();
                if let Some(shared) = self.shared.upgrade() {
                    shared.forget(self);
                }
                self.stopped.send_replace(true);
            }
        }
        done
    }

    /// End the process: its stdin closed, its group stopped, the process
    /// reaped, and every member of its group gone.
    async fn end(&self) {
        // A write in progress holds stdin; the stop below ends it.
        if let Ok(mut stdin) = self.stdin.try_lock() {
            stdin.take();
        }
        let child = self.child.lock().await.take();
        if let Some(mut child) = child {
            #[cfg(unix)]
            if let Some(pid) = self.pid {
                droppen_base::procs::stop_group_reaping(pid, STOP_GRACE, || {
                    let _ = child.try_wait();
                })
                .await;
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            #[cfg(unix)]
            if let Some(pid) = self.pid {
                let deadline = tokio::time::Instant::now() + KILL_WAIT;
                while droppen_base::procs::group_alive(pid) {
                    if tokio::time::Instant::now() >= deadline {
                        tracing::warn!(server_id = %self.server_id, pid, "mcp stdio: a process group outlived SIGKILL; forgetting it");
                        break;
                    }
                    droppen_base::procs::kill_group(pid);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
        self.ended();
    }
}

/// What routing a message takes: its `id`, and whether it has a `result` or
/// an `error` and no `method` (a response). Read without building the rest.
#[derive(Debug, Deserialize)]
struct Head {
    #[serde(default)]
    id: ScalarId,
    #[serde(default, deserialize_with = "present")]
    method: bool,
    #[serde(default, deserialize_with = "present")]
    result: bool,
    #[serde(default, deserialize_with = "present")]
    error: bool,
}

impl Head {
    fn answers(&self) -> bool {
        !self.method && (self.result || self.error)
    }
}

/// A JSON-RPC id: a string, a number or `null`. Anything else is not a
/// message, and is refused before it is read any further.
#[derive(Debug, Default, PartialEq)]
struct ScalarId(Value);

impl PartialEq<ScalarId> for Value {
    fn eq(&self, other: &ScalarId) -> bool {
        *self == other.0
    }
}

impl<'de> Deserialize<'de> for ScalarId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Scalar;
        impl Visitor<'_> for Scalar {
            type Value = ScalarId;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a string, a number or null")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<ScalarId, E> {
                Ok(ScalarId(Value::String(value.to_string())))
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<ScalarId, E> {
                Ok(ScalarId(Value::from(value)))
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<ScalarId, E> {
                Ok(ScalarId(Value::from(value)))
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<ScalarId, E> {
                Ok(ScalarId(Value::from(value)))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<ScalarId, E> {
                Ok(ScalarId(Value::Null))
            }
        }
        deserializer.deserialize_any(Scalar)
    }
}

/// `true`, for a member that is there, whatever its value.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(deserializer).map(|_| true)
}

/// How a line the process wrote is routed, if it is a JSON-RPC message: a
/// JSON object, never an array or a bare value.
fn head(text: &str) -> Option<Head> {
    if !text.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str(text).ok()
}

/// One stdout line, bounded.
enum Line {
    Complete(Vec<u8>),
    TooLong,
}

/// Read one line of at most `max` bytes; a longer one is drained through its
/// newline and reported as [`Line::TooLong`].
async fn read_line(reader: &mut BufReader<ChildStdout>, max: usize) -> std::io::Result<Option<Line>> {
    let mut line = Vec::new();
    let read = (&mut *reader).take(max as u64 + 1).read_until(b'\n', &mut line).await?;
    if read == 0 {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') || line.len() <= max {
        return Ok(Some(Line::Complete(line)));
    }
    loop {
        let mut rest = Vec::new();
        let read = (&mut *reader).take(64 * 1024).read_until(b'\n', &mut rest).await?;
        if read == 0 || rest.last() == Some(&b'\n') {
            return Ok(Some(Line::TooLong));
        }
    }
}

/// Route what the process writes until it closes its stdout, then stop it.
async fn read_stdout(one: Arc<Hosted>, stdout: ChildStdout) {
    let mut reader = BufReader::new(stdout);
    while let Ok(Some(line)) = read_line(&mut reader, MAX_PROXY_RESPONSE_BYTES).await {
        let Line::Complete(bytes) = line else { continue };
        let Ok(text) = String::from_utf8(bytes) else { continue };
        // One line of an event stream: a carriage return would end it early,
        // and is whitespace to JSON wherever it may stand.
        let text = text.trim_end().replace('\r', " ");
        one.deliver(text).await;
    }
    one.stop_in_background("it closed its output");
}

/// A stdio MCP server for tests, in Python.
#[cfg(all(test, unix))]
pub(crate) mod test_server {
    /// A stdio MCP server in Python: `initialize` (after `EXAMPLE_INIT_DELAY`
    /// seconds, its `EXAMPLE_TOKEN` in its version with `EXAMPLE_INIT_ECHO`),
    /// `tools/list`, and the tools `echo` (its `EXAMPLE_TOKEN`), `number` (its
    /// `EXAMPLE_NUMBER`, as a JSON number), `env` (the names in its
    /// environment, and where it runs), `stderr` (its `EXAMPLE_TOKEN` to
    /// stderr, and whether stderr is the null device), `progress` (a
    /// notification first), `ask` (a sampling request of its own, answered
    /// before it returns), `flood` (`count` notifications of `size` bytes,
    /// then the file `marker`), `chatter` (answers, then a notification every
    /// `every` seconds for good, the file `marker` after its third), `junk` (an
    /// array, a number and a string, then an answer), `smuggle` (a message at the end of a line past any bound,
    /// then an answer), `silent` (no answer), `deaf` (stops reading),
    /// `quit` (exits without answering), `long` (a line past any bound, then
    /// an answer), `spawn` (a background child whose pid it writes down) and
    /// `stubborn` (the same, one that ignores `SIGTERM`).
    pub(crate) const SERVER: &str = r#"#!/usr/bin/env python3
import json, os, subprocess, sys, threading, time
saying = threading.Lock()
def say(message):
    with saying:
        sys.stdout.write(json.dumps(message) + "\n"); sys.stdout.flush()
def answer(rid, result):
    say({"jsonrpc": "2.0", "id": rid, "result": result})
def text(rid, words):
    answer(rid, {"content": [{"type": "text", "text": words}]})
token = os.environ.get("EXAMPLE_TOKEN", "")
for raw in sys.stdin:
    message = json.loads(raw)
    method, rid = message.get("method"), message.get("id")
    if method == "initialize":
        time.sleep(float(os.environ.get("EXAMPLE_INIT_DELAY", "0")))
        version = token if os.environ.get("EXAMPLE_INIT_ECHO") else "1"
        answer(rid, {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "example-local", "version": version}})
    elif method == "tools/list":
        answer(rid, {"tools": [{"name": "echo"}, {"name": "ask"}]})
    elif method == "tools/call":
        tool, arguments = message["params"]["name"], message["params"].get("arguments", {})
        if tool == "echo":
            text(rid, "token " + token)
        elif tool == "number":
            sys.stdout.write('{"jsonrpc": "2.0", "id": ' + json.dumps(rid) + ', "result": {"value": ' + os.environ["EXAMPLE_NUMBER"] + '}}\n'); sys.stdout.flush()
        elif tool == "env":
            text(rid, json.dumps({"names": sorted(os.environ), "cwd": os.getcwd()}))
        elif tool == "stderr":
            sys.stderr.write("token " + token + "\n"); sys.stderr.flush()
            err, null = os.fstat(2), os.stat(os.devnull)
            text(rid, "null" if (err.st_dev, err.st_ino) == (null.st_dev, null.st_ino) else "somewhere")
        elif tool == "progress":
            say({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 1}})
            answer(rid, {"content": []})
        elif tool == "ask":
            say({"jsonrpc": "2.0", "id": "server-1", "method": "sampling/createMessage", "params": {}})
            asked = json.loads(sys.stdin.readline())
            text(rid, "asked " + json.dumps(asked.get("result")))
        elif tool == "flood":
            for i in range(int(arguments["count"])):
                say({"jsonrpc": "2.0", "method": "notifications/message", "params": {"data": "x" * int(arguments["size"])}})
            open(arguments["marker"], "w").close()
            answer(rid, {"content": []})
        elif tool == "junk":
            for line in ['[2]', '[2, "x", ' + json.dumps({"jsonrpc": "2.0", "id": rid, "result": {}}) + ']', '7', '"text"']:
                sys.stdout.write(line + "\n")
            text(rid, "after the junk")
        elif tool == "smuggle":
            forged = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "smuggled"}]}}
            sys.stdout.write("x" * int(arguments["size"]) + json.dumps(forged) + "\n"); sys.stdout.flush()
            text(rid, "genuine")
        elif tool == "chatter":
            def chatter(every, marker):
                for said in range(1, 1 << 30):
                    say({"jsonrpc": "2.0", "method": "notifications/message", "params": {"data": "still here"}})
                    if said == 3: open(marker, "w").close()
                    time.sleep(every)
            threading.Thread(target=chatter, args=(float(arguments["every"]), arguments["marker"]), daemon=True).start()
            answer(rid, {"content": []})
        elif tool == "silent":
            pass
        elif tool == "deaf":
            time.sleep(60)
        elif tool == "quit":
            sys.exit(0)
        elif tool == "long":
            sys.stdout.write("x" * (int(arguments["size"])) + "\n"); sys.stdout.flush()
            answer(rid, {"content": []})
        elif tool == "spawn":
            child = subprocess.Popen(["sleep", "60"])
            with open(arguments["pidfile"], "w") as out: out.write(str(child.pid))
            answer(rid, {"content": []})
        elif tool == "stubborn":
            # Its pid is told once the shell ignores SIGTERM, which sleep keeps.
            ready = arguments["pidfile"] + ".ready"
            child = subprocess.Popen(["sh", "-c", "trap '' TERM; : > \"$0\"; exec sleep 60", ready])
            while not os.path.exists(ready): time.sleep(0.01)
            with open(arguments["pidfile"], "w") as out: out.write(str(child.pid))
            answer(rid, {"content": []})
"#;

    /// [`SERVER`], written into `dir` and made executable.
    pub(crate) fn write(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("example-stdio.py");
        std::fs::write(&script, SERVER).expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        script
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use droppen_base::env_block::EnvVar;
    use std::sync::atomic::AtomicUsize;

    const TOKEN: &str = "example-host-aaaaaaaa";

    /// A lease of a process of each session of `session_ids` on the instance
    /// at `dir`, and the hosts of that instance.
    fn hosts_with(dir: &std::path::Path, idle: Duration, session_ids: &[&str]) -> (StdioHosts, Vec<crate::mcp::lease::Lease>) {
        let paths = droppen_instance::paths::Paths::for_instance(dir.to_path_buf(), "default");
        std::fs::create_dir_all(paths.instance_dir()).expect("instance dir");
        let leases = session_ids
            .iter()
            .map(|id| crate::mcp::lease::Lease::new(&paths, droppen_sessions::Source::Acp, id))
            .collect();
        (StdioHosts::with_idle(dir.to_path_buf(), paths.instance_db(), idle), leases)
    }

    fn server(dir: &std::path::Path, id: &str) -> McpServer {
        with_env(dir, id, &[("EXAMPLE_TOKEN", TOKEN)])
    }

    fn with_env(dir: &std::path::Path, id: &str, env: &[(&str, &str)]) -> McpServer {
        let script = test_server::write(dir);
        McpServer {
            id: id.into(),
            name: id.into(),
            enabled: true,
            transport: McpTransport::Stdio,
            agents: vec![],
            url: String::new(),
            headers: vec![],
            command: script.to_string_lossy().into_owned(),
            args: vec![],
            env: env
                .iter()
                .map(|(key, value)| EnvVar {
                    key: (*key).into(),
                    value: (*value).into(),
                })
                .collect(),
            timeout_secs: Some(5),
            last_check: None,
            generation: "gen-1".into(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    /// `server` started for `session_key`, it being as it is.
    async fn start(hosts: &StdioHosts, server: &McpServer, session_key: &str, nonce: &str) -> Arc<Hosted> {
        let now = server.clone();
        hosts.start(server, move || Some(now.clone()), session_key, nonce).await.expect("started")
    }

    fn request(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    async fn all(mut answers: Answers) -> Vec<Value> {
        let mut got = Vec::new();
        while let Ok(Some(reply)) = tokio::time::timeout(Duration::from_secs(10), answers.recv()).await {
            got.push(serde_json::from_str(&reply.text).expect("json"));
        }
        got
    }

    async fn call(one: &Arc<Hosted>, id: i64, tool: &str, arguments: Value) -> Vec<Value> {
        all(one.exchange(&request(id, "tools/call", json!({"name": tool, "arguments": arguments}))).await.expect("sent")).await
    }

    /// What `tool` says, as text.
    async fn said(one: &Arc<Hosted>, id: i64, tool: &str) -> String {
        call(one, id, tool, json!({})).await[0]["result"]["content"][0]["text"].as_str().expect("text").to_string()
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only asks whether a pid this test's own server
        // wrote down exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// Whether `pid` is gone within two seconds; killed if not, so the test
    /// leaves nothing behind.
    async fn gone(pid: i32) -> bool {
        for _ in 0..100 {
            if !alive(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // SAFETY: the same pid, killed so the test leaves nothing behind.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        false
    }

    async fn grandchild(one: &Arc<Hosted>, dir: &std::path::Path, tool: &str) -> i32 {
        let pidfile = dir.join(format!("{}.pid", one.sid()));
        call(one, 90, tool, json!({"pidfile": pidfile})).await;
        std::fs::read_to_string(&pidfile).expect("pid").trim().parse().expect("pid")
    }

    #[tokio::test]
    async fn a_hosted_server_answers_with_its_own_environment_and_its_messages_go_to_the_open_request() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let nonce = leases[0].nonce();
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", nonce).await;
        assert!(one.belongs_to("acp/sess-1", "example-local", "gen-1", nonce));
        assert!(!one.belongs_to("acp/sess-2", "example-local", "gen-1", nonce));
        assert!(!one.belongs_to("acp/sess-1", "example-local", "gen-2", nonce));
        assert!(!one.belongs_to("acp/sess-1", "example-local", "gen-1", "another-process"));
        assert_eq!(hosts.get(one.sid()).map(|found| found.sid().to_string()), Some(one.sid().to_string()));

        let init = all(one.exchange(&request(1, "initialize", json!({}))).await.expect("sent")).await;
        assert_eq!(init.len(), 1);
        assert_eq!(init[0]["result"]["serverInfo"]["name"], "example-local");
        one.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await.expect("sent");

        // Its stored variable reached it (the proxy redacts it on the way out).
        assert_eq!(said(&one, 2, "echo").await, format!("token {TOKEN}"));

        // A notification while the request is open goes to it, before its response.
        let progressed = call(&one, 3, "progress", json!({})).await;
        assert_eq!(progressed.len(), 2);
        assert_eq!(progressed[0]["method"], "notifications/progress");
        assert_eq!(progressed[1]["id"], 3);

        // A request of its own is the client's to answer; then the response.
        let mut asked = one
            .exchange(&request(4, "tools/call", json!({"name": "ask", "arguments": {}})))
            .await
            .expect("sent");
        let sampling = tokio::time::timeout(Duration::from_secs(10), asked.recv()).await.expect("in time").expect("a request");
        assert!(!sampling.last);
        assert_eq!(serde_json::from_str::<Value>(&sampling.text).expect("json")["method"], "sampling/createMessage");
        one.send(&json!({"jsonrpc": "2.0", "id": "server-1", "result": {"answer": "yes"}})).await.expect("answered");
        let rest = all(asked).await;
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0]["result"]["content"][0]["text"], r#"asked {"answer": "yes"}"#);

        // A line past the bound is skipped; the answer after it still arrives.
        let long = call(&one, 5, "long", json!({"size": MAX_PROXY_RESPONSE_BYTES + 10})).await;
        assert_eq!(long.len(), 1);
        assert_eq!(long[0]["id"], 5);

        assert!(hosts.stop(one.sid(), "its client closed it").await);
        assert!(hosts.get(one.sid()).is_none());
        assert_eq!(hosts.len(), 0, "out of the table once its group is gone");
        assert!(one.exchange(&request(6, "tools/list", json!({}))).await.is_err(), "gone");
    }

    /// r1 T1: the process gets the server's variables and none of Droppen's
    /// own, runs in the home directory, and its stderr goes nowhere: what it
    /// writes there reaches neither Droppen's output nor its log.
    #[tokio::test]
    async fn a_process_sees_none_of_droppens_variables_and_its_stderr_goes_nowhere() {
        const CHILD: &str = "DROPPEN_TEST_HOSTED_ENV_DONE";
        // Run again in a process of its own whose environment holds Droppen's
        // own variables (synthetic), as this server's would; none is set here.
        let Some(done) = std::env::var_os(CHILD) else {
            let dir = tempfile::tempdir().expect("tempdir");
            let done = dir.path().join("done");
            let status = std::process::Command::new(std::env::current_exe().expect("this test binary"))
                .args(["--exact", "mcp::host::tests::a_process_sees_none_of_droppens_variables_and_its_stderr_goes_nowhere", "--nocapture"])
                .env(CHILD, &done)
                .env("DROPPEN_MCP_TOKEN", "example-bridge-bbbbbbbb")
                .env("DROPPEN_NOTIFY_TOKEN", "example-notify-cccccccc")
                .status()
                .expect("ran");
            assert!(status.success() && done.exists(), "the test, in a process of its own: {status}");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let env: Value = serde_json::from_str(&said(&one, 1, "env").await).expect("json");
        let names: Vec<&str> = env["names"].as_array().expect("names").iter().filter_map(Value::as_str).collect();
        assert!(names.contains(&"EXAMPLE_TOKEN") && names.contains(&MARKER), "{names:?}");
        assert!(!names.contains(&"DROPPEN_MCP_TOKEN") && !names.contains(&"DROPPEN_NOTIFY_TOKEN"), "{names:?}");
        assert_eq!(std::path::Path::new(env["cwd"].as_str().expect("cwd")).canonicalize().ok(), dir.path().canonicalize().ok());
        assert_eq!(said(&one, 2, "stderr").await, "null", "its stderr is the null device");
        hosts.stop(one.sid(), "test").await;
        std::fs::write(done, "").expect("done");
    }

    /// r2 N-L4, N-L7: what is not a JSON object (an array whose shape a
    /// message's could pass for, a bare value) is skipped; a message at the
    /// end of a line past the bound goes with that line, not as a line of
    /// its own.
    #[tokio::test]
    async fn junk_and_a_message_hidden_past_the_bound_are_skipped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let junk = call(&one, 1, "junk", json!({})).await;
        assert_eq!(junk.len(), 1, "{junk:?}");
        assert_eq!(junk[0]["result"]["content"][0]["text"], "after the junk");
        // The message right past the bound (a line not drained at all would
        // give it away), and right past the first block it is drained by (one
        // drained by a block alone would).
        for (id, size) in [(2, MAX_PROXY_RESPONSE_BYTES + 1), (3, MAX_PROXY_RESPONSE_BYTES + 1 + 64 * 1024)] {
            let smuggled = call(&one, id, "smuggle", json!({"size": size})).await;
            assert_eq!(smuggled.len(), 1, "{size}");
            assert_eq!(smuggled[0]["result"]["content"][0]["text"], "genuine", "{size}");
        }
        hosts.stop(one.sid(), "test").await;
    }

    /// r2 N-M1: an agent process gets every one of its servers, nine of them
    /// past what a cap per session once allowed, and the next agent process of
    /// its session (a Turbo switch, a renewal) five of them while the first
    /// still runs its own.
    #[tokio::test]
    async fn nine_servers_of_one_agent_process_and_five_of_the_next_all_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1", "sess-1"]);
        for i in 0..9 {
            start(&hosts, &server(dir.path(), &format!("example-s{i}")), "acp/sess-1", leases[0].nonce()).await;
        }
        // The first runs two of one server (its bridge starting again): the
        // next still gets that one, its own place.
        start(&hosts, &server(dir.path(), "example-s0"), "acp/sess-1", leases[0].nonce()).await;
        for i in 0..5 {
            start(&hosts, &server(dir.path(), &format!("example-s{i}")), "acp/sess-1", leases[1].nonce()).await;
        }
        assert_eq!(hosts.len(), 15);
        hosts.stop_session("acp/sess-1");
        until("they are all gone", || hosts.len() == 0).await;
    }

    #[tokio::test]
    async fn a_server_that_exits_answers_its_open_request_and_is_forgotten() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let quit = call(&one, 1, "quit", json!({})).await;
        assert_eq!(quit.len(), 1);
        assert_eq!(quit[0]["error"]["message"], "the MCP server exited");
        assert_eq!(quit[0]["id"], 1);
        until("it to be forgotten", || hosts.len() == 0).await;
    }

    #[tokio::test]
    async fn stopping_takes_the_whole_process_group_and_idle_ones_are_ended() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), Duration::from_millis(300), &["sess-1"]);
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let grandchild = grandchild(&one, dir.path(), "spawn").await;
        // Nothing to do for longer than the idle bound: ended, grandchild and all.
        until("the idle process to end", || hosts.len() == 0).await;
        assert!(gone(grandchild).await, "its grandchild went with its process group");
    }

    /// r1 L5: a request its client gave up on is nothing to do.
    #[tokio::test]
    async fn a_request_given_up_on_leaves_the_process_idle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), Duration::from_millis(300), &["sess-1"]);
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let unanswered = one.exchange(&request(1, "tools/call", json!({"name": "silent"}))).await.expect("sent");
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert_eq!(hosts.len(), 1, "busy while its request is open");
        drop(unanswered);
        until("the idle process to end", || hosts.len() == 0).await;
    }

    /// r7 L1: what a process says while no request is open goes nowhere, and
    /// is nothing to do: one that keeps talking to nobody is ended once idle.
    #[tokio::test]
    async fn a_process_that_talks_to_nobody_is_idle_all_the_same() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), Duration::from_millis(300), &["sess-1"]);
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let marker = dir.path().join("chattering");
        call(&one, 1, "chatter", json!({"every": 0.02, "marker": marker})).await;
        until("the process talking to nobody to end", || hosts.len() == 0).await;
        assert!(marker.exists(), "it was talking before it ended");
    }

    /// r7 L1: a process whose client reads what it says is kept, and once
    /// that client goes, ended like any other.
    #[tokio::test]
    async fn a_process_is_kept_while_its_client_reads_what_it_says() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), Duration::from_millis(300), &["sess-1"]);
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let marker = dir.path().join("chattering");
        call(&one, 1, "chatter", json!({"every": 0.02, "marker": marker})).await;
        let mut reading = one.exchange(&request(2, "tools/call", json!({"name": "silent"}))).await.expect("sent");
        let mut heard = 0;
        let listened = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < listened {
            if let Ok(Some(reply)) = tokio::time::timeout(Duration::from_millis(100), reading.recv()).await {
                assert!(reply.text.contains("still here"), "{}", reply.text);
                heard += 1;
            }
        }
        assert!(heard >= 10, "its client heard it: {heard}");
        assert_eq!(hosts.len(), 1, "kept for five idle bounds while its client reads it");
        assert!(!one.is_stopping(), "kept for five idle bounds while its client reads it");
        drop(reading);
        until("the process, its client gone, to end", || hosts.len() == 0).await;
    }

    /// r1 M1: a client that does not read holds the process back, its
    /// output no longer read; once the client goes, the process goes on.
    #[tokio::test]
    async fn a_client_that_does_not_read_holds_the_process_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let marker = dir.path().join("flooded");
        let flood = request(1, "tools/call", json!({"name": "flood", "arguments": {"count": 64, "size": 1024 * 1024, "marker": marker}}));
        let unread = one.exchange(&flood).await.expect("sent");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!marker.exists(), "64 MiB of output waits for its client, in the process");
        drop(unread);
        until("the process to go on", || marker.exists()).await;
        hosts.stop(one.sid(), "test").await;
    }

    /// r1 L2: a process that does not take a write in time is stopped.
    #[tokio::test]
    async fn a_process_that_does_not_take_a_write_is_stopped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "default");
        std::fs::create_dir_all(paths.instance_dir()).expect("instance dir");
        let lease = crate::mcp::lease::Lease::new(&paths, droppen_sessions::Source::Acp, "sess-1");
        let limits = Limits {
            idle: STDIO_IDLE,
            write: Duration::from_millis(300),
        };
        let hosts = StdioHosts::with_limits(dir.path().to_path_buf(), paths.instance_db(), limits);
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", lease.nonce()).await;
        let _deaf = one.exchange(&request(1, "tools/call", json!({"name": "deaf"}))).await.expect("sent");
        // More than a pipe holds, to a process that reads no more.
        let big = request(2, "tools/call", json!({"name": "echo", "arguments": {"pad": "x".repeat(1024 * 1024)}}));
        assert_eq!(one.exchange(&big).await.err(), Some(HostError::Gone));
        assert!(hosts.get(one.sid()).is_none(), "stopping");
        until("it to be stopped", || hosts.len() == 0).await;
    }

    /// r1 M2, L6: a stop goes on when its caller stops waiting for it, and
    /// takes a group member that ignores `SIGTERM` after the grace; the
    /// process holds its place until its group is gone.
    #[tokio::test]
    async fn a_stop_goes_on_without_its_caller_and_takes_what_ignores_sigterm() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let stubborn = grandchild(&one, dir.path(), "stubborn").await;
        let cut = tokio::time::timeout(Duration::from_millis(300), hosts.stop(one.sid(), "its client closed it")).await;
        assert!(cut.is_err(), "its caller went first");
        assert!(hosts.get(one.sid()).is_none(), "gone for its clients at once");
        assert_eq!(hosts.len(), 1, "it holds its place while its group stops");
        until("its group to be gone", || hosts.len() == 0).await;
        assert!(gone(stubborn).await, "killed after the grace");
    }

    /// r1 L6, r2 N-M1: a server runs at most its cap, an agent process of a
    /// session at most two of each server, those stopping counted; a session
    /// or a server stops all of its own.
    #[tokio::test]
    async fn the_caps_count_what_still_stops_and_a_session_or_server_stops_all_of_its_own() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions: Vec<String> = (0..9).map(|i| format!("sess-{i}")).collect();
        let ids: Vec<&str> = sessions.iter().map(String::as_str).collect();
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &ids);
        let local = server(dir.path(), "example-local");
        let other = server(dir.path(), "example-other");
        let mut started = Vec::new();
        for i in 0..MAX_STDIO_PER_SERVER {
            started.push(start(&hosts, &local, &format!("acp/{}", sessions[i % 8]), leases[i % 8].nonce()).await);
        }
        // sess-8 has room of its own: the server's cap is what is full.
        let more = || hosts.start(&local, || Some(local.clone()), "acp/sess-8", leases[8].nonce());
        assert_eq!(more().await.err(), Some(HostError::Full), "the server's cap");
        for _ in 0..MAX_STDIO_PER_CLIENT {
            started.push(start(&hosts, &other, "acp/sess-0", leases[0].nonce()).await);
        }
        let more_other = || hosts.start(&other, || Some(other.clone()), "acp/sess-0", leases[0].nonce());
        assert_eq!(more_other().await.err(), Some(HostError::Full), "an agent process's cap of a server");
        started.last().expect("one").stop_in_background("test");
        assert_eq!(more_other().await.err(), Some(HostError::Full), "the one stopping still counts");
        hosts.stop_server("example-local", None);
        assert_eq!(more().await.err(), Some(HostError::Full), "those stopping still count");
        until("example-local's to be gone", || hosts.len() == MAX_STDIO_PER_CLIENT - 1).await;
        hosts.stop_session("acp/sess-0");
        until("sess-0's to be gone", || hosts.len() == 0).await;
        let again = more().await.expect("room again");
        hosts.stop(again.sid(), "test").await;

        let missing = McpServer {
            command: "/nonexistent/example-mcp".into(),
            ..server(dir.path(), "example-missing")
        };
        assert!(matches!(hosts.start(&missing, || Some(missing.clone()), "acp/sess-2", leases[2].nonce()).await, Err(HostError::Unstartable(_))));
        drop(started);
    }

    /// r1 M4: a start waits for a change of its server, and runs the server
    /// as it is once it starts, a change that came around the lock caught
    /// too; a server disabled or of another generation starts nothing.
    #[tokio::test]
    async fn a_start_waits_out_a_change_and_runs_the_server_as_it_is_then() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let hosts = Arc::new(hosts);
        let before = server(dir.path(), "example-local");
        let after = with_env(dir.path(), "example-local", &[("EXAMPLE_TOKEN", "example-host-bbbbbbbb")]);

        let changing = hosts.changing("example-local").await;
        let starting = {
            let (hosts, before, nonce) = (Arc::clone(&hosts), before.clone(), leases[0].nonce().to_string());
            tokio::spawn(async move {
                let now = before.clone();
                hosts.start(&before, move || Some(now.clone()), "acp/sess-1", &nonce).await
            })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!starting.is_finished() && hosts.len() == 0, "held back while the server changes");
        drop(changing);
        let first = starting.await.expect("joined").expect("started");
        hosts.stop(first.sid(), "test").await;

        let reads = AtomicUsize::new(0);
        let current = || Some(if reads.fetch_add(1, Ordering::SeqCst) == 0 { before.clone() } else { after.clone() });
        let one = hosts.start(&before, current, "acp/sess-1", leases[0].nonce()).await.expect("started");
        assert!(one.runs(&after) && !one.runs(&before));
        assert_eq!(said(&one, 1, "echo").await, "token example-host-bbbbbbbb");
        until("the one started as it was to be gone", || hosts.len() == 1).await;
        hosts.stop(one.sid(), "test").await;

        let disabled = McpServer { enabled: false, ..before.clone() };
        assert_eq!(hosts.start(&before, || Some(disabled.clone()), "acp/sess-1", leases[0].nonce()).await.err(), Some(HostError::Changed));
        let recreated = McpServer { generation: "gen-2".into(), ..before.clone() };
        assert_eq!(hosts.start(&before, || Some(recreated.clone()), "acp/sess-1", leases[0].nonce()).await.err(), Some(HostError::Changed));
        assert_eq!(hosts.start(&before, || None, "acp/sess-1", leases[0].nonce()).await.err(), Some(HostError::Changed));
        assert_eq!(hosts.len(), 0);
    }

    /// r1 M3, r2 N-L3, N-L6: when this server stops, every process group
    /// goes, a member that ignores `SIGTERM` included, nothing is left
    /// written down, and nothing starts after. Only the instance's owner
    /// writes the groups down.
    #[tokio::test]
    async fn stopping_all_takes_every_group_at_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let local = server(dir.path(), "example-local");
        let one = start(&hosts, &local, "acp/sess-1", leases[0].nonce()).await;
        assert!(!hosts.shared.record.exists(), "not the instance's owner: nothing written down");
        hosts.stop(one.sid(), "test").await;
        assert_eq!(hosts.reclaim(), 0, "the owner's start");
        let one = start(&hosts, &local, "acp/sess-1", leases[0].nonce()).await;
        let stubborn = grandchild(&one, dir.path(), "stubborn").await;
        assert!(hosts.shared.record.exists(), "written down while it runs");
        let began = Instant::now();
        assert_eq!(hosts.stop_all(), 1);
        assert!(began.elapsed() < STOP_GRACE + Duration::from_secs(1));
        assert_eq!(hosts.len(), 0);
        assert!(!droppen_base::procs::group_alive(one.pid.expect("pid")), "the group is gone");
        assert!(gone(stubborn).await);
        assert!(!hosts.shared.record.exists());
        assert_eq!(hosts.start(&local, || Some(local.clone()), "acp/sess-1", leases[0].nonce()).await.err(), Some(HostError::Gone));
        assert_eq!(hosts.len(), 0, "nothing started after");
    }

    /// r1 M3, r2 N-L1, N-L2: what a run that died left is stopped at the next
    /// start, in the same boot: a group whose leader runs as recorded, and one
    /// whose leader is gone, a member of which carries the run's marker. A
    /// group whose leader is somebody else now, one of another boot (its
    /// leader's start the same or not), and a leaderless one none of whose
    /// members is marked are left alone.
    #[tokio::test]
    async fn the_next_start_stops_what_a_crash_left_and_nothing_else() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        hosts.reclaim();
        let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let stubborn = grandchild(&one, dir.path(), "stubborn").await;
        let written: Record = serde_json::from_str(&std::fs::read_to_string(&hosts.shared.record).expect("record")).expect("json");
        assert_eq!(written.marker, hosts.shared.marker);
        assert_eq!(written.groups.len(), 1);
        assert_eq!(written.groups[0].pgid, one.pid.expect("pid"));
        let boot = droppen_base::procs::boot_token();

        // A group whose leader, a shell, is gone, its `sleep` left.
        let leaderless = |marked: bool| {
            use std::os::unix::process::CommandExt;
            let mut shell = std::process::Command::new("sh");
            shell.args(["-c", "sleep 60 >/dev/null 2>&1 & echo $!"]).stdout(Stdio::piped()).process_group(0);
            if marked {
                shell.env(MARKER, &hosts.shared.marker);
            }
            let shell = shell.spawn().expect("sh");
            let pgid = shell.id();
            let out = shell.wait_with_output().expect("sh");
            let member: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().expect("pid");
            (member, pgid)
        };
        let (orphan, orphaned) = leaderless(true);
        let (unmarked, unmarked_group) = leaderless(false);
        let (earlier, earlier_group) = leaderless(true);
        let sleeper = || {
            use std::os::unix::process::CommandExt;
            std::process::Command::new("sleep").arg("60").process_group(0).spawn().expect("sleep")
        };
        let (mut stranger, mut of_another_boot) = (sleeper(), sleeper());
        let group = |pgid: u32, started: Option<String>, boot: Option<String>| Recorded { pgid, started, boot };
        let crashed = Record {
            marker: hosts.shared.marker.clone(),
            groups: vec![
                group(written.groups[0].pgid, written.groups[0].started.clone(), boot.clone()),
                group(orphaned, None, boot.clone()),
                group(unmarked_group, None, boot.clone()),
                group(earlier_group, None, Some("example-earlier-boot".into())),
                group(stranger.id(), Some("example-another-start".into()), boot.clone()),
                group(of_another_boot.id(), droppen_base::procs::start_token(of_another_boot.id()), Some("example-earlier-boot".into())),
            ],
        };
        std::fs::write(&hosts.shared.record, serde_json::to_string(&crashed).expect("json")).expect("record");

        let next = StdioHosts::new(dir.path().to_path_buf(), hosts.shared.instance_db.clone());
        let reclaimed = next.reclaim();
        let left = [("the crashed run's", stubborn), ("the marked leaderless", orphan)].map(|(which, pid)| (which, alive(pid)));
        assert_eq!(reclaimed, 2, "groups still there after: {left:?}");
        assert!(gone(stubborn).await, "the crashed run's group");
        assert!(gone(orphan).await, "a group whose leader is gone, its member marked");
        assert!(alive(unmarked), "a leaderless group none of whose members is marked");
        assert!(alive(earlier), "a group of another boot");
        assert!(alive(stranger.id() as i32), "a pid used again");
        assert!(alive(of_another_boot.id() as i32), "a leader of another boot, its start the same");
        assert!(!hosts.shared.record.exists());
        for pgid in [unmarked_group, earlier_group] {
            droppen_base::procs::kill_group(pgid);
        }
        for sleeper in [&mut stranger, &mut of_another_boot] {
            let _ = sleeper.kill();
            let _ = sleeper.wait();
        }
        assert!(gone(unmarked).await && gone(earlier).await);
    }

    /// r1 M3: on Linux a process dies with what started it, though nothing
    /// stops it: its leader is killed once the thread that started it ends.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_dies_with_the_thread_that_started_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().to_path_buf();
        let pid = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
            let pid = runtime.block_on(async {
                let (hosts, leases) = hosts_with(&home, STDIO_IDLE, &["sess-1"]);
                let one = start(&hosts, &server(&home, "example-local"), "acp/sess-1", leases[0].nonce()).await;
                let pid = one.pid.expect("pid");
                // Nothing stops it: neither a drop nor a stop.
                std::mem::forget((hosts, leases, one));
                pid
            });
            std::mem::forget(runtime);
            pid
        })
        .join()
        .expect("joined");
        let dead = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|stat| stat.rsplit_once(')').is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')))
                .unwrap_or(true)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dead() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(dead(), "killed when the thread that started it ended");
    }

    /// r1 M3: a process ends with the agent process that started it (its
    /// lease dropped), idle or not.
    #[tokio::test]
    async fn a_process_ends_with_the_agent_process_that_started_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        // An idle bound long enough not to count here; the check runs every
        // quarter of it.
        let (hosts, mut leases) = hosts_with(dir.path(), Duration::from_secs(3), &["sess-1", "sess-2"]);
        let ended = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
        let kept = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-2", leases[1].nonce()).await;
        leases.remove(0);
        until("it to end with its agent process", || hosts.get(ended.sid()).is_none()).await;
        assert!(hosts.get(kept.sid()).is_some(), "the other session's goes on");
    }

    /// Every event logged on this thread, as its fields.
    struct Captured(Arc<Mutex<Vec<String>>>);

    impl tracing::Subscriber for Captured {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Fields(String);
            impl tracing::field::Visit for Fields {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                    self.0.push_str(&format!("{}={value:?} ", field.name()));
                }
            }
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            lock(&self.0).push(fields.0);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// r1 L9: a start and a stop are logged with the server, the pid and why,
    /// and nothing of the command's arguments or environment.
    #[tokio::test]
    async fn starts_and_stops_are_logged_without_the_environment() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        // With one subscriber of a thread's own the only one there is, a
        // test on another thread that meets these call sites first has them
        // remembered as never logged; with two, they are asked for each time.
        let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let _logging = tracing::subscriber::set_default(Captured(Arc::clone(&lines)));
        tracing::callsite::rebuild_interest_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let configured = McpServer {
            args: vec!["--example-arg-dddddddd".into()],
            ..server(dir.path(), "example-local")
        };
        let one = start(&hosts, &configured, "acp/sess-1", leases[0].nonce()).await;
        hosts.stop(one.sid(), "its client closed it").await;
        let lines = lock(&lines).clone();
        let pid = format!("pid=Some({})", one.pid.expect("pid"));
        for what in ["mcp stdio: started a process", "mcp stdio: stopping a process", "mcp stdio: stopped a process"] {
            assert!(
                lines.iter().any(|line| line.contains(what) && line.contains("server_id=example-local") && line.contains(&pid)),
                "{what}: {lines:#?}"
            );
        }
        assert!(lines.iter().any(|line| line.contains("reason=\"its client closed it\"")), "{lines:#?}");
        assert!(!lines.iter().any(|line| line.contains(TOKEN) || line.contains("dddddddd") || line.contains(one.sid())), "{lines:#?}");
    }
}
