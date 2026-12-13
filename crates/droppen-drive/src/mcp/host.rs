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
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, watch, OwnedMutexGuard};

use droppen_base::process_env::{apply_env, clean_env, resolve_on_path};

use super::store::{McpServer, McpTransport};

mod stdout;
use stdout::{head, read_stdout};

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
    /// How many messages it wrote that no request took, for the tests.
    #[cfg(test)]
    unheard: usize,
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

/// Whether `one` connects or runs exactly as `other` does.
fn runs_like(one: &McpServer, other: &McpServer) -> bool {
    one.runtime_config() == other.runtime_config()
}

/// Process-wide registry of live [`StdioHosts`] instances by `instance_db`, so
/// dropping or retiring a [`super::lease::Lease`] immediately stops any hosted
/// stdio processes bound to that lease without waiting for the background
/// reaper.
fn hosts_registry() -> &'static Mutex<HashMap<PathBuf, Vec<Weak<Shared>>>> {
    static HOSTS: OnceLock<Mutex<HashMap<PathBuf, Vec<Weak<Shared>>>>> = OnceLock::new();
    HOSTS.get_or_init(Mutex::default)
}

fn register_hosts(shared: &Arc<Shared>) {
    let mut map = lock(hosts_registry());
    let entries = map.entry(shared.instance_db.clone()).or_default();
    entries.retain(|weak| weak.strong_count() > 0);
    entries.push(Arc::downgrade(shared));
}

/// Immediately initiate stopping every hosted stdio process bound to
/// `(instance_db, session_key, nonce)` and return completion receivers for
/// each stopped process.
pub(crate) fn stop_lease(instance_db: &Path, session_key: &str, nonce: &str) -> Vec<watch::Receiver<bool>> {
    let live_hosts: Vec<Arc<Shared>> = {
        let mut map = lock(hosts_registry());
        let Some(entries) = map.get_mut(instance_db) else {
            return Vec::new();
        };
        let mut upgraded = Vec::with_capacity(entries.len());
        entries.retain(|weak| match weak.upgrade() {
            Some(shared) => {
                upgraded.push(shared);
                true
            }
            None => false,
        });
        if entries.is_empty() {
            map.remove(instance_db);
        }
        upgraded
    };
    let mut pending = Vec::new();
    for shared in live_hosts {
        pending.extend(shared.stop_where(
            |one| one.session_key == session_key && one.nonce == nonce,
            "the agent process that started it ended",
        ));
    }
    pending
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
        let shared = Arc::new(Shared {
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
        });
        register_hosts(&shared);
        Self { shared }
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
                Some(again) if runs_like(&again, &now) => return Ok(one),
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
                #[cfg(test)]
                unheard: 0,
            }),
            stopping: AtomicBool::new(false),
            stopped,
        });
        let lease_ended = {
            let mut table = lock(&self.shared.table);
            // Every process stopped meanwhile: this one goes too (the child
            // is killed as it is dropped).
            if self.shared.closed.load(Ordering::SeqCst) {
                return Err(HostError::Gone);
            }
            // If the lease ended while the child was spawning, never insert it
            // into `table.hosted`; stop its process group immediately instead.
            if !super::lease::is_live_at(&self.shared.instance_db, session_key, nonce) {
                true
            } else {
                table.hosted.insert(one.sid.clone(), Arc::clone(&one));
                place.settle(&mut table);
                false
            }
        };
        if lease_ended {
            one.stop_in_background("the agent process that started it ended");
            return Err(HostError::Gone);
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
            |one| one.server_id == server_id && !unless_like.is_some_and(|server| runs_like(&one.config, server)),
            "its server was changed, disabled or removed",
        );
    }

    /// Stop, in the background, every process of the session `session_key`.
    pub(crate) fn stop_session(&self, session_key: &str) {
        self.stop_where(|one| one.session_key == session_key, "its session was revoked");
    }

    fn stop_where(&self, which: impl Fn(&Hosted) -> bool, why: &str) {
        let _ = self.shared.stop_where(which, why);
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

impl Drop for StdioHosts {
    fn drop(&mut self) {
        let mut map = lock(hosts_registry());
        if let Some(entries) = map.get_mut(&self.shared.instance_db) {
            entries.retain(|weak| weak.upgrade().is_some_and(|s| !Arc::ptr_eq(&s, &self.shared)));
            if entries.is_empty() {
                map.remove(&self.shared.instance_db);
            }
        }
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
    fn stop_where(&self, which: impl Fn(&Hosted) -> bool, why: &str) -> Vec<watch::Receiver<bool>> {
        let gone: Vec<Arc<Hosted>> = lock(&self.table).hosted.values().filter(|one| which(one)).cloned().collect();
        gone.into_iter().map(|one| one.stop_in_background(why)).collect()
    }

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
        runs_like(&self.config, server)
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
            #[cfg(test)]
            {
                state.unheard += usize::from(to.is_none());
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

#[cfg(all(test, unix))]
pub(crate) mod test_support;
#[cfg(all(test, unix))]
mod tests;
