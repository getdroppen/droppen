use super::*;
use crate::mcp::proxy::MAX_PROXY_RESPONSE_BYTES;
use droppen_base::env_block::EnvVar;
use serde_json::json;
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
    let script = test_support::write(dir);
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
    let cases = [
        (
            json!(1),
            "silent",
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"the MCP server exited"}}"#,
        ),
        (
            json!("req-\"中文\""),
            "silent",
            r#"{"jsonrpc":"2.0","id":"req-\"中文\"","error":{"code":-32603,"message":"the MCP server exited"}}"#,
        ),
        (
            Value::Null,
            "quit",
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"the MCP server exited"}}"#,
        ),
    ];
    let mut open = Vec::with_capacity(cases.len());
    for (id, tool, expected) in cases {
        let req = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": {}}});
        open.push((one.exchange(&req).await.expect("sent"), expected));
    }
    for (mut answers, expected) in open {
        let reply = tokio::time::timeout(Duration::from_secs(10), answers.recv())
            .await
            .expect("in time")
            .expect("exit error");
        assert!(reply.last);
        assert_eq!(reply.text, expected);
        assert!(answers.recv().await.is_none());
    }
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
/// Its first three come in the write of its answer, so they are read right
/// behind it, long before it can be idle, however late the rest come. It
/// ends no sooner than the idle bound after what it last had to do: idle,
/// not cut off. `unheard` tells the idle clock apart from one message.
#[tokio::test]
async fn a_process_that_talks_to_nobody_is_idle_all_the_same() {
    let idle = Duration::from_millis(300);
    let dir = tempfile::tempdir().expect("tempdir");
    let (hosts, leases) = hosts_with(dir.path(), idle, &["sess-1"]);
    let one = start(&hosts, &server(dir.path(), "example-local"), "acp/sess-1", leases[0].nonce()).await;
    let answered = call(&one, 1, "chatter", json!({"every": 0.02})).await;
    assert_eq!(answered.len(), 1, "{answered:?}");
    let busy = lock(&one.state).last_used;
    until("the process talking to nobody to end", || hosts.len() == 0).await;
    assert!(busy.elapsed() >= idle, "ended idle, not before: {:?}", busy.elapsed());
    assert!(lock(&one.state).unheard >= 3, "it was talking to nobody before it ended");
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

mod lease_reclaim;
mod unheard;
