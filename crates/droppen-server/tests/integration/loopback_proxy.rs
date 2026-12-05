//! The programs a session runs to reach its server on the loopback address,
//! with the session's token — `mcp-agents` (the agent bus) and `notify` — take
//! no proxy from their environment. An agent's environment may name one
//! (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, in either case), and a client
//! that honoured it would hand the proxy the token, and fail when the proxy
//! cannot reach this computer's loopback address.
//!
//! Checked on the binary, once per variable: the case sets it to a stand-in
//! proxy, and the request must reach the stand-in server directly while the
//! proxy is never connected to. (`HTTPS_PROXY` is for `https://` addresses
//! and these are `http://`; its cases are there for a client that ever
//! takes it for both.) Each case is a process of its own, started with
//! nothing in its environment but what the case sets (as in `env_names`), so
//! no case sees another's variables, nor the developer's.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

/// Every variable a proxy is read from, in both cases.
const PROXY_VARIABLES: [&str; 6] = ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"];

/// The tokens handed to the binary: made up, accepted by nothing.
const AGENTS_TOKEN: &str = "rha1.loopback-proxy-test";
const NOTIFY_TOKEN: &str = "rhn1.loopback-proxy-test";

/// What the stand-in proxy answers, were it ever asked.
const BAD_GATEWAY: &str = "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// A loopback listener that writes down every request it is sent (one per
/// connection) and answers each with the same response.
struct Stub {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    fn start(answer: String) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                // Written down before the answer goes out, so a client that
                // has its answer has been seen.
                record.lock().expect("seen").push(read_request(&mut stream));
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        Stub { port, seen }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("seen").clone()
    }
}

/// A `200 OK` with a JSON body.
fn ok_json(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// One request: its head, and as much body as its `Content-Length` says.
fn read_request(stream: &mut TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if bytes.len() >= end + 4 + length {
                break;
            }
        }
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The server binary with nothing in its environment but a scratch home, a
/// `PATH`, `env` and the one proxy variable.
fn server(home: &Path, args: &[&str], env: &[(&str, &str)], proxy: (&str, &str)) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_droppen-server"));
    command
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("RUST_LOG", "warn")
        .envs(env.iter().copied())
        .env(proxy.0, proxy.1)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// What the proxy was sent, as the first line of each request (never the
/// rest, which would hold the token), for a failure's message.
fn request_lines(seen: &[String]) -> Vec<String> {
    seen.iter().map(|request| request.lines().next().unwrap_or("").to_string()).collect()
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

/// `Err(message)` unless `holds`.
fn ensure(holds: bool, message: impl FnOnce() -> String) -> Result<(), String> {
    if holds {
        Ok(())
    } else {
        Err(message())
    }
}

/// Every variable's case, run to its end; a failure names the variable.
fn each_variable(case: impl Fn(&str) -> Result<(), String>) {
    let failures: Vec<String> = PROXY_VARIABLES
        .iter()
        .filter_map(|variable| case(variable).err().map(|error| format!("{variable}: {error}")))
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn mcp_agents_reaches_its_server_directly_whatever_proxy_the_environment_names() {
    let home = tempfile::tempdir().expect("tempdir");
    each_variable(|variable| {
        let proxy = Stub::start(BAD_GATEWAY.to_string());
        let bus = Stub::start(ok_json(r#"{"agents":[],"total":0}"#));
        let mut child = server(
            home.path(),
            &["mcp-agents"],
            &[("DROPPEN_AGENTS_URL", &bus.url()), ("DROPPEN_AGENTS_TOKEN", AGENTS_TOKEN)],
            (variable, &proxy.url()),
        )
        .stdin(Stdio::piped())
        .spawn()
        .expect("start mcp-agents");
        // One call, then EOF: the bridge answers it and exits.
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"list_agents\",\"arguments\":{}}}\n")
            .expect("write the call");
        let output = child.wait_with_output().expect("mcp-agents ends");
        ensure(output.status.success(), || text(&output))?;

        let asked = proxy.seen();
        ensure(asked.is_empty(), || format!("the proxy was asked: {:?}", request_lines(&asked)))?;
        let answer: Value = serde_json::from_slice(&output.stdout).map_err(|error| format!("{error}: {}", text(&output)))?;
        ensure(answer["result"]["isError"] == false, || format!("{answer}"))?;
        let seen = bus.seen();
        ensure(seen.len() == 1 && seen[0].starts_with("GET /api/agents"), || {
            format!("{:?}", request_lines(&seen))
        })?;
        let bearer = format!("\r\nauthorization: bearer {AGENTS_TOKEN}\r\n");
        ensure(seen[0].to_ascii_lowercase().contains(&bearer), || {
            "the bus did not get the session's token".to_string()
        })
    });
}

#[test]
fn notify_reaches_its_server_directly_whatever_proxy_the_environment_names() {
    let home = tempfile::tempdir().expect("tempdir");
    each_variable(|variable| {
        let proxy = Stub::start(BAD_GATEWAY.to_string());
        let notify = Stub::start(ok_json("{}"));
        let url = format!("{}/api/notify", notify.url());
        let output = server(
            home.path(),
            &["notify", "done"],
            &[("DROPPEN_NOTIFY_URL", &url), ("DROPPEN_NOTIFY_TOKEN", NOTIFY_TOKEN)],
            (variable, &proxy.url()),
        )
        .stdin(Stdio::null())
        .output()
        .expect("run notify");

        let asked = proxy.seen();
        ensure(asked.is_empty(), || format!("the proxy was asked: {:?}", request_lines(&asked)))?;
        ensure(output.status.success(), || text(&output))?;
        let seen = notify.seen();
        ensure(seen.len() == 1 && seen[0].starts_with("POST /api/notify "), || {
            format!("{:?}", request_lines(&seen))
        })?;
        let bearer = format!("\r\nauthorization: bearer {NOTIFY_TOKEN}\r\n");
        ensure(seen[0].to_ascii_lowercase().contains(&bearer), || {
            "the server did not get the session's token".to_string()
        })
    });
}
