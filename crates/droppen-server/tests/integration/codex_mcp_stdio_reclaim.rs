//! Integration test verifying that temporary Codex `starting-<shim>` hosted
//! stdio MCP processes are reclaimed immediately upon thread lease rebind and
//! mid-startup exit, rather than waiting up to 30 s for the background reaper
//! and tripping `MAX_STDIO_PER_SERVER` (16) when 10 Codex sessions launch in
//! quick succession.

use crate::mcp_stub::install_stub_stdio_mcp;
use crate::support::common;

use std::collections::{HashMap, HashSet};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn pick_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local_addr").port()
}

/// Kill the server process group and any remaining resident shims on drop.
struct ServerGuard {
    child: Child,
    home: PathBuf,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        common::kill_journal_runs(&self.home, droppen_instance::instance::DEFAULT_INSTANCE);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Write a fake `codex` CLI that mirrors real Codex App Server's MCP lifecycle:
/// 1. Before answering `thread/start`, launches the configured
///    `droppen-server mcp-bridge` for `syn-stdio` using the initial
///    `codex-<shim>.json` (`starting-<shim>` token) and runs `initialize` +
///    `tools/list` so the server spawns a hosted `syn-stdio` process under
///    `codex/starting-<shim>`.
/// 2. If `fail-before-thread-start.flag` exists in `cwd`, exits 1 immediately
///    to verify mid-startup cleanup.
/// 3. Otherwise replies to `thread/start` (triggering `rebind_codex_mcp`), then
///    on `turn/start` invokes `stdio_ping` through the SAME bridge (which
///    reloads `codex-<shim>.json` on `401` and starts the formal `thread_id`
///    hosted `syn-stdio` process), records the response in `tool-result.json`,
///    and stays alive.
fn install_rebind_fake_codex(dir: &Path) -> PathBuf {
    let bin_dir = dir.join("fake-codex-bin");
    std::fs::create_dir_all(&bin_dir).expect("fake-codex-bin");
    let script = bin_dir.join("codex");
    let body = r#"#!/usr/bin/env python3
import json, os, re, subprocess, sys, uuid

cwd = os.getcwd()
bridge_cmd = None
bridge_args = []
bridge_env = {}

for a in sys.argv[1:]:
    if a.startswith("mcp_servers.syn-stdio={"):
        m_cmd = re.search(r'command="([^"]+)"', a)
        m_cfg = re.search(r'DROPPEN_MCP_CONFIG="([^"]+)"', a)
        m_srv = re.search(r'DROPPEN_MCP_SERVER="([^"]+)"', a)
        if m_cmd and m_cfg and m_srv:
            bridge_cmd = m_cmd.group(1)
            bridge_args = ["mcp-bridge"]
            bridge_env = {
                "DROPPEN_MCP_CONFIG": m_cfg.group(1),
                "DROPPEN_MCP_SERVER": m_srv.group(1),
            }

bridge = None
def start_bridge():
    global bridge
    if bridge is not None or not bridge_cmd:
        return
    bridge = subprocess.Popen(
        [bridge_cmd] + bridge_args,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=bridge_env,
    )

def bridge_rpc(payload, expect_reply=True):
    assert bridge is not None and bridge.stdin is not None and bridge.stdout is not None
    bridge.stdin.write(json.dumps(payload) + "\n")
    bridge.stdin.flush()
    if not expect_reply:
        return None
    line = bridge.stdout.readline()
    return json.loads(line) if line else None

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

# The test polls for these files and parses them the moment they appear, so
# each is written whole under another name first: opened in place, it would
# exist empty until the dump was written.
def write_json(name, obj):
    tmp = os.path.join(cwd, name + ".tmp")
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(obj, fh)
    os.replace(tmp, os.path.join(cwd, name))

thread_id = str(uuid.uuid4())
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    rid = msg.get("id")
    if method == "initialize":
        # Mirror real Codex: initialize MCP stdio bridges under `starting-*` before thread/start.
        start_bridge()
        if bridge is not None:
            init_resp = bridge_rpc({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": "fake-codex", "version": "0.1"},
                },
            })
            bridge_rpc({"jsonrpc": "2.0", "method": "notifications/initialized"}, expect_reply=False)
            list_resp = bridge_rpc({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
            write_json("starting-init.json", {"init": init_resp, "list": list_resp})
        emit({"id": rid, "result": {"userAgent": "fake-codex"}})
    elif method == "thread/start":
        if os.path.exists(os.path.join(cwd, "fail-before-thread-start.flag")):
            sys.stderr.write("simulated crash before thread/start reply\n")
            sys.stderr.flush()
            sys.exit(1)
        emit({"id": rid, "result": {"thread": {"id": thread_id}}})
    elif method == "turn/start":
        turn_id = "turn-1"
        emit({"id": rid, "result": {"turn": {"id": turn_id, "items": [], "status": "inProgress"}}})
        call_resp = None
        if bridge is not None:
            call_resp = bridge_rpc({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "stdio_ping", "arguments": {}},
            })
        write_json("tool-result.json", {"thread_id": thread_id, "call": call_resp})
        emit({
            "method": "turn/completed",
            "params": {
                "threadId": thread_id,
                "turn": {"id": turn_id, "items": [], "status": "completed"},
            },
        })
    elif rid is not None:
        emit({"id": rid, "result": {}})
"#;
    std::fs::write(&script, body).expect("write fake codex");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod fake codex");
    bin_dir
}

/// Strip ANSI SGR escape sequences so log-line parsing works regardless of
/// tracing color configuration.
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Extract `(pid, session)` for every `mcp stdio: started a process` line and
/// every stopped `pid` from `mcp stdio: stopped a process` lines in `log_text`.
fn parse_stdio_lifecycle(log_text: &str) -> (Vec<(String, String)>, HashSet<String>) {
    let clean = strip_ansi(log_text);
    let mut started = Vec::new();
    let mut stopped = HashSet::new();
    for line in clean.lines() {
        if line.contains("mcp stdio: started a process") && line.contains("server_id=syn-stdio") {
            let pid = line
                .split("pid=Some(")
                .nth(1)
                .and_then(|rest| rest.split(')').next())
                .unwrap_or_default()
                .to_string();
            let session = line
                .split("session=")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or_default()
                .to_string();
            if !pid.is_empty() && !session.is_empty() {
                started.push((pid, session));
            }
        } else if line.contains("mcp stdio: stopped a process") && line.contains("server_id=syn-stdio") {
            if let Some(pid) = line.split("pid=Some(").nth(1).and_then(|rest| rest.split(')').next()) {
                stopped.insert(pid.to_string());
            }
        }
    }
    (started, stopped)
}

#[tokio::test]
async fn ten_rapid_codex_sessions_reclaim_starting_hosted_stdio_without_hitting_cap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().to_path_buf();
    let fake_bin = install_rebind_fake_codex(&home);
    let stdio_script = install_stub_stdio_mcp(&home, "stub_reclaim_stdio.py", "STUB_RECLAIM_SECRET", "FROM_STDIO_HOST");

