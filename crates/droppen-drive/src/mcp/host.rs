//! Extra MCP servers that run a local command (`stdio`), hosted by this server
//! for the loopback proxy ([`super::proxy`]).
//!
//! An agent reaches such a server exactly as it reaches an HTTP one: through
//! `droppen mcp-bridge` and `/api/mcp-proxy/{id}`. The proxy starts the command
//! here, as a process of this server's own, with the server's stored
//! environment, so the credentials in it stay in this server's process tree:
//! never in the agent's environment, its `session/new`, or a command line.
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
//!   do for [`STDIO_IDLE`], when its session is revoked or the session's agent
//!   process that started it ends (found at the next idle check), when the server is
//!   removed, disabled or given another command, arguments or environment, and
//!   when it exits by itself. It runs in a process group of its own, stopped
//!   as a whole ([`droppen_base::procs::stop_group`]).
//! * At most [`MAX_STDIO_PER_SERVER`] processes per server and
//!   [`MAX_STDIO_TOTAL`] in all; one more is refused, not queued.
//! * It runs in the home directory, with the server's clean environment and
//!   its own variables, like a check ([`super::check`]).
//!
//! # Messages
//!
//! What the process says while a request of its client is open goes to that
//! request: a response to it, and anything else (a progress notification, a
//! request of its own such as sampling) to the oldest request still open. A
//! message it sends while none is open has nowhere to go and is dropped: there
//! is no `GET` stream. Its stderr is discarded (a check shows it), and a stdout
//! line that is not JSON, or longer than the proxy's response bound, is
//! skipped.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

use droppen_base::process_env::{apply_env, clean_env, resolve_on_path};

use super::proxy::MAX_PROXY_RESPONSE_BYTES;
use super::store::McpServer;

/// The most processes one server runs at once.
pub(crate) const MAX_STDIO_PER_SERVER: usize = 16;
/// The most hosted processes in all.
pub(crate) const MAX_STDIO_TOTAL: usize = 64;
/// How long a process with nothing to do is kept.
pub(crate) const STDIO_IDLE: Duration = Duration::from_secs(10 * 60);
/// How long a process group gets between `SIGTERM` and `SIGKILL`.
const STOP_GRACE: Duration = Duration::from_secs(2);
/// How long a write to a process's stdin may block.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a process could not be started or reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HostError {
    /// Too many processes run already.
    Full,
    /// The command could not be found or started.
    Unstartable(String),
    /// The process is gone.
    Gone,
}

/// The hosted processes of this instance.
pub(crate) struct StdioHosts {
    shared: Arc<Shared>,
}

struct Shared {
    /// By `Mcp-Session-Id`.
    hosted: Mutex<HashMap<String, Arc<Hosted>>>,
    idle: Duration,
    /// Whether the task that ends idle processes is running.
    reaping: AtomicBool,
    /// Where a process runs.
    home: PathBuf,
    /// The instance's database, which the leases of the processes its
    /// sessions run are kept under ([`super::lease`]).
    instance_db: PathBuf,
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
    pid: Option<u32>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    child: tokio::sync::Mutex<Option<Child>>,
    state: Mutex<State>,
}

struct State {
    /// The client's open requests in the order they came: each one's id, and
    /// where what the process says for it goes.
    open: BTreeMap<u64, (Value, mpsc::UnboundedSender<Value>)>,
    next: u64,
    last_used: Instant,
    closed: bool,
}

impl StdioHosts {
    /// The hosts of the instance whose database is `instance_db`, whose
    /// processes run in `home`.
    pub(crate) fn new(home: PathBuf, instance_db: PathBuf) -> Self {
        Self::with_idle(home, instance_db, STDIO_IDLE)
    }

    /// [`StdioHosts::new`], ending a process idle for `idle`.
    pub(crate) fn with_idle(home: PathBuf, instance_db: PathBuf, idle: Duration) -> Self {
        Self {
            shared: Arc::new(Shared {
                hosted: Mutex::new(HashMap::new()),
                idle,
                reaping: AtomicBool::new(false),
                home,
                instance_db,
            }),
        }
    }

