//! End-to-end Linux headless install tests: verifies that re-running the
//! one-time-code install command while Droppen is already installed and running
//! halts the server, enrolls against the hub, preserves existing accounts,
//! data, and port, and restarts it — and that cleanup never leaks or
//! mis-signals processes even when server startup fails.

use std::fs::OpenOptions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use droppen_base::text::hex;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::FakeHub;

const STARTUP_BUDGET: Duration = Duration::from_secs(40);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(20);
const INSTALL_STEP_TIMEOUT: Duration = Duration::from_secs(60);
const TEST_VERSION: &str = "v0.2.162";

struct LocalReleaseServer {
    _stage_dir: tempfile::TempDir,
    version: String,
    release_base: String,
    install_url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for LocalReleaseServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl LocalReleaseServer {
    async fn start(version: &str) -> Self {
        let stage_dir = tempfile::tempdir().expect("release dir");
        let repo_install = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install.sh");
        let install_bytes = std::fs::read(&repo_install).expect("read scripts/install.sh");

        let arch = match std::env::consts::ARCH {
            "x86_64" => "x86_64",
            "aarch64" => "aarch64",
            other => panic!("unsupported test arch: {other}"),
        };
        let asset = format!("droppen-{version}-linux-{arch}.tar.gz");
        let stage = stage_dir.path().join("stage");
        std::fs::create_dir_all(&stage).expect("stage dir");
        std::fs::copy(env!("CARGO_BIN_EXE_droppen-server"), stage.join("droppen")).expect("copy bin");

        let tarball_path = stage_dir.path().join(&asset);
        let tar_out = Command::new("tar")
            .args(["-czf", tarball_path.to_str().unwrap(), "-C", stage.to_str().unwrap(), "droppen"])
            .output()
            .expect("tar");
        assert!(tar_out.status.success(), "tar failed: {}", String::from_utf8_lossy(&tar_out.stderr));

        let tarball_bytes = std::fs::read(&tarball_path).expect("read tarball");
        let digest = hex(&Sha256::digest(&tarball_bytes));
        let sums_bytes = format!("{digest}  {asset}\n").into_bytes();

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind release server");
        let port = listener.local_addr().expect("release addr").port();
        let asset_path = format!("/releases/download/{version}/{asset}");
        let sums_path = format!("/releases/download/{version}/SHA256SUMS");
        let task = tokio::spawn(serve_release(listener, install_bytes, sums_bytes, tarball_bytes, sums_path, asset_path));

        Self {
            _stage_dir: stage_dir,
            version: version.to_string(),
            release_base: format!("http://127.0.0.1:{port}/releases"),
            install_url: format!("http://127.0.0.1:{port}/install.sh"),
            task,
        }
    }
}

async fn serve_release(
    listener: TcpListener,
    install_bytes: Vec<u8>,
    sums_bytes: Vec<u8>,
    tarball_bytes: Vec<u8>,
    sums_path: String,
    asset_path: String,
) {
    while let Ok((mut stream, _)) = listener.accept().await {
        let install_bytes = install_bytes.clone();
        let sums_bytes = sums_bytes.clone();
        let tarball_bytes = tarball_bytes.clone();
        let sums_path = sums_path.clone();
        let asset_path = asset_path.clone();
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
}

/// Process discovery and cleanup scoped strictly to this test's UID and
/// installed binary path under its unique temporary `HOME`.
struct VerifiedProcs {
    allowed_bins: Vec<PathBuf>,
}

impl VerifiedProcs {
    fn for_binary(installed_bin: &Path) -> Self {
        let mut allowed_bins = vec![installed_bin.to_path_buf()];
        if let Ok(canonical) = std::fs::canonicalize(installed_bin) {
            if !allowed_bins.contains(&canonical) {
                allowed_bins.push(canonical);
            }
        }
        Self { allowed_bins }
    }

    fn matches(&self, args: &[String]) -> bool {
        let Some(argv0) = args.first() else { return false };
        self.allowed_bins.iter().any(|bin| argv0.starts_with(&bin.to_string_lossy().into_owned()))
    }

    fn find_matching(&self) -> Vec<(u32, bool)> {
        let my_uid = current_uid();
        let my_pid = std::process::id();
        let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
            if pid == my_pid || proc_uid(&entry.path().join("status")) != Some(my_uid) {
                continue;
            }
            let Some(args) = cmdline_args(pid) else { continue };
            if self.matches(&args) {
                let is_supervisor = args.iter().any(|a| a == "up");
                found.push((pid, is_supervisor));
            }
        }
        found
    }

    fn signal(&self, pid: u32, sig: libc::c_int) {
        let status_path = PathBuf::from(format!("/proc/{pid}/status"));
        if proc_uid(&status_path) != Some(current_uid()) {
            return;
        }
        let Some(args) = cmdline_args(pid) else { return };
        if !self.matches(&args) {
            return;
        }
        // SAFETY: `pid` was just verified in `/proc` to belong to our own UID and
        // have `argv[0]` starting with this test's unique TempDir binary path.
        unsafe {
            libc::kill(pid as libc::pid_t, sig);
        }
    }

    fn wait_until_gone(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.find_matching().is_empty() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.find_matching().is_empty()
    }

    fn stop_all(&self) {
        let initial = self.find_matching();
        if initial.is_empty() {
            return;
        }
        // Stop supervisors (`up`) first so they do not respawn `serve`.
        for &(pid, is_supervisor) in &initial {
            if is_supervisor {
                self.signal(pid, libc::SIGTERM);
            }
        }
        if self.wait_until_gone(Duration::from_secs(5)) {
            return;
        }
        for (pid, _) in self.find_matching() {
            self.signal(pid, libc::SIGTERM);
        }
        if self.wait_until_gone(Duration::from_secs(2)) {
            return;
        }
        for (pid, _) in self.find_matching() {
            self.signal(pid, libc::SIGKILL);
        }
        let _ = self.wait_until_gone(Duration::from_secs(3));
    }
}

struct HeadlessInstallEnv {
    _shim_dir: tempfile::TempDir,
    home: tempfile::TempDir,
    data_dir: PathBuf,
    installed_bin: PathBuf,
    marker_file: PathBuf,
    lock_file: PathBuf,
    log_file: PathBuf,
    path_env: String,
    initial_up: Option<Child>,
}

impl HeadlessInstallEnv {
    fn new() -> Self {
        let shim_dir = tempfile::tempdir().expect("shim dir");
        let home = tempfile::tempdir().expect("home dir");
        let data_dir = home.path().join(".local/share/remote-hand");
        let installed_bin = data_dir.join("bin/remote-hand-server");
        let marker_file = home.path().join(".config/remote-hand/droppen-install.env");
        let lock_file = data_dir.join("instances/default/lock");
        let log_file = home.path().join(".local/state/droppen/default.log");
        let path_env = build_path_env(shim_dir.path());
        Self {
            _shim_dir: shim_dir,
            home,
            data_dir,
            installed_bin,
            marker_file,
            lock_file,
            log_file,
            path_env,
            initial_up: None,
        }
    }