    let port = pick_free_port();
    let log_path = home.join("server.log");
    let log_file = std::fs::File::create(&log_path).expect("server.log");
    let log_err = log_file.try_clone().expect("clone log");
    let base_path = std::env::var("PATH").unwrap_or_default();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_droppen-server"));
    cmd.arg("serve")
        .env("HOME", &home)
        .env("APP_HOME_DIR", &home)
        .env("APP_AUTH__ENABLED", "false")
        .env("APP_SERVER__HOST", "127.0.0.1")
        .env("APP_SERVER__PORT", port.to_string())
        .env("DROPPEN_ALLOW_MISSING_WEB_DIST", "1")
        .env("DROPPEN_RESIDENT_IDLE_MS", "60000")
        .env("NO_COLOR", "1")
        .env("RUST_LOG", "info")
        .env("PATH", format!("{}:{base_path}", fake_bin.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
    let _server = ServerGuard {
        child: cmd.spawn().expect("spawn droppen-server"),
        home: home.clone(),
    };

    droppen_base::outbound::ensure_tls_provider();
    let client = reqwest::Client::builder().no_proxy().build().expect("http client");
    let base = format!("http://127.0.0.1:{port}");
    common::wait_for("server ready", Duration::from_secs(20), || {
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
    })
    .await;

    let resp = client
        .post(format!("{base}/api/accounts"))
        .json(&json!({"provider": "codex", "kind": "local", "label": "Local"}))
        .send()
        .await
        .expect("seed account");
    assert!(resp.status().is_success() || resp.status().as_u16() == 409);

    let resp = client
        .put(format!("{base}/api/mcp-servers/syn-stdio"))
        .json(&json!({
            "transport": "stdio",
            "command": stdio_script.to_string_lossy(),
            "args": [],
            "env": "STUB_RECLAIM_SECRET=example-reclaim-secret",
            "agents": ["codex"]
        }))
        .send()
        .await
        .expect("PUT syn-stdio");
    assert_eq!(resp.status().as_u16(), 200);

    let started_at = Instant::now();
    for i in 0..10 {
        let cwd = home.join(format!("work-{i}"));
        std::fs::create_dir_all(&cwd).expect("cwd");
        let resp = client
            .post(format!("{base}/api/sessions/new"))
            .json(&json!({"source": "codex", "cwd": cwd, "text": format!("session-{i}")}))
            .send()
            .await
            .expect("new session");
        assert_eq!(resp.status().as_u16(), 200, "session {i} creation failed");

        let result_path = cwd.join("tool-result.json");
        common::wait_for(&format!("session {i} stdio tool result"), Duration::from_secs(15), || {
            result_path.exists()
        })
        .await;
        let result: Value = serde_json::from_str(&std::fs::read_to_string(&result_path).expect("read result")).expect("json");
        let text = result["call"]["result"]["content"][0]["text"].as_str().unwrap_or_default();
        assert!(
            text.contains("FROM_STDIO_HOST"),
            "session {i} failed to call hosted syn-stdio (possible cap refusal): {result}"
        );

        // Immediately after rebind, the session's `codex/starting-*` hosted
        // stdio process must already be stopped (not waiting 30s for reaper).
        let log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            !log_text.contains("refused a process past the caps"),
            "session {i} hit MAX_STDIO_PER_SERVER cap:\n{log_text}"
        );
        let (started, stopped) = parse_stdio_lifecycle(&log_text);
        let starting_live: Vec<_> = started
            .iter()
            .filter(|(pid, sess)| sess.starts_with("codex/starting-") && !stopped.contains(pid))
            .collect();
        assert!(
            starting_live.is_empty(),
            "session {i}: starting-* hosted stdio process(es) still live after rebind: {starting_live:?}"
        );
    }

    assert!(
        started_at.elapsed() < Duration::from_secs(25),
        "all 10 Codex sessions must complete within the 30s reaper window (took {:?})",
        started_at.elapsed()
    );

    // Mid-startup crash (before thread/start replies) must also reclaim its
    // `codex/starting-*` hosted stdio process immediately.
    let crash_cwd = home.join("work-crash");
    std::fs::create_dir_all(&crash_cwd).expect("crash cwd");
    std::fs::write(crash_cwd.join("fail-before-thread-start.flag"), "1").expect("flag");
    let crash_resp = client
        .post(format!("{base}/api/sessions/new"))
        .json(&json!({"source": "codex", "cwd": crash_cwd, "text": "crash"}))
        .send()
        .await
        .expect("crash session request");
    assert!(!crash_resp.status().is_success(), "mid-startup crash should fail session creation");

    // The server stops a process on a task of its own and logs `stopped a
    // process` once its group is gone, which can come just after the crash
    // response. So the log is read until every `starting-*` process has
    // stopped, for at most five seconds — far inside the reaper's thirty —
    // and the assertions below judge what it says then.
    let deadline = Instant::now() + Duration::from_secs(5);
    let crash_log = loop {
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        let (started, stopped) = parse_stdio_lifecycle(&log);
        let all_stopped = started
            .iter()
            .filter(|(_, sess)| sess.starts_with("codex/starting-"))
            .all(|(pid, _)| stopped.contains(pid));
        if all_stopped || Instant::now() >= deadline {
            break log;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let (started, stopped) = parse_stdio_lifecycle(&crash_log);
    let mut starting_seen = 0usize;
    let mut formal_live: HashMap<String, String> = HashMap::new();
    for (pid, sess) in &started {
        if sess.starts_with("codex/starting-") {
            starting_seen += 1;
            assert!(
                stopped.contains(pid),
                "starting-* hosted stdio pid={pid} ({sess}) was not immediately stopped"
            );
        } else if !stopped.contains(pid) {
            formal_live.insert(pid.clone(), sess.clone());
        }
    }
    assert!(
        starting_seen >= 11,
        "expected >=11 starting-* hosted stdio launches (10 normal + 1 crash), saw {starting_seen}\nlog:\n{crash_log}"
    );
    assert_eq!(
        formal_live.len(),
        10,
        "expected exactly 10 live formal thread hosted stdio processes, got {formal_live:?}"
    );
}
