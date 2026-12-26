//! Regression tests for CLI `agent enroll` instance locking and stale
//! `state.json` write prevention:
//! 1. CLI `agent enroll` (and `agent unenroll`) hold the same instance lock as
//!    the server and refuse with a clear message when a server is running.
//! 2. Defense in depth: a running server in code 1's pending-confirmation state
//!    cannot overwrite `state.json` after a newer enrollment (code 2) is saved
//!    and confirmed, even if the instance lock file was removed underneath it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droppen_base::text::{hex, unhex32};
use droppen_instance::paths::Paths;
use droppen_proto::chain::{genesis_draft, Action, ChainClock, ChainState, DeviceInfo, Entry, MachineInfo, Signer};
use droppen_proto::frame::Frame;
use droppen_proto::identity::{fingerprint, EnrollCode, MachineIdentity};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, Notify};
use tokio_tungstenite::tungstenite::Message;

struct FakeHub {
    url: String,
    code1: EnrollCode,
    code2: EnrollCode,
    m1_logged_in: Arc<Notify>,
    m1_logins: Arc<std::sync::atomic::AtomicUsize>,
    m1_disconnected: Arc<Notify>,
    m2_logged_in: Arc<Notify>,
    m1_broadcast_sent: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeHub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeHub {
    async fn start(delay_broadcast: Duration) -> Self {
        let ak = MachineIdentity::from_seed(&[0xA1; 32]);
        let d1 = MachineIdentity::from_seed(&[0xD1; 32]);
        let genesis = genesis_draft(
            "a-repro",
            ak.sign_public(),
            DeviceInfo {
                id: "d-1".into(),
                sign_key: d1.sign_public(),
                dh_key: d1.dh_public(),
                full: true,
            },
            None,
            1_000,
        )
        .sign(ak.signing_key());
        let chain = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).expect("genesis");
        let fp = fingerprint(&ak.sign_public());
        let code1 = EnrollCode {
            account_fingerprint: fp,
            secret: [0x11; 16],
        };
        let code2 = EnrollCode {
            account_fingerprint: fp,
            secret: [0x22; 16],
        };
        let token1 = hex(&code1.token());
        let token2 = hex(&code2.token());

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fake hub");
        let url = format!("ws://127.0.0.1:{}", listener.local_addr().expect("addr").port());
        let m1_logged_in = Arc::new(Notify::new());
        let m1_logins = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let m1_disconnected = Arc::new(Notify::new());
        let m2_logged_in = Arc::new(Notify::new());
        let m1_broadcast_sent = Arc::new(Notify::new());
        let chain = Arc::new(Mutex::new(chain));
        let (tx, _) = broadcast::channel::<Entry>(32);

        let state_chain = chain.clone();
        let state_tx = tx.clone();
        let state_m1 = m1_logged_in.clone();
        let state_m1_logins = m1_logins.clone();
        let state_m1_disc = m1_disconnected.clone();
        let state_m2 = m2_logged_in.clone();
        let state_bcast = m1_broadcast_sent.clone();
        let hub_url = url.clone();
        let d1 = Arc::new(d1);

        let task = tokio::spawn(async move {
            let pending_keys: Arc<Mutex<HashMap<String, ([u8; 32], [u8; 32])>>> = Arc::default();
            while let Ok((tcp, _)) = listener.accept().await {
                let chain = state_chain.clone();
                let tx = state_tx.clone();
                let m1_logged_in = state_m1.clone();
                let m1_logins = state_m1_logins.clone();
                let m1_disconnected = state_m1_disc.clone();
                let m2_logged_in = state_m2.clone();
                let m1_broadcast_sent = state_bcast.clone();
                let hub_url = hub_url.clone();
                let token1 = token1.clone();
                let token2 = token2.clone();
                let d1 = d1.clone();
                let pending_keys = pending_keys.clone();
                tokio::spawn(async move {
                    let Ok(ws) = tokio_tungstenite::accept_async(tcp).await else { return };
                    let (mut sink, mut source) = ws.split();
                    let challenge = json!({"t": "challenge", "nonce": hex(&[0x55; 32]), "hub": hub_url, "version": 1});
                    if sink.send(Message::Text(challenge.to_string().into())).await.is_err() {
                        return;
                    }
                    let mut role_machine: Option<String> = None;
                    let mut is_login = false;
                    let mut rx = tx.subscribe();

                    loop {
                        let Some(Ok(Message::Text(text))) = source.next().await else { return };
                        let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                        match v["t"].as_str() {
                            Some("enroll") => {
                                let tok = v["token"].as_str().unwrap_or_default();
                                let machine = if tok == token1 {
                                    "m-1"
                                } else if tok == token2 {
                                    "m-2"
                                } else {
                                    let _ = sink
                                        .send(Message::Text(json!({"t": "error", "code": "denied", "message": "unknown code"}).to_string().into()))
                                        .await;
                                    return;
                                };
                                role_machine = Some(machine.to_string());
                                let reply = json!({"t": "enroll_assigned", "account": "a-repro", "machine": machine});
                                if sink.send(Message::Text(reply.to_string().into())).await.is_err() {
                                    return;
                                }
                            }
                            Some("enroll_proof") => {
                                if let (Some(m), Some(sk), Some(dk)) = (
                                    role_machine.as_deref(),
                                    v["sign_key"].as_str().and_then(unhex32),
                                    v["dh_key"].as_str().and_then(unhex32),
                                ) {
                                    pending_keys.lock().unwrap().insert(m.to_string(), (sk, dk));
                                }
                                if sink.send(Message::Text(json!({"t": "welcome"}).to_string().into())).await.is_err() {
                                    return;
                                }
                            }
                            Some("login") => {
                                is_login = true;
                                role_machine = v["id"].as_str().map(str::to_string);
                                if sink.send(Message::Text(json!({"t": "welcome"}).to_string().into())).await.is_err() {
                                    return;
                                }
                            }
                            Some("agent_info") => {}
                            Some("chain_sub") => {
                                let from = v["from"].as_u64().unwrap_or(0) as usize;
                                let machine = role_machine.as_deref().unwrap_or_default();
                                if !is_login && machine == "m-1" {
                                    // Code 1: never confirmed — send genesis, then close socket (CLI exits 76).
                                    let entries: Vec<Vec<u8>> = {
                                        let c = chain.lock().unwrap();
                                        c.entries().iter().skip(from).map(Entry::encode).collect()
                                    };
                                    let frame = Frame::Chain { ch: 0, entries }.encode().unwrap();
                                    let _ = sink.send(Message::Binary(frame.into())).await;
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                    let _ = sink.close().await;
                                    return;
                                }
                                if !is_login && machine == "m-2" {
                                    // Code 2: confirmed! Admin device d-1 adds m-2 to the account chain.
                                    let (sign_key, dh_key) = pending_keys.lock().unwrap().get("m-2").copied().expect("m-2 keys");
                                    let (all_entries, added) = {
                                        let mut c = chain.lock().unwrap();
                                        let added = c
                                            .draft(
                                                Signer::Device("d-1".into()),
                                                Action::AddMachine(MachineInfo {
                                                    id: "m-2".into(),
                                                    sign_key,
                                                    dh_key,
                                                }),
                                                2_000,
                                            )
                                            .sign(d1.signing_key());
                                        c.apply(&added, &mut ChainClock::history()).expect("apply m-2");
                                        let all: Vec<Vec<u8>> = c.entries().iter().skip(from).map(Entry::encode).collect();
                                        (all, added)
                                    };
                                    let frame = Frame::Chain { ch: 0, entries: all_entries }.encode().unwrap();
                                    let _ = sink.send(Message::Binary(frame.into())).await;
                                    let tx_delay = tx.clone();
                                    tokio::spawn(async move {
                                        tokio::time::sleep(delay_broadcast).await;
                                        let _ = tx_delay.send(added);
                                    });
                                    while source.next().await.is_some() {}
                                    return;
                                }
                                let initial: Vec<Vec<u8>> = {
                                    let c = chain.lock().unwrap();
                                    c.entries().iter().skip(from).map(Entry::encode).collect()
                                };
                                if !initial.is_empty() {
                                    let frame = Frame::Chain { ch: 0, entries: initial }.encode().unwrap();
                                    if sink.send(Message::Binary(frame.into())).await.is_err() {
                                        return;
                                    }
                                }
                                if machine == "m-1" {
                                    m1_logins.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                    m1_logged_in.notify_waiters();
                                } else if machine == "m-2" {
                                    m2_logged_in.notify_waiters();
                                }
                                break;
                            }
                            _ => {}
                        }
                    }

                    loop {
                        tokio::select! {
                            entry = rx.recv() => {
                                let Ok(entry) = entry else { break };
                                let frame = Frame::Chain { ch: 0, entries: vec![entry.encode()] }.encode().unwrap();
                                if sink.send(Message::Binary(frame.into())).await.is_err() {
                                    break;
                                }
                                if role_machine.as_deref() == Some("m-1") {
                                    m1_broadcast_sent.notify_waiters();
                                }
                            }
                            msg = source.next() => {
                                match msg {
                                    None | Some(Ok(Message::Close(_))) | Some(Err(_)) => break,
                                    _ => {}
                                }
                            }
                        }
                    }
                    if role_machine.as_deref() == Some("m-1") {
                        m1_disconnected.notify_waiters();
                    }
                });
            }
        });

        Self {
            url,
            code1,
            code2,
            m1_logged_in,
            m1_logins,
            m1_disconnected,
            m2_logged_in,
            m1_broadcast_sent,
            task,
        }
    }
}