    fn verified_procs(&self) -> VerifiedProcs {
        VerifiedProcs::for_binary(&self.installed_bin)
    }

    fn installed_port(&self) -> u16 {
        let raw = std::fs::read_to_string(&self.marker_file).expect("read droppen-install.env");
        raw.lines()
            .find_map(|line| line.strip_prefix("port="))
            .and_then(|value| value.trim().parse::<u16>().ok())
            .expect("port in droppen-install.env")
    }

    fn set_marker_port(&self, port: u16) {
        let raw = std::fs::read_to_string(&self.marker_file).expect("read droppen-install.env");
        let updated: Vec<String> = raw
            .lines()
            .map(|line| if line.starts_with("port=") { format!("port={port}") } else { line.to_string() })
            .collect();
        std::fs::write(&self.marker_file, format!("{}\n", updated.join("\n"))).expect("update marker port");
    }

    /// Reap the directly spawned `up` child in the background while `install.sh`
    /// halts it so `stop_manual`'s `kill -0` loop does not wait 10s on a zombie.
    fn spawn_initial_up_reaper(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let mut child = self.initial_up.take()?;
        Some(tokio::task::spawn_blocking(move || {
            let _ = child.wait();
        }))
    }

    /// Run `install.sh` detached from any controlling terminal (`setsid --wait`)
    /// so `ensure_account` never prompts on `/dev/tty` in interactive shells,
    /// bounded by `INSTALL_STEP_TIMEOUT` so a wedged enroll fails with logs
    /// before nextest kills the test.
    async fn run_installer(&self, release: &LocalReleaseServer, port: Option<u16>, extra_env: &[(&str, &str)]) -> Output {
        let mut env_prefix = format!(
            "DROPPEN_RELEASE_BASE={} DROPPEN_VERSION={} DROPPEN_ALLOW_UNSIGNED=1 DROPPEN_NO_OPEN=1",
            release.release_base, release.version
        );
        if let Some(p) = port {
            env_prefix.push_str(&format!(" DROPPEN_PORT={p}"));
        }
        for (k, v) in extra_env {
            env_prefix.push_str(&format!(" {k}={v}"));
        }
        let cmd = format!("curl -fsSL {} | {env_prefix} sh", release.install_url);
        let timeout_secs = INSTALL_STEP_TIMEOUT.as_secs().to_string();
        let home = self.home.path().to_path_buf();
        let path_env = self.path_env.clone();
        tokio::task::spawn_blocking(move || {
            Command::new("setsid")
                .args(["--wait", "timeout", "-k", "5", &timeout_secs, "sh", "-c", &cmd])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .env("HOME", &home)
                .env("PATH", &path_env)
                .env("USER", "tester")
                .env("LANG", "en_US.UTF-8")
                .env("DROPPEN_AGENT_RELAYS", "0")
                .env("DROPPEN_AGENT_DIRECT", "0")
                .env_remove("XDG_RUNTIME_DIR")
                .env_remove("DBUS_SESSION_BUS_ADDRESS")
                .env_remove("DROPPEN_DATA_DIR")
                .env_remove("DROPPEN_CONFIG_DIR")
                .output()
                .expect("run setsid installer")
        })
        .await
        .expect("join installer")
    }

