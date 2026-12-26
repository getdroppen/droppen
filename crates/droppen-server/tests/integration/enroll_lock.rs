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
use droppen_proto::identity::{device_fingerprint_text, fingerprint, fingerprint_text, EnrollCode, MachineIdentity};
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

/// Regression test: `agent enroll` (both initial identity summary and the
/// waiting-for-approval block) and `agent status` (both enrolling and
/// enrolled) print the `my devices` base32 fingerprint (`device_fingerprint_text`),
/// while preserving `signing key` / `channel key` in `enroll` and keeping the
/// hex `machine_fingerprint` in `status` under a distinct label.
#[tokio::test]
async fn cli_enroll_and_status_print_the_my_devices_fingerprint() {
    let hub = FakeHub::start(Duration::from_millis(50)).await;
    let env = Env::new("enrollfp");
    droppen_auth::users::UsersStore::new(&env.paths())
        .add("tester", "correct horse battery")
        .await
        .expect("add user");

    // 1. Pending enrollment (code 1 -> exit 76): prints fingerprint before keys and while waiting.
    let pending = env
        .run_cli(
            &["agent", "enroll", "-", "--hub", &hub.url, "--instance", env.instance],
            format!("{}\n", hub.code1).as_bytes(),
        )
        .await;
    assert_eq!(pending.status.code(), Some(76), "stderr={}", String::from_utf8_lossy(&pending.stderr));
    let (identity, created) = droppen_agent::load_or_create(&env.paths()).expect("identity created");
    assert!(!created, "enroll must already have created the machine identity");

    let expected_device_fp = device_fingerprint_text(&identity.sign_public(), &identity.dh_public());
    let expected_sign_fp = fingerprint_text(&identity.sign_public());
    let expected_dh_fp = fingerprint_text(&identity.dh_public());
    let expected_local_fp = droppen_agent::fingerprint::machine_fingerprint(&identity);

    let pending_out = String::from_utf8_lossy(&pending.stdout);
    let expected_enroll_line = format!("  device fingerprint  {expected_device_fp}  (");
    let fp_pos = pending_out
        .find(&expected_enroll_line)
        .unwrap_or_else(|| panic!("enroll must print device fingerprint line:\n{pending_out}"));
    let sign_pos = pending_out
        .find(&format!("  signing key    {expected_sign_fp}"))
        .unwrap_or_else(|| panic!("enroll must keep signing key line:\n{pending_out}"));
    let dh_pos = pending_out
        .find(&format!("  channel key    {expected_dh_fp}"))
        .unwrap_or_else(|| panic!("enroll must keep channel key line:\n{pending_out}"));
    assert!(fp_pos < sign_pos && sign_pos < dh_pos, "device fingerprint must precede both keys:\n{pending_out}");
    assert!(pending_out.contains("my devices"), "enroll must tell the user to compare with my devices:\n{pending_out}");
    let waiting_pos = pending_out
        .find("waiting for the droppen.app page")
        .unwrap_or_else(|| panic!("enroll must print waiting line:\n{pending_out}"));
    assert!(
        pending_out[waiting_pos..].contains(&expected_device_fp),
        "waiting-for-approval output must also show the device fingerprint:\n{pending_out}"
    );

    // `agent status` while enrolling shows both the my devices fingerprint and the local hex print.
    let enrolling_status = env.run_cli(&["agent", "status", "--instance", env.instance], b"").await;
    assert_eq!(enrolling_status.status.code(), Some(0));
    let enrolling_status_out = String::from_utf8_lossy(&enrolling_status.stdout);
    assert!(enrolling_status_out.contains("instance enrollfp: enrolling"), "{enrolling_status_out}");
    assert!(
        enrolling_status_out.contains(&format!(
            "  fingerprint  {expected_device_fp}  (compare with this device's fingerprint in my devices)"
        )),
        "enrolling status must show my devices fingerprint:\n{enrolling_status_out}"
    );
    assert!(
        enrolling_status_out.contains(&format!("  local print  {expected_local_fp}  (")),
        "enrolling status must keep the hex local print under its own label:\n{enrolling_status_out}"
    );

    // 2. Confirmed enrollment (code 2 -> exit 0) and `agent status` while enrolled.
    let enrolled = env
        .run_cli(
            &["agent", "enroll", "-", "--hub", &hub.url, "--instance", env.instance],
            format!("{}\n", hub.code2).as_bytes(),
        )
        .await;
    assert_eq!(enrolled.status.code(), Some(0), "stderr={}", String::from_utf8_lossy(&enrolled.stderr));
    let enrolled_out = String::from_utf8_lossy(&enrolled.stdout);
    assert!(enrolled_out.contains(&expected_enroll_line), "{enrolled_out}");
    assert!(enrolled_out.contains(&format!("  signing key    {expected_sign_fp}")), "{enrolled_out}");
    assert!(enrolled_out.contains(&format!("  channel key    {expected_dh_fp}")), "{enrolled_out}");

    let status = env.run_cli(&["agent", "status", "--instance", env.instance], b"").await;
    assert_eq!(status.status.code(), Some(0));
    let status_out = String::from_utf8_lossy(&status.stdout);
    assert!(status_out.contains("instance enrollfp: enrolled"), "{status_out}");
    assert!(
        status_out.contains(&format!(
            "  fingerprint  {expected_device_fp}  (compare with this device's fingerprint in my devices)"
        )),
        "status must show my devices fingerprint on the fingerprint line:\n{status_out}"
    );
    assert!(
        status_out.contains(&format!("  local print  {expected_local_fp}  (")),
        "status must keep the hex local print under its own label:\n{status_out}"
    );
    assert!(
        status_out.contains("local page") && status_out.contains("sign-in confirmation"),
        "status must explain where local print is shown:\n{status_out}"
    );
}

#[cfg(target_os = "linux")]
mod headless;