struct Env {
    home: tempfile::TempDir,
    instance: &'static str,
}

impl Env {
    fn new(instance: &'static str) -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        Self { home, instance }
    }

    fn paths(&self) -> Paths {
        Paths::for_instance(self.home.path().to_path_buf(), self.instance)
    }

    fn state_path(&self) -> PathBuf {
        self.paths().instance_dir().join("agent").join("state.json")
    }

    fn lock_path(&self) -> PathBuf {
        self.paths().instance_dir().join("lock")
    }

    fn port_file(&self) -> PathBuf {
        self.paths().instance_dir().join("server.port")
    }

    fn cmd(&self, argv: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_droppen-server"));
        c.args(argv)
            .env("HOME", self.home.path())
            .env_remove("DROPPEN_DATA_DIR")
            .env_remove("DROPPEN_CONFIG_DIR")
            .env("APP_INSTANCE", self.instance)
            .env("APP_SERVER__PORT", "0")
            .env("APP_SERVER__HOST", "127.0.0.1")
            .env("DROPPEN_AGENT_RELAYS", "0")
            .env("DROPPEN_AGENT_DIRECT", "0")
            .env_remove("APP_AUTH__ENABLED")
            .env_remove("DROPPEN_AGENT_LINK")
            .env_remove("DROPPEN_NOTIFY_URL")
            .env_remove("DROPPEN_NOTIFY_TOKEN");
        c
    }