    fn spawn_up_on_port(&mut self, port: u16) {
        std::fs::create_dir_all(self.log_file.parent().unwrap()).expect("log dir");
        let stdout_log = OpenOptions::new().create(true).append(true).open(&self.log_file).expect("open stdout log");
        let stderr_log = stdout_log.try_clone().expect("clone stderr log");
        let child = Command::new(&self.installed_bin)
            .args(["up", "--", "serve"])
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_log))
            .stderr(Stdio::from(stderr_log))
            .env("HOME", self.home.path())
            .env("APP_SERVER__HOST", "127.0.0.1")
            .env("APP_SERVER__PORT", port.to_string())
            .env("APP_INSTANCE", "default")
            .env("DROPPEN_AGENT_RELAYS", "0")
            .env("DROPPEN_AGENT_DIRECT", "0")
            .spawn()
            .expect("spawn up -- serve");
        self.initial_up = Some(child);
    }

    async fn start_manual_server_with_retry(&mut self, preferred_port: u16, max_attempts: usize) -> u16 {
        let budget_deadline = Instant::now() + STARTUP_BUDGET;
        let mut last_reason = String::new();
        for attempt in 1..=max_attempts {
            let remaining = budget_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let port = if attempt == 1 {
                preferred_port
            } else {
                let fresh = pick_free_port();
                self.set_marker_port(fresh);
                fresh
            };
            self.spawn_up_on_port(port);
            match self.wait_for_server_healthy(port, remaining.min(ATTEMPT_TIMEOUT)).await {
                Ok(()) => return port,
                Err(reason) => {
                    last_reason = format!("attempt {attempt}/{max_attempts} (port {port}): {reason}");
                    self.stop_all_processes();
                }
            }
        }
        panic!("manual server never became healthy ({last_reason})\n--- server log tail ---\n{}", self.log_tail(None));
    }

    async fn wait_for_server_healthy(&mut self, port: u16, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let url = format!("http://127.0.0.1:{port}/api/auth/status");
        loop {
            if let Some(child) = self.initial_up.as_mut() {
                if let Some(status) = child.try_wait().expect("poll up child") {
                    return Err(format!("`up -- serve` exited early with {status}"));
                }
            }
            let healthy = Command::new("curl").args(["-fsS", "-m", "1", &url]).output().is_ok_and(|o| o.status.success());
            if healthy && self.lock_file.exists() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!("timed out after {}s waiting for {url}", timeout.as_secs()));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn log_tail(&self, redact: Option<&str>) -> String {
        let Ok(raw) = std::fs::read_to_string(&self.log_file) else {
            return "(no server log)".to_string();
        };
        let lines: Vec<&str> = raw.lines().collect();
        let start = lines.len().saturating_sub(40);
        let tail = lines[start..].join("\n");
        match redact {
            Some(secret) => tail.replace(secret, "<REDACTED>"),
            None => tail,
        }
    }

    fn stop_all_processes(&mut self) {
        if let Some(mut child) = self.initial_up.take() {
            stop_direct_child(&mut child);
        }
        self.verified_procs().stop_all();
    }
}