    /// Start `server`'s command for the session `session_key`, its process
    /// holding the lease `nonce`, as a new upstream session.
    pub(crate) fn start(&self, server: &McpServer, session_key: &str, nonce: &str) -> Result<Arc<Hosted>, HostError> {
        let mut hosted = self.shared.hosted.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if hosted.len() >= MAX_STDIO_TOTAL || hosted.values().filter(|one| one.server_id == server.id).count() >= MAX_STDIO_PER_SERVER {
            return Err(HostError::Full);
        }
        let env = clean_env(server.env.iter().map(|var| (var.key.as_str(), var.value.as_str())));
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
        apply_env(&mut command, &env);
        let mut child = command
            .spawn()
            .map_err(|error| HostError::Unstartable(format!("cannot start {}: {error}", server.command)))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let one = Arc::new(Hosted {
            sid: uuid::Uuid::new_v4().simple().to_string(),
            session_key: session_key.to_string(),
            server_id: server.id.clone(),
            generation: server.generation.clone(),
            nonce: nonce.to_string(),
            pid: child.id(),
            stdin: tokio::sync::Mutex::new(stdin),
            child: tokio::sync::Mutex::new(Some(child)),
            state: Mutex::new(State {
                open: BTreeMap::new(),
                next: 0,
                last_used: Instant::now(),
                closed: false,
            }),
        });
        hosted.insert(one.sid.clone(), Arc::clone(&one));
        drop(hosted);
        tokio::spawn(read_stdout(Arc::downgrade(&self.shared), Arc::clone(&one), stdout));
        self.reap_in_background();
        Ok(one)
    }

    /// The process named `sid`, if it still runs.
    pub(crate) fn get(&self, sid: &str) -> Option<Arc<Hosted>> {
        self.shared.hosted.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(sid).cloned()
    }

    /// Stop the process named `sid`; whether there was one.
    pub(crate) async fn stop(&self, sid: &str) -> bool {
        let one = self.shared.hosted.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(sid);
        match one {
            Some(one) => {
                one.stop().await;
                true
            }
            None => false,
        }
    }

    /// Stop, in the background, every process of the server `server_id`.
    pub(crate) fn stop_server(&self, server_id: &str) {
        self.stop_where(|one| one.server_id == server_id);
    }

    /// Stop, in the background, every process of the session `session_key`.
    pub(crate) fn stop_session(&self, session_key: &str) {
        self.stop_where(|one| one.session_key == session_key);
    }