    async fn run_cli(&self, argv: &[&str], stdin: &[u8]) -> Output {
        use std::io::Write;
        let mut cmd = self.cmd(argv);
        let stdin = stdin.to_vec();
        tokio::task::spawn_blocking(move || {
            let mut child = cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn cli");
            child.stdin.as_mut().unwrap().write_all(&stdin).unwrap();
            child.wait_with_output().expect("wait cli")
        })
        .await
        .expect("join cli")
    }

    async fn spawn_server(&self) -> ServerGuard {
        let _ = std::fs::remove_file(self.port_file());
        let child = self
            .cmd(&["serve"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn server");
        let guard = ServerGuard(Some(child));
        let deadline = Instant::now() + Duration::from_secs(15);
        while !self.port_file().exists() {
            assert!(Instant::now() < deadline, "server did not write server.port in time");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        guard
    }
}

struct ServerGuard(Option<Child>);

impl ServerGuard {
    fn is_alive(&mut self) -> bool {
        self.0.as_mut().is_some_and(|child| child.try_wait().ok().flatten().is_none())
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.0.take() {
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if child.try_wait().ok().flatten().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read_state_json(path: &PathBuf) -> Value {
    let raw = std::fs::read_to_string(path).expect("read state.json");
    serde_json::from_str(&raw).expect("parse state.json")
}

/// CLI `agent enroll` (positional and `-` stdin) and `agent unenroll` take the
/// same instance lock as `serve` and refuse while a server is running.
#[tokio::test]
async fn cli_enroll_and_unenroll_refuse_while_server_is_running() {
    let hub = FakeHub::start(Duration::from_millis(50)).await;
    let env = Env::new("enrolldeny");
    droppen_auth::users::UsersStore::new(&env.paths())
        .add("tester", "correct horse battery")
        .await
        .expect("add user");

    let mut server = env.spawn_server().await;

    // Positional code: refused immediately before contacting the hub or creating agent/.
    let code_str = hub.code2.to_string();
    let out = env
        .run_cli(&["agent", "enroll", &code_str, "--hub", &hub.url, "--instance", env.instance], b"")
        .await;
    assert_eq!(out.status.code(), Some(75));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("already in use by another process"), "{err}");
    assert!(err.contains("Settings → Access → Droppen → Sign in to Droppen"), "{err}");
    assert!(err.contains("stop that process first"), "{err}");
    assert!(!env.state_path().exists(), "refused enroll must not create state.json");

    // Stdin `-`: refused before reading the code from stdin.
    let out_stdin = env
        .run_cli(&["agent", "enroll", "-", "--hub", &hub.url, "--instance", env.instance], b"not-even-a-code\n")
        .await;
    assert_eq!(out_stdin.status.code(), Some(75));
    let err_stdin = String::from_utf8_lossy(&out_stdin.stderr);
    assert!(err_stdin.contains("already in use by another process"), "{err_stdin}");

    // `agent unenroll` also refuses while the server holds the instance lock.
    let out_unenroll = env.run_cli(&["agent", "unenroll", "--instance", env.instance], b"").await;
    assert_eq!(out_unenroll.status.code(), Some(1));
    let err_unenroll = String::from_utf8_lossy(&out_unenroll.stderr);
    assert!(err_unenroll.contains("Stop the instance's server first"), "{err_unenroll}");

    // Once the server stops, CLI `agent enroll` acquires the lock and succeeds.
    server.stop();
    let ok = env
        .run_cli(
            &["agent", "enroll", "-", "--hub", &hub.url, "--instance", env.instance],
            format!("{}\n", hub.code2).as_bytes(),
        )
        .await;
    assert_eq!(ok.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&ok.stderr));
    let st = read_state_json(&env.state_path());
    assert_eq!(st["machine"], "m-2");
    assert!(st["enroll_nonce"].as_str().is_some_and(|s| s.len() == 32));
}

/// Regression test for the two-code enrollment race:
/// 1. Code 1 enrolls via CLI (unconfirmed, exit 76) -> server runs in m-1's
///    awaiting-confirmation loop.
/// 2. While the server runs, CLI `agent enroll` with code 2 is refused by the
///    instance lock.
/// 3. Defense in depth: even if the lock file is removed underneath the running
///    server so code 2 runs, confirms m-2, and writes a newer state.json, the
///    still-running server receiving seq 1 (`AddMachine(m-2)`) must NOT
///    overwrite state.json back to m-1; after restart the server is enrolled as m-2.
#[tokio::test]
async fn running_server_in_pending_confirmation_cannot_overwrite_newer_enrollment() {
    let hub = FakeHub::start(Duration::from_millis(200)).await;
    let env = Env::new("enrollrace");
    droppen_auth::users::UsersStore::new(&env.paths())
        .add("tester", "correct horse battery")
        .await
        .expect("add user");

    // Step 1: CLI enroll with code 1 (unconfirmed -> exit 76, saves m-1).
    let out1 = env
        .run_cli(
            &["agent", "enroll", "-", "--hub", &hub.url, "--instance", env.instance],
            format!("{}\n", hub.code1).as_bytes(),
        )
        .await;
    assert_eq!(out1.status.code(), Some(76), "stderr={}", String::from_utf8_lossy(&out1.stderr));
    let after_step1 = read_state_json(&env.state_path());
    assert_eq!(after_step1["machine"], "m-1");
    let nonce1 = after_step1["enroll_nonce"].as_str().expect("nonce1").to_string();

    // Start the server: it acquires InstanceLock and connects to the hub as m-1.
    let m1_up = hub.m1_logged_in.notified();
    let mut server = env.spawn_server().await;
    tokio::time::timeout(Duration::from_secs(15), m1_up)
        .await
        .expect("running server signed in as m-1");

    // Primary defence: CLI enroll with code 2 is refused while the server runs.
    let refused = env
        .run_cli(
            &["agent", "enroll", "-", "--hub", &hub.url, "--instance", env.instance],
            format!("{}\n", hub.code2).as_bytes(),
        )
        .await;
    assert_eq!(refused.status.code(), Some(75));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("already in use by another process"));
    assert_eq!(read_state_json(&env.state_path())["machine"], "m-1");

    // Defence in depth: even if the lock file is removed underneath the running
    // server and code 2 enrolls and confirms m-2, the still-running m-1 link
    // must refuse to overwrite state.json when seq 1 arrives.
    std::fs::remove_file(env.lock_path()).expect("simulate lost lock file");
    let bcast_sent = hub.m1_broadcast_sent.notified();
    let m1_disc = hub.m1_disconnected.notified();
    let out2 = env
        .run_cli(
            &["agent", "enroll", "-", "--hub", &hub.url, "--instance", env.instance],
            format!("{}\n", hub.code2).as_bytes(),
        )
        .await;
    assert_eq!(out2.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&out2.stderr));
    let after_step2 = read_state_json(&env.state_path());
    assert_eq!(after_step2["machine"], "m-2");
    let nonce2 = after_step2["enroll_nonce"].as_str().expect("nonce2").to_string();
    assert_ne!(nonce2, nonce1);

    // Wait for the fake hub to deliver seq 1 (AddMachine(m-2)) to the running
    // server's m-1 link: the stale link must refuse to overwrite state.json,
    // disconnect cleanly without reconnecting, and leave the server process alive.
    tokio::time::timeout(Duration::from_secs(5), bcast_sent)
        .await
        .expect("hub broadcast seq 1 to m-1");
    tokio::time::timeout(Duration::from_secs(5), m1_disc)
        .await
        .expect("stale m-1 link disconnects cleanly on nonce conflict");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        hub.m1_logins.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "stale m-1 link must not reconnect in a loop"
    );
    assert!(server.is_alive(), "server process stays alive after dropping stale link");

    let after_broadcast = read_state_json(&env.state_path());
    assert_eq!(after_broadcast["machine"], "m-2", "stale m-1 link must never overwrite m-2");
    assert_eq!(after_broadcast["enroll_nonce"], nonce2);

    // Step 3: Restart server and verify it boots cleanly as m-2 (enrolled).
    server.stop();
    let m2_up = hub.m2_logged_in.notified();
    let mut restarted = env.spawn_server().await;
    tokio::time::timeout(Duration::from_secs(15), m2_up)
        .await
        .expect("restarted server signed in as m-2");
    let status = env.run_cli(&["agent", "status", "--instance", env.instance], b"").await;
    let status_text = String::from_utf8_lossy(&status.stdout);
    assert!(status_text.contains("instance enrollrace: enrolled"), "{status_text}");
    assert!(status_text.contains("device id    m-2"), "{status_text}");
    restarted.stop();
}

/// End-to-end headless Linux test: re-running the one-time-code install command
/// while Droppen is already installed and running halts the server, enrolls
/// against the hub, preserves existing accounts and data, and restarts it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn rerun_install_script_with_code_enrolls_running_server_and_keeps_data() {
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let hub = FakeHub::start(Duration::ZERO).await;
    let rel_dir = tempfile::tempdir().expect("release dir");
    let home = tempfile::tempdir().expect("home dir");
    let repo_install = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install.sh");
    let install_bytes = std::fs::read(&repo_install).expect("read scripts/install.sh");

    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        other => panic!("unsupported test arch: {other}"),
    };
    let version = "v0.2.162";
    let asset = format!("droppen-{version}-linux-{arch}.tar.gz");
    let stage = rel_dir.path().join("stage");
    std::fs::create_dir_all(&stage).expect("stage dir");
    std::fs::copy(env!("CARGO_BIN_EXE_droppen-server"), stage.join("droppen")).expect("copy bin");
    let tarball_path = rel_dir.path().join(&asset);
    let tar_out = Command::new("tar")
        .args(["-czf", tarball_path.to_str().unwrap(), "-C", stage.to_str().unwrap(), "droppen"])
        .output()
        .expect("tar");
    assert!(tar_out.status.success(), "tar failed: {}", String::from_utf8_lossy(&tar_out.stderr));
    let tarball_bytes = std::fs::read(&tarball_path).expect("read tarball");
    let digest = hex(&Sha256::digest(&tarball_bytes));
    let sums_bytes = format!("{digest}  {asset}\n").into_bytes();

    // Serve install.sh, SHA256SUMS, and the tarball over loopback HTTP.
    let http_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http");
    let http_port = http_listener.local_addr().expect("http addr").port();
    let asset_path = format!("/releases/download/{version}/{asset}");
    let sums_path = format!("/releases/download/{version}/SHA256SUMS");
    let http_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = http_listener.accept().await {
            let install_bytes = install_bytes.clone();
            let tarball_bytes = tarball_bytes.clone();
            let sums_bytes = sums_bytes.clone();
            let asset_path = asset_path.clone();
            let sums_path = sums_path.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else { return };
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
                let (status, body): (&str, &[u8]) = if path == "/install.sh" {
                    ("200 OK", &install_bytes)
                } else if path == sums_path {
                    ("200 OK", &sums_bytes)
                } else if path == asset_path {
                    ("200 OK", &tarball_bytes)
                } else {
                    ("404 Not Found", b"not found")
                };
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body).await;
            });
        }
    });

    // Reserve a free port for the installed Droppen server.
    let free_port = {
        let sock = std::net::TcpListener::bind("127.0.0.1:0").expect("pick free port");
        sock.local_addr().expect("addr").port()
    };

    // Guard to terminate any spawned supervisor/server on test exit.
    struct StopManual(PathBuf);
    impl Drop for StopManual {
        fn drop(&mut self) {
            if let Ok(text) = std::fs::read_to_string(&self.0) {
                let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
                if let Ok(pid) = digits.parse::<u32>() {
                    let _ = Command::new("sh")
                        .args(["-c", &format!("ppid=$(ps -o ppid= -p {pid} 2>/dev/null | tr -dc 0-9); [ -n \"$ppid\" ] && kill -TERM \"$ppid\" 2>/dev/null || true; kill -TERM {pid} 2>/dev/null || true")])
                        .status();
                }
            }
        }
    }
    let data_dir = home.path().join(".local/share/remote-hand");
    let lock_file = data_dir.join("instances/default/lock");
    let _guard = StopManual(lock_file.clone());

    let release_base = format!("http://127.0.0.1:{http_port}/releases");
    let install_url = format!("http://127.0.0.1:{http_port}/install.sh");
    let base_cmd = format!(
        "curl -fsSL {install_url} | DROPPEN_RELEASE_BASE={release_base} DROPPEN_VERSION={version} DROPPEN_ALLOW_UNSIGNED=1 DROPPEN_PORT={free_port} DROPPEN_NO_OPEN=1 sh"
    );

    // Minimal CI/build containers sometimes run under a numeric UID absent from
    // /etc/passwd, causing `id -un` to fail; shim only `-un`/`-gn` in that case.
    let orig_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    let path_env = if Command::new("id").arg("-un").output().is_ok_and(|o| o.status.success()) {
        orig_path
    } else {
        use std::os::unix::fs::PermissionsExt;
        let real_id = Command::new("sh")
            .args(["-c", "command -v id"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/usr/bin/id".into());
        let shim_dir = rel_dir.path().join("shim-bin");
        std::fs::create_dir_all(&shim_dir).expect("shim dir");
        let id_shim = shim_dir.join("id");
        std::fs::write(
            &id_shim,
            format!("#!/bin/sh\ncase \"$1\" in\n  -un|-gn) echo tester ;;\n  *) exec \"{real_id}\" \"$@\" ;;\nesac\n"),
        )
        .expect("write id shim");
        std::fs::set_permissions(&id_shim, std::fs::Permissions::from_mode(0o755)).expect("chmod id shim");
        format!("{}:{orig_path}", shim_dir.display())
    };

    // 1. Fresh headless install (no code yet).
    let home_path = home.path().to_path_buf();
    let path_env1 = path_env.clone();
    let step1 = tokio::task::spawn_blocking(move || {
        Command::new("sh")
            .args(["-c", &base_cmd])
            .env("HOME", &home_path)
            .env("PATH", &path_env1)
            .env("USER", "tester")
            .env("LANG", "en_US.UTF-8")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("DROPPEN_DATA_DIR")
            .env_remove("DROPPEN_CONFIG_DIR")
            .output()
            .expect("step1 install")
    })
    .await
    .expect("join step1");
    assert!(
        step1.status.success(),
        "step1 failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&step1.stdout),
        String::from_utf8_lossy(&step1.stderr)
    );

    // Write sentinel data in the instance directory and start the installed server running (`up -- serve`).
    let sentinel = data_dir.join("instances/default/keep.txt");
    std::fs::write(&sentinel, "existing-data-preserved").expect("write sentinel");
    let installed_bin = data_dir.join("bin/remote-hand-server");
    let log_file = home.path().join(".local/state/droppen/default.log");
    std::fs::create_dir_all(log_file.parent().unwrap()).expect("log dir");
    let start_cmd = format!(
        "APP_SERVER__HOST=127.0.0.1 APP_SERVER__PORT={free_port} APP_INSTANCE=default nohup {} up -- serve >>{} 2>&1 </dev/null &",
        installed_bin.display(),
        log_file.display()
    );
    let started = Command::new("sh")
        .args(["-c", &start_cmd])
        .env("HOME", home.path())
        .env("DROPPEN_AGENT_RELAYS", "0")
        .env("DROPPEN_AGENT_DIRECT", "0")
        .status()
        .expect("start manual server");
    assert!(started.success());

    // Wait until the running server answers /api/auth/status and holds the instance lock.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let healthy = Command::new("curl")
            .args(["-fsS", "-m", "1", &format!("http://127.0.0.1:{free_port}/api/auth/status")])
            .output()
            .is_ok_and(|o| o.status.success());
        if healthy && lock_file.exists() {
            break;
        }
        assert!(Instant::now() < deadline, "server never became healthy on port {free_port}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Confirm direct `droppen agent enroll` refuses with exit 75 and headless instructions.
    let direct = Command::new(data_dir.join("bin/droppen"))
        .args(["agent", "enroll", "-", "--hub", &hub.url, "--instance", "default"])
        .env("HOME", home.path())
        .output()
        .expect("direct enroll");
    assert_eq!(direct.status.code(), Some(75));
    let direct_err = String::from_utf8_lossy(&direct.stderr);
    assert!(direct_err.contains("On a headless device"), "{direct_err}");

    // 2. Re-run the one-time-code install command while Droppen is already installed and running.
    let code_str = hub.code2.to_string();
    let rerun_cmd = format!(
        "curl -fsSL {install_url} | DROPPEN_RELEASE_BASE={release_base} DROPPEN_VERSION={version} DROPPEN_ALLOW_UNSIGNED=1 DROPPEN_PORT={free_port} DROPPEN_NO_OPEN=1 DROPPEN_HUB={} DROPPEN_CODE={code_str} sh",
        hub.url
    );
    let home_path2 = home.path().to_path_buf();
    let path_env2 = path_env.clone();
    let step2 = tokio::task::spawn_blocking(move || {
        Command::new("sh")
            .args(["-c", &rerun_cmd])
            .env("HOME", &home_path2)
            .env("PATH", &path_env2)
            .env("USER", "tester")
            .env("LANG", "en_US.UTF-8")
            .env("DROPPEN_AGENT_RELAYS", "0")
            .env("DROPPEN_AGENT_DIRECT", "0")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("DROPPEN_DATA_DIR")
            .env_remove("DROPPEN_CONFIG_DIR")
            .output()
            .expect("step2 rerun install")
    })
    .await
    .expect("join step2");
    let out2 = String::from_utf8_lossy(&step2.stdout).replace(&code_str, "<REDACTED>");
    let err2 = String::from_utf8_lossy(&step2.stderr).replace(&code_str, "<REDACTED>");
    assert!(step2.status.success(), "step2 failed:\nstdout={out2}\nstderr={err2}");
    assert!(out2.contains("Sign in with your existing account:"), "{out2}");
    assert!(out2.contains("Stopping the running server to enroll..."), "{out2}");
    assert!(out2.contains("Joined. This device is now in your Droppen account."), "{out2}");
    assert!(out2.contains("Started the server you had started by hand again."), "{out2}");
    assert!(out2.contains("Healthy, and the local page asks for a login"), "{out2}");

    // Existing data and enrollment state are intact.
    assert_eq!(std::fs::read_to_string(&sentinel).expect("sentinel"), "existing-data-preserved");
    let st = Command::new(data_dir.join("bin/droppen"))
        .args(["agent", "status", "--instance", "default"])
        .env("HOME", home.path())
        .output()
        .expect("agent status");
    let st_out = String::from_utf8_lossy(&st.stdout);
    assert!(st_out.contains("instance default: enrolled"), "{st_out}");
    assert!(st_out.contains("device id    m-2"), "{st_out}");

    http_task.abort();
}