impl Drop for HeadlessInstallEnv {
    fn drop(&mut self) {
        self.stop_all_processes();
    }
}

fn pick_free_port() -> u16 {
    let sock = std::net::TcpListener::bind("127.0.0.1:0").expect("pick free port");
    sock.local_addr().expect("addr").port()
}

/// Minimal build containers sometimes run under a numeric UID absent from
/// `/etc/passwd`, causing `id -un` to fail; shim only `-un`/`-gn` in that case.
fn build_path_env(shim_root: &Path) -> String {
    let orig = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    if Command::new("id").arg("-un").output().is_ok_and(|o| o.status.success()) {
        return orig;
    }
    let real_id = Command::new("sh")
        .args(["-c", "command -v id"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/bin/id".into());
    let id_shim = shim_root.join("id");
    std::fs::write(&id_shim, format!("#!/bin/sh\ncase \"$1\" in\n  -un|-gn) echo tester ;;\n  *) exec \"{real_id}\" \"$@\" ;;\nesac\n"))
        .expect("write id shim");
    std::fs::set_permissions(&id_shim, std::fs::Permissions::from_mode(0o755)).expect("chmod id shim");
    format!("{}:{orig}", shim_root.display())
}

fn proc_uid(path: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().find(|l| l.starts_with("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn current_uid() -> u32 {
    proc_uid(Path::new("/proc/self/status")).expect("read own uid from /proc/self/status")
}

fn cmdline_args(pid: u32) -> Option<Vec<String>> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(
        bytes
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect(),
    )
}

fn stop_direct_child(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    // SAFETY: `child` is a live process directly spawned and owned by this test.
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

#[tokio::test]
async fn rerun_install_script_with_code_enrolls_running_server_and_keeps_data() {
    let hub = FakeHub::start(Duration::ZERO).await;
    let release = LocalReleaseServer::start(TEST_VERSION).await;
    let mut env = HeadlessInstallEnv::new();

    // 1. Fresh headless install (no code yet).
    let step1 = env.run_installer(&release, Some(pick_free_port()), &[]).await;
    assert!(
        step1.status.success(),
        "step1 failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&step1.stdout),
        String::from_utf8_lossy(&step1.stderr)
    );
    let install_port = env.installed_port();

    // Preserve sentinel data and run the installed server directly (`up -- serve`).
    let sentinel = env.data_dir.join("instances/default/keep.txt");
    std::fs::write(&sentinel, "existing-data-preserved").expect("write sentinel");
    let running_port = env.start_manual_server_with_retry(install_port, 2).await;

    // Direct `droppen agent enroll` must refuse with exit 75 and headless instructions.
    let direct = Command::new(env.data_dir.join("bin/droppen"))
        .args(["agent", "enroll", "-", "--hub", &hub.url, "--instance", "default"])
        .env("HOME", env.home.path())
        .output()
        .expect("direct enroll");
    assert_eq!(direct.status.code(), Some(75));
    let direct_err = String::from_utf8_lossy(&direct.stderr);
    assert!(direct_err.contains("On a headless device installed with the install script"), "{direct_err}");
    assert!(direct_err.contains("run this command again, then start it again."), "{direct_err}");

    // 2. Re-run the one-time-code install command without DROPPEN_PORT while Droppen is running.
    let code_str = hub.code2.to_string();
    let reaper = env.spawn_initial_up_reaper();
    let step2 = env
        .run_installer(&release, None, &[("DROPPEN_HUB", &hub.url), ("DROPPEN_CODE", &code_str)])
        .await;
    let out2 = String::from_utf8_lossy(&step2.stdout).replace(&code_str, "<REDACTED>");
    let err2 = String::from_utf8_lossy(&step2.stderr).replace(&code_str, "<REDACTED>");
    assert!(
        step2.status.success(),
        "step2 failed:\nstdout={out2}\nstderr={err2}\n--- server log tail ---\n{}",
        env.log_tail(Some(&code_str))
    );
    assert!(out2.contains("Sign in with your existing account:"), "{out2}");
    assert!(out2.contains("Stopping the running server to enroll..."), "{out2}");
    if let Some(handle) = reaper {
        let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
    }
    assert!(out2.contains("Joined. This device is now in your Droppen account."), "{out2}");
    assert!(out2.contains("Started the server you had started by hand again."), "{out2}");
    assert!(out2.contains("Healthy, and the local page asks for a login"), "{out2}");
    assert!(
        out2.contains(&format!("Droppen {TEST_VERSION} is running on 127.0.0.1:{running_port}.")),
        "expected port {running_port} to stay unchanged:\n{out2}"
    );
    assert_eq!(env.installed_port(), running_port, "marker port must stay unchanged");

    // Existing data and enrollment state remain intact.
    assert_eq!(std::fs::read_to_string(&sentinel).expect("sentinel"), "existing-data-preserved");
    let st = Command::new(env.data_dir.join("bin/droppen"))
        .args(["agent", "status", "--instance", "default"])
        .env("HOME", env.home.path())
        .output()
        .expect("agent status");
    let st_out = String::from_utf8_lossy(&st.stdout);
    assert!(st_out.contains("instance default: enrolled"), "{st_out}");
    assert!(st_out.contains("device id    m-2"), "{st_out}");

    // Explicitly drop the environment and verify zero stray processes remain.
    let procs = env.verified_procs();
    drop(env);
    assert!(procs.find_matching().is_empty(), "leftover server/supervisor processes after drop");
}

#[tokio::test]
async fn failed_manual_server_startup_leaves_no_orphan_processes() {
    let release = LocalReleaseServer::start(TEST_VERSION).await;
    let mut env = HeadlessInstallEnv::new();

    let step1 = env.run_installer(&release, Some(pick_free_port()), &[]).await;
    assert!(step1.status.success(), "step1 failed: {}", String::from_utf8_lossy(&step1.stderr));

    // Occupy a loopback port so `serve` repeatedly fails to bind while `up` keeps running.
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("occupy port");
    let blocked_port = occupied.local_addr().expect("addr").port();
    env.spawn_up_on_port(blocked_port);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!env.lock_file.exists() || env.wait_for_server_healthy(blocked_port, Duration::from_millis(200)).await.is_err());

    let procs = env.verified_procs();
    assert!(
        !procs.find_matching().is_empty(),
        "expected supervisor process to remain running on blocked port before cleanup"
    );
    drop(env);
    drop(occupied);
    assert!(
        procs.find_matching().is_empty(),
        "failed startup must leave zero orphan supervisor/server processes"
    );
}