    fn stop_where(&self, which: impl Fn(&Hosted) -> bool) {
        let gone: Vec<Arc<Hosted>> = {
            let mut hosted = self.shared.hosted.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let sids: Vec<String> = hosted.values().filter(|one| which(one)).map(|one| one.sid.clone()).collect();
            sids.iter().filter_map(|sid| hosted.remove(sid)).collect()
        };
        // Without a runtime nothing was ever started.
        if gone.is_empty() {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                for one in gone {
                    one.stop().await;
                }
            });
        }
    }

    /// How many processes run.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.shared.hosted.lock().unwrap().len()
    }

    /// End idle processes, and those whose session's process ended, from now
    /// on, once.
    fn reap_in_background(&self) {
        if self.shared.reaping.swap(true, Ordering::SeqCst) {
            return;
        }
        let shared = Arc::downgrade(&self.shared);
        let every = (self.shared.idle / 4).clamp(Duration::from_millis(50), Duration::from_secs(30));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(shared) = shared.upgrade() else { return };
                let idle: Vec<Arc<Hosted>> = {
                    let mut hosted = shared.hosted.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    let ended = |one: &Hosted| !super::lease::is_live_at(&shared.instance_db, &one.session_key, &one.nonce);
                    let sids: Vec<String> = hosted
                        .values()
                        .filter(|one| one.idle_for(shared.idle) || ended(one))
                        .map(|one| one.sid.clone())
                        .collect();
                    sids.iter().filter_map(|sid| hosted.remove(sid)).collect()
                };
                drop(shared);
                for one in idle {
                    one.stop().await;
                }
            }
        });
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

    /// Hand the process the request `message`; what it says for it, its
    /// response last. The stream also ends, with an error response, if the
    /// process goes.
    pub(crate) async fn exchange(&self, message: &Value) -> Result<mpsc::UnboundedReceiver<Value>, HostError> {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let (tx, rx) = mpsc::unbounded_channel();
        let seq = {
            let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.closed {
                return Err(HostError::Gone);
            }
            state.next += 1;
            let seq = state.next;
            state.open.insert(seq, (id, tx));
            state.last_used = Instant::now();
            seq
        };
        if let Err(error) = self.write(message).await {
            self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).open.remove(&seq);
            return Err(error);
        }
        Ok(rx)
    }

    /// Stop waiting for the answer to the request `id`.
    pub(crate) fn abandon(&self, id: &Value) {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.open.retain(|_, (open, _)| open != id);
        state.last_used = Instant::now();
    }

    /// Hand the process a notification, or a response to a request of its own.
    pub(crate) async fn send(&self, message: &Value) -> Result<(), HostError> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).last_used = Instant::now();
        self.write(message).await
    }

    async fn write(&self, message: &Value) -> Result<(), HostError> {
        let mut line = serde_json::to_vec(message).map_err(|_| HostError::Gone)?;
        line.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        let pipe = stdin.as_mut().ok_or(HostError::Gone)?;
        match tokio::time::timeout(WRITE_TIMEOUT, async {
            pipe.write_all(&line).await?;
            pipe.flush().await
        })
        .await
        {
            Ok(Ok(())) => Ok(()),
            _ => Err(HostError::Gone),
        }
    }

    /// Whether it has had nothing to do for `idle`.
    fn idle_for(&self, idle: Duration) -> bool {
        let state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.open.is_empty() && state.last_used.elapsed() >= idle
    }

    /// Route one message the process wrote.
    fn deliver(&self, message: Value) {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.last_used = Instant::now();
        let answers = message.get("method").is_none() && (message.get("result").is_some() || message.get("error").is_some());
        if answers {
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            let seq = state.open.iter().find(|(_, (open, _))| *open == id).map(|(seq, _)| *seq);
            // Its sender goes with it, which ends the request's stream.
            if let Some((_, tx)) = seq.and_then(|seq| state.open.remove(&seq)) {
                let _ = tx.send(message);
            }
            return;
        }
        if let Some((_, (_, tx))) = state.open.iter().next() {
            let _ = tx.send(message);
        }
    }

    /// The process is gone: every open request is answered with an error.
    fn ended(&self) {
        let open = {
            let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.closed = true;
            std::mem::take(&mut state.open)
        };
        for (_, (id, tx)) in open {
            let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": "the MCP server exited"}}));
        }
    }

    /// End it: its stdin closed, its process group stopped, the process reaped.
    pub(crate) async fn stop(&self) {
        self.stdin.lock().await.take();
        let child = self.child.lock().await.take();
        if let Some(mut child) = child {
            // A process that already exited is reaped first: unreaped, it
            // would count as its group still running.
            let _ = child.try_wait();
            #[cfg(unix)]
            if let Some(pid) = self.pid {
                droppen_base::procs::stop_group(pid, STOP_GRACE).await;
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        self.ended();
    }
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

/// Route what the process writes until it closes its stdout, then forget and
/// stop it.
async fn read_stdout(shared: Weak<Shared>, one: Arc<Hosted>, stdout: ChildStdout) {
    let mut reader = BufReader::new(stdout);
    while let Ok(Some(line)) = read_line(&mut reader, MAX_PROXY_RESPONSE_BYTES).await {
        if let Line::Complete(bytes) = line {
            if let Ok(message) = serde_json::from_slice::<Value>(&bytes) {
                one.deliver(message);
            }
        }
    }
    if let Some(shared) = shared.upgrade() {
        shared.hosted.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&one.sid);
    }
    one.stop().await;
}


/// A stdio MCP server for tests, in Python.
#[cfg(all(test, unix))]
pub(crate) mod test_server {
    /// A stdio MCP server in Python: `initialize`, `tools/list`, and the tools
    /// `echo` (its `EXAMPLE_TOKEN`), `progress` (a notification first), `ask`
    /// (a sampling request of its own, answered before it returns), `quit`
    /// (exits without answering), `long` (a line past any bound, then an
    /// answer) and `spawn` (a background child whose pid it writes down).
    pub(crate) const SERVER: &str = r#"#!/usr/bin/env python3
import json, os, subprocess, sys
def say(message):
    sys.stdout.write(json.dumps(message) + "\n"); sys.stdout.flush()
for raw in sys.stdin:
    message = json.loads(raw)
    method, rid = message.get("method"), message.get("id")
    if method == "initialize":
        say({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "example-local"}}})
    elif method == "tools/list":
        say({"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "echo"}, {"name": "ask"}]}})
    elif method == "tools/call":
        tool = message["params"]["name"]
        if tool == "echo":
            say({"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "token " + os.environ.get("EXAMPLE_TOKEN", "")}]}})
        elif tool == "progress":
            say({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 1}})
            say({"jsonrpc": "2.0", "id": rid, "result": {"content": []}})
        elif tool == "ask":
            say({"jsonrpc": "2.0", "id": "server-1", "method": "sampling/createMessage", "params": {}})
            answer = json.loads(sys.stdin.readline())
            say({"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "asked " + json.dumps(answer.get("result"))}]}})
        elif tool == "quit":
            sys.exit(0)
        elif tool == "long":
            sys.stdout.write("x" * (int(message["params"]["arguments"]["size"])) + "\n"); sys.stdout.flush()
            say({"jsonrpc": "2.0", "id": rid, "result": {"content": []}})
        elif tool == "spawn":
            child = subprocess.Popen(["sleep", "60"])
            with open(message["params"]["arguments"]["pidfile"], "w") as out: out.write(str(child.pid))
            say({"jsonrpc": "2.0", "id": rid, "result": {"content": []}})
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
    use crate::mcp::store::McpTransport;
    use droppen_base::env_block::EnvVar;

    /// A lease of a process of session `session_id` on the instance at `dir`,
    /// and the hosts of that instance.
    fn hosts_with(dir: &std::path::Path, idle: Duration, session_ids: &[&str]) -> (StdioHosts, Vec<crate::mcp::lease::Lease>) {
        let paths = droppen_instance::paths::Paths::for_instance(dir.to_path_buf(), "default");
        let leases = session_ids
            .iter()
            .map(|id| crate::mcp::lease::Lease::new(&paths, droppen_sessions::Source::Acp, id))
            .collect();
        (StdioHosts::with_idle(dir.to_path_buf(), paths.instance_db(), idle), leases)
    }

    fn server(dir: &std::path::Path, id: &str) -> McpServer {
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
            env: vec![EnvVar {
                key: "EXAMPLE_TOKEN".into(),
                value: "example-host-aaaaaaaa".into(),
            }],
            timeout_secs: Some(5),
            last_check: None,
            generation: "gen-1".into(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn request(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    async fn all(mut rx: mpsc::UnboundedReceiver<Value>) -> Vec<Value> {
        let mut got = Vec::new();
        while let Ok(Some(message)) = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await {
            got.push(message);
        }
        got
    }

    async fn call(one: &Hosted, id: i64, tool: &str, arguments: Value) -> Vec<Value> {
        all(one.exchange(&request(id, "tools/call", json!({"name": tool, "arguments": arguments}))).await.expect("sent")).await
    }

    #[tokio::test]
    async fn a_hosted_server_answers_with_its_own_environment_and_its_messages_go_to_the_open_request() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let nonce = leases[0].nonce();
        let one = hosts.start(&server(dir.path(), "example-local"), "acp/sess-1", nonce).expect("started");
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
        let echoed = call(&one, 2, "echo", json!({})).await;
        assert_eq!(echoed[0]["result"]["content"][0]["text"], "token example-host-aaaaaaaa");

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
        assert_eq!(sampling["method"], "sampling/createMessage");
        one.send(&json!({"jsonrpc": "2.0", "id": "server-1", "result": {"answer": "yes"}})).await.expect("answered");
        let rest = all(asked).await;
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0]["result"]["content"][0]["text"], r#"asked {"answer": "yes"}"#);

        // A line past the bound is skipped; the answer after it still arrives.
        let long = call(&one, 5, "long", json!({"size": MAX_PROXY_RESPONSE_BYTES + 10})).await;
        assert_eq!(long.len(), 1);
        assert_eq!(long[0]["id"], 5);

        assert!(hosts.stop(one.sid()).await);
        assert!(hosts.get(one.sid()).is_none());
        assert!(one.exchange(&request(6, "tools/list", json!({}))).await.is_err(), "gone");
    }

    #[tokio::test]
    async fn a_server_that_exits_answers_its_open_request_and_is_forgotten() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-1"]);
        let one = hosts.start(&server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).expect("started");
        let quit = call(&one, 1, "quit", json!({})).await;
        assert_eq!(quit.len(), 1);
        assert_eq!(quit[0]["error"]["message"], "the MCP server exited");
        let deadline = Instant::now() + Duration::from_secs(10);
        while hosts.get(one.sid()).is_some() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(hosts.get(one.sid()).is_none(), "forgotten once it exits");
    }

    #[tokio::test]
    async fn stopping_takes_the_whole_process_group_and_idle_ones_are_ended() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), Duration::from_millis(300), &["sess-1"]);
        let one = hosts.start(&server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).expect("started");
        let pidfile = dir.path().join("grandchild.pid");
        call(&one, 1, "spawn", json!({"pidfile": pidfile})).await;
        let grandchild: i32 = std::fs::read_to_string(&pidfile).expect("pid").trim().parse().expect("pid");

        // Nothing to do for longer than the idle bound: ended, grandchild and all.
        let deadline = Instant::now() + Duration::from_secs(10);
        while hosts.len() > 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(hosts.len(), 0, "the idle process is ended");
        let mut alive = true;
        for _ in 0..100 {
            // SAFETY: signal 0 only asks whether the pid this test's own server wrote down exists.
            if unsafe { libc::kill(grandchild, 0) } != 0 {
                alive = false;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if alive {
            // SAFETY: the same pid, killed so the test leaves nothing behind.
            unsafe { libc::kill(grandchild, libc::SIGKILL) };
        }
        assert!(!alive, "its grandchild went with its process group");
    }

    #[tokio::test]
    async fn a_server_runs_at_most_its_cap_and_a_session_or_server_stops_all_of_its_own() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (hosts, leases) = hosts_with(dir.path(), STDIO_IDLE, &["sess-0", "sess-1"]);
        let local = server(dir.path(), "example-local");
        let started: Vec<Arc<Hosted>> = (0..MAX_STDIO_PER_SERVER)
            .map(|i| hosts.start(&local, &format!("acp/sess-{}", i % 2), leases[i % 2].nonce()).expect("under the cap"))
            .collect();
        assert_eq!(hosts.start(&local, "acp/sess-0", leases[0].nonce()).err(), Some(HostError::Full));
        let other = hosts.start(&server(dir.path(), "example-other"), "acp/sess-0", leases[0].nonce()).expect("another server's own cap");

        hosts.stop_session("acp/sess-1");
        assert_eq!(hosts.len(), MAX_STDIO_PER_SERVER / 2 + 1, "sess-1's are gone at once from the table");
        hosts.stop_server("example-local");
        assert_eq!(hosts.len(), 1);
        assert!(hosts.get(other.sid()).is_some());
        drop(started);

        let missing = McpServer {
            command: "/nonexistent/example-mcp".into(),
            ..server(dir.path(), "example-missing")
        };
        assert!(matches!(hosts.start(&missing, "acp/sess-0", leases[0].nonce()), Err(HostError::Unstartable(_))));
    }

    /// r1 M3: a process started for a session's agent process ends once that
    /// process does (its lease dropped), idle or not.
    #[tokio::test]
    async fn a_process_ends_with_the_agent_process_that_started_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        // An idle bound long enough not to count here; the check runs every
        // quarter of it.
        let (hosts, mut leases) = hosts_with(dir.path(), Duration::from_secs(3), &["sess-1", "sess-2"]);
        let ended = hosts.start(&server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).expect("started");
        let kept = hosts.start(&server(dir.path(), "example-local"), "acp/sess-2", leases[1].nonce()).expect("started");
        leases.remove(0);
        let deadline = Instant::now() + Duration::from_secs(10);
        while hosts.get(ended.sid()).is_some() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(hosts.get(ended.sid()).is_none(), "ended with its agent process");
        assert!(hosts.get(kept.sid()).is_some(), "the other session's goes on");
    }
}
