//! Starting, keeping and stopping Droppen on this device.
//!
//! The order of a start, and why:
//!
//! 1. stop a server a crashed earlier run left behind (it would hold the
//!    instance lock) — only if it provably is one ([`sidecar::stop_leftover`]);
//! 2. make sure the instance is the app's own: created by the app (or new) and
//!    held by no other server ([`instance`]); otherwise refuse, touching
//!    nothing;
//! 3. build the `PATH` and look for the AI CLIs;
//! 4. pick the port (last launch's, if free);
//! 5. make sure the app's own account, `droppen-app`, exists, app-internal
//!    (`user add --app`) — **before** the server starts, so the window can sign
//!    in as soon as it answers; a stored login of another name (installs that
//!    named the account after the macOS login name) is replaced by a
//!    `droppen-app` one ([`accounts::ready_login`]); until the instance's
//!    marker records it done, finish removing the accounts an older build's
//!    first start may have inherited from the device, so only the app's can
//!    log in;
//! 6. start the server under the [`Supervisor`];
//! 7. [`Shell::connect`]: wait for it, prove the listener is the child, log in,
//!    check the instance, and hand the login to the windows; once signed in,
//!    remove the replaced login's account, if any ([`Cli::retire`]).
//!
//! The login is defended against a local process that keeps it failing (wrong
//! passwords lock the account for five minutes): at most one server restart
//! (which clears the in-memory lockout) and then at most one new password per
//! app run or per *Try again*, and a bounded number of re-logins; past that the
//! app shows its own page with the reason — never the web app's login page.
//!
//! Every step is logged to `~/Library/Logs/Droppen/desktop.log`, none of them
//! with a secret in it.

mod connect;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use droppen_desktop_core::accounts::{self, Cli, Ensured, APP_ACCOUNT};
use droppen_desktop_core::credentials::{generate_password, Credential, LayeredStore};
use droppen_desktop_core::dirs::ShellDirs;
use droppen_desktop_core::env_path::{self, AiClis};
use droppen_desktop_core::instance::{self, LockState, Ownership};
use droppen_desktop_core::server::{self, ApiError, Login};
use droppen_desktop_core::sidecar::{self, Backoff, Event, PidRecord, Spec, Supervisor};
use droppen_desktop_core::state::ShellState;
// *Open in Browser*'s hand-off: AppleScript on macOS, a page only this user
// can read on Linux.
#[cfg(not(target_os = "linux"))]
use droppen_desktop_core::browser;
use droppen_desktop_core::{port, web, INSTANCE};

#[cfg(target_os = "linux")]
use crate::linux_browser as browser;
use crate::window::MAIN;

/// How long a stop waits for the server after `SIGTERM` before `SIGKILL`.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// Where the start is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Starting (or retrying a start).
    Starting,
    /// Up, logged in, shown.
    Running,
    /// The server died and is being restarted.
    Restarting,
    /// It failed; the message says why, in words for the person using the app.
    Failed(String),
    /// Stopped at quit.
    Stopped,
}

impl Phase {
    /// The name the start-up page reads.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Restarting => "restarting",
            Self::Failed(_) => "failed",
            Self::Stopped => "stopped",
        }
    }
}

/// What the shell needs from the windows and the menu bar.
pub trait Ui: Send + Sync {
    /// The phase changed.
    fn phase(&self, phase: &Phase);
    /// Hand a fresh login to the app's windows ([`web::Handoff`]: the window
    /// that asked goes where it wanted, every other one back to its page). It
    /// carries the token: never log it.
    fn hand_off(&self, login: web::Handoff);
    /// Put the main window back on the app's own start-up page, which shows a
    /// failure with *Try again* — never the web app's login page.
    fn show_start_page(&self);
}

/// The recoveries a login may still spend: reset per app run and per *Try
/// again*, so a local process making logins fail cannot make the app rotate
/// the password (which also revokes every login) or restart the server in a
/// loop.
#[derive(Debug, Clone, Copy)]
struct Budget {
    password_reset: bool,
    lockout_restart: bool,
}

impl Budget {
    const FULL: Self = Self {
        password_reset: true,
        lockout_restart: true,
    };
}

struct Inner {
    phase: Phase,
    supervisor: Option<Supervisor>,
    credential: Option<Credential>,
    token: Option<String>,
    path: String,
    booting: bool,
    boot_thread: Option<std::thread::JoinHandle<()>>,
    /// Set by [`Shell::shutdown`]: a start still in progress must not leave a
    /// server running behind a quitting app.
    quitting: bool,
    /// The port the window was last pointed at.
    shown_port: Option<u16>,
    /// When a login was last handed to the windows.
    handed_off: Option<Instant>,
    budget: Budget,
    /// Set when the server exited because another server holds the instance:
    /// the pid that holder wrote, if any.
    held_by: Option<Option<u32>>,
}

/// The app's hold on its server.
pub struct Shell {
    dirs: ShellDirs,
    sidecar: PathBuf,
    instance_dir: PathBuf,
    store: LayeredStore,
    /// The environment what the app starts gets ([`inherited_env`]).
    inherited: Vec<(String, String)>,
    /// Whether that is not the app's own: an AppImage's, without what its
    /// runtime and AppRun set.
    outside_appimage: bool,
    port: Arc<AtomicU16>,
    nonce: String,
    translocated: bool,
    inner: Mutex<Inner>,
    ui: Box<dyn Ui>,
    /// Held for every login and hand-off, so a restart and a re-login never
    /// race each other into two logins.
    connecting: Mutex<()>,
    /// Serialises read-modify-write updates to `state.json`.
    state_lock: Mutex<()>,
    relogins: Mutex<VecDeque<Instant>>,
    me: Weak<Shell>,
}

/// The environment what the app starts gets (the server, and through it its
/// sessions and terminals), and whether it is not the app's own. In an
/// AppImage, the one from before its runtime and AppRun
/// (`droppen_desktop_core::appimage`): the mount they point into goes when the
/// app quits, and terminals carry on. Anywhere else, the app's.
fn inherited_env() -> (Vec<(String, String)>, bool) {
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(env) = droppen_desktop_core::appimage::outside_this_appimage() {
            let env: Vec<(String, String)> = env
                .into_iter()
                .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
                .collect();
            let mut changed: Vec<String> = std::env::vars()
                .filter(|(name, value)| !env.iter().any(|(kept, as_was)| kept == name && as_was == value))
                .map(|(name, _)| name)
                .collect();
            changed.sort();
            log::info!(
                "the server gets the environment from before the AppImage's AppRun: {} restored or left out ({})",
                changed.len(),
                changed.join(" ")
            );
            return (env, true);
        }
    }
    (std::env::vars().collect(), false)
}

/// The server's environment ([`sidecar::server_env`]). In an end-to-end test
/// build, also the hub its sign-ins go to, from `DROPPEN_DESKTOP_TEST_HUB` (a
/// local hub, the server's `DROPPEN_HUB_DEFAULT`, which the scrub would drop),
/// so signing in to Droppen can be tried end to end without droppen.app.
fn server_env(inherited: &[(String, String)], path: &str, port: u16) -> Vec<(String, String)> {
    #[allow(unused_mut)]
    let mut env = sidecar::server_env(inherited.to_vec(), path, port);
    #[cfg(feature = "e2e")]
    if let Some((_, hub)) = inherited.iter().find(|(name, _)| name == "DROPPEN_DESKTOP_TEST_HUB") {
        // Also what desktop/build.sh finds to tell a test build from a release.
        log::info!("e2e build: the server signs in to the test hub {hub} (DROPPEN_DESKTOP_TEST_HUB)");
        env.push(("DROPPEN_HUB_DEFAULT".into(), hub.clone()));
        env.sort();
    }
    env
}

impl Shell {
    /// A shell for `sidecar` under `dirs`, keeping its credential in `store`.
    pub fn new(dirs: ShellDirs, sidecar: PathBuf, store: LayeredStore, translocated: bool, ui: Box<dyn Ui>) -> Arc<Self> {
        let instance_dir = instance::dir_under(&dirs.home, INSTANCE);
        let (inherited, outside_appimage) = inherited_env();
        Arc::new_cyclic(|me| Self {
            dirs,
            sidecar,
            instance_dir,
            store,
            inherited,
            outside_appimage,
            port: Arc::new(AtomicU16::new(0)),
            nonce: web::new_nonce(),
            translocated,
            inner: Mutex::new(Inner {
                phase: Phase::Starting,
                supervisor: None,
                credential: None,
                token: None,
                path: String::new(),
                booting: false,
                boot_thread: None,
                quitting: false,
                shown_port: None,
                handed_off: None,
                budget: Budget::FULL,
                held_by: None,
            }),
            ui,
            connecting: Mutex::new(()),
            state_lock: Mutex::new(()),
            relogins: Mutex::new(VecDeque::new()),
            me: me.clone(),
        })
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// This launch's nonce, which the window's init script is built with.
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// Whether macOS runs the app from an App Translocation copy.
    pub fn translocated(&self) -> bool {
        self.translocated
    }

    /// The window's login, once there is one (the sign-in watch asks the
    /// server with it). Never log it.
    pub fn login_token(&self) -> Option<String> {
        self.inner().token.clone()
    }

    /// The server's port, once it has one.
    pub fn port(&self) -> Option<u16> {
        Some(self.port.load(Ordering::SeqCst)).filter(|port| *port != 0)
    }

    /// A window finished loading the web app on `port`: if that is the
    /// server's port, keep it for the next launch (`state.json`). Only now —
    /// the page on the new origin has the login — is a moved port worth the
    /// old origin's local storage.
    pub fn loaded_on(&self, port: u16) {
        if self.port() != Some(port) {
            return;
        }
        let _guard = self.state_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match ShellState::remember_port(&self.dirs.state_file(), port) {
            Ok(true) => log::info!("port {port} kept for the next launch"),
            Ok(false) => {}
            Err(error) => log::warn!("cannot save the app state: {error}"),
        }
    }

    /// The phase right now.
    pub fn phase(&self) -> Phase {
        self.inner().phase.clone()
    }

    /// The running server's pid.
    pub fn server_pid(&self) -> Option<u32> {
        self.inner().supervisor.as_ref().and_then(Supervisor::pid)
    }

    /// The app's log directory.
    pub fn logs_dir(&self) -> PathBuf {
        self.dirs.logs.clone()
    }

    fn set_phase(&self, phase: Phase) {
        {
            let mut inner = self.inner();
            if inner.phase == phase {
                return;
            }
            inner.phase = phase.clone();
        }
        log::info!("phase: {}", phase.name());
        self.ui.phase(&phase);
    }

    fn fail(&self, message: String) {
        log::error!("{message}");
        // Stop supervision on terminal failure so a broken server is not restarted behind the error page; *Try again* starts fresh.
        let supervisor = {
            let mut inner = self.inner();
            if inner.quitting {
                None
            } else {
                inner.supervisor.take()
            }
        };
        if let Some(supervisor) = supervisor {
            let pid = supervisor.pid();
            let stopped = supervisor.stop(STOP_GRACE);
            log::info!("stopped server after failure: {stopped:?} (pid {pid:?})");
            if let Some(pid) = pid {
                PidRecord::clear(&self.dirs.pid_file(), pid);
            }
        }
        self.set_phase(Phase::Failed(message));
        self.ui.show_start_page();
    }

    /// Start, or start again after *Try again*, on a thread of its own. Gives
    /// the login back its recoveries. A second call while one runs does nothing.
    pub fn boot(&self) {
        let Some(shell) = self.me.upgrade() else { return };
        let mut inner = self.inner();
        if inner.booting || inner.quitting {
            return;
        }
        inner.booting = true;
        inner.budget = Budget::FULL;
        inner.held_by = None;
        let handle = std::thread::Builder::new()
            .name("droppen-boot".into())
            .spawn(move || {
                shell.set_phase(Phase::Starting);
                let outcome = shell.try_boot();
                let quitting = {
                    let mut inner = shell.inner();
                    inner.booting = false;
                    inner.quitting
                };
                if quitting {
                    return;
                }
                match outcome {
                    Ok(()) => shell.set_phase(Phase::Running),
                    Err(error) => shell.fail(error),
                }
            })
            .expect("spawn the boot thread");
        let _previous = inner.boot_thread.replace(handle);
    }

    fn try_boot(&self) -> Result<(), String> {
        self.dirs
            .create()
            .map_err(|error| format!("Droppen could not create its folders: {error}"))?;
        if !self.sidecar.is_file() {
            return Err(format!(
                "The Droppen server is missing from the app ({}). Reinstall Droppen.",
                self.sidecar.display()
            ));
        }
        // A retry first lets go of what the failed attempt started. Taken out
        // before the stop, which waits for the supervisor's thread: an `if let`
        // on `inner()` would hold the lock through it, and the thread's events
        // take that lock.
        let previous = self.inner().supervisor.take();
        if let Some(supervisor) = previous {
            let pid = supervisor.pid();
            log::info!("stopping the previous attempt's server: {:?}", supervisor.stop(STOP_GRACE));
            if let Some(pid) = pid {
                PidRecord::clear(&self.dirs.pid_file(), pid);
            }
        }
        match sidecar::stop_leftover(&self.dirs.pid_file(), &self.instance_dir, STOP_GRACE) {
            sidecar::Leftover::None => {}
            other => log::warn!("a server from an earlier run: {other:?}"),
        }

        // The instance must be the app's own before anything touches it.
        let existing_instance = match instance::ownership(&self.instance_dir) {
            Ownership::NotOurs => {
                return Err(format!(
                    "This device already has a Droppen server instance called \"{INSTANCE}\" that the Droppen app did not create ({}). \
                     The app leaves it alone. Rename or remove that folder if it is not needed, then try again.",
                    self.instance_dir.display()
                ))
            }
            Ownership::Ours => true,
            Ownership::New => {
                instance::claim_new(&self.instance_dir).map_err(|error| format!("Droppen could not create its server folder: {error}"))?;
                log::info!("created instance {INSTANCE} at {}", self.instance_dir.display());
                false
            }
        };
        match instance::lock_state(&self.instance_dir) {
            Ok(LockState::Free) => {}
            Ok(LockState::Held(holder)) => return Err(held_message(holder)),
            Err(error) => return Err(format!("Droppen could not check its server's lock: {error}")),
        }

        let state_file = self.dirs.state_file();
        let saved_state = {
            let _guard = self.state_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            ShellState::load(&state_file)
        };

        // PATH, once per start: reuse the cached login-shell PATH immediately
        // when available and refresh it in the background for the next start,
        // avoiding blocking cold launch on slow interactive shell rc files.
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|shell| shell.starts_with('/'))
            .unwrap_or_else(default_shell);
        // In an AppImage, in the environment the server gets: the login
        // shell's PATH starts from AppRun's otherwise, which puts the mount's
        // folders first.
        let cached_login_path = (!self.outside_appimage)
            .then(|| {
                (saved_state.shell_path_shell.as_deref() == Some(shell.as_str()))
                    .then(|| saved_state.shell_path.clone())
                    .flatten()
            })
            .flatten();
        let login_path = if let Some(cached) = cached_login_path {
            if let Some(me) = self.me.upgrade() {
                let shell_bg = shell.clone();
                let home_bg = self.dirs.home.clone();
                let state_bg = state_file.clone();
                let _ = std::thread::Builder::new().name("droppen-path-refresh".into()).spawn(move || {
                    if let Some(fresh) = env_path::login_shell_path(std::path::Path::new(&shell_bg), &home_bg, None, Duration::from_secs(5)) {
                        let _guard = me.state_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        if let Err(error) = ShellState::remember_shell_path(&state_bg, &shell_bg, &fresh) {
                            log::warn!("cannot save cached shell PATH: {error}");
                        }
                    }
                });
            }
            Some(cached)
        } else {
            let login_env = self.outside_appimage.then_some(self.inherited.as_slice());
            let probed = env_path::login_shell_path(std::path::Path::new(&shell), &self.dirs.home, login_env, Duration::from_secs(5));
            if let Some(ref fresh) = probed {
                if !self.outside_appimage {
                    let _guard = self.state_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Err(error) = ShellState::remember_shell_path(&state_file, &shell, fresh) {
                        log::warn!("cannot save cached shell PATH: {error}");
                    }
                }
            } else {
                log::warn!("could not read the login shell's PATH ({shell}); using the standard directories only");
            }
            probed
        };
        let path = env_path::build(&self.dirs.home, login_path.as_deref());
        let clis = AiClis::on(&path);
        log::info!(
            "PATH has {} directories; claude: {}; codex: {}",
            path.split(':').count(),
            clis.claude
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not found".into()),
            clis.codex
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not found".into()),
        );

        // The port: last launch's while it is free (asked again for a few
        // seconds if it is taken). A new one is kept only once the window has
        // loaded on it ([`Shell::loaded_on`]): until then the old port's origin
        // holds the login and the device keys, and a start that fails must go
        // back to it next time.
        let saved = saved_state.port;
        let port = port::pick(saved, &self.dirs.support).map_err(|error| format!("Droppen found no free port for its server: {error}"))?;
        if saved != Some(port) {
            log::info!("port {port} (was {saved:?}; kept once the window loads on it)");
        } else {
            log::info!("port {port}");
        }
        self.port.store(port, Ordering::SeqCst);

        if self.inner().quitting {
            return Err("Droppen is quitting.".into());
        }

        // The account, before the server is ever up. When the instance already
        // exists and the keychain already holds `APP_ACCOUNT`'s credential,
        // skip spawning an extra `droppen-server user list --app` child process:
        // `login_recovering` falls back to `cli.ensure` if the server refuses.
        let (stored, found) = self.store.load();
        match &stored {
            Some(credential) => log::info!("using the stored login for {} ({found:?})", credential.username),
            None => log::info!("no stored login ({found:?}): making the app's account"),
        }
        let credential = match stored {
            Some(credential) if existing_instance && credential.username == APP_ACCOUNT => credential,
            other => {
                let cli = self.cli(&path, port);
                let ready = accounts::ready_login(&cli, other, |credential| {
                    self.store
                        .save(credential)
                        .map_err(|error| format!("Droppen could not keep its login: {error}"))
                })?;
                match ready.kept_in {
                    Some(kind) => log::info!("account {APP_ACCOUNT} {:?}, password kept in the {kind}", ready.ensured),
                    None if ready.ensured != Ensured::Existed => log::info!("account {APP_ACCOUNT}: {:?}", ready.ensured),
                    None => {}
                }
                ready.credential
            }
        };
        if self.inner().quitting {
            return Err("Droppen is quitting.".into());
        }

        {
            let mut inner = self.inner();
            if inner.quitting {
                return Err("Droppen is quitting.".into());
            }
            inner.path = path.clone();
            inner.credential = Some(credential);
        }
        // Whatever an earlier server wrote must not vouch for this one.
        instance::forget_port(&self.instance_dir);
        let supervisor = self.start_supervisor(path);
        {
            let mut inner = self.inner();
            if inner.quitting {
                drop(inner);
                log::info!("quitting during the start: {:?}", supervisor.stop(STOP_GRACE));
                return Err("Droppen is quitting.".into());
            }
            inner.supervisor = Some(supervisor);
        }
        self.connect("/", MAIN)
    }

    fn cli(&self, path: &str, port: u16) -> Cli {
        Cli {
            program: self.sidecar.clone(),
            env: server_env(&self.inherited, path, port),
            cwd: self.dirs.home.clone(),
            instance: INSTANCE.into(),
            log: Some(self.dirs.server_log()),
        }
    }

    fn start_supervisor(&self, path: String) -> Supervisor {
        let sidecar_path = self.sidecar.clone();
        let inherited = self.inherited.clone();
        let home = self.dirs.home.clone();
        let log = self.dirs.server_log();
        let instance_dir = self.instance_dir.clone();
        let support = self.dirs.support.clone();
        let port = Arc::clone(&self.port);
        let next_spec = move |attempt: u32| {
            let mut current = port.load(Ordering::SeqCst);
            // A restart keeps the port unless something else has taken it.
            if attempt > 0 && !port::is_free(current) {
                match port::choose(&support) {
                    Ok(fresh) => {
                        // Kept once the window loads on it (`Shell::loaded_on`).
                        log::warn!("port {current} is taken; moving the server to {fresh}");
                        current = fresh;
                        port.store(fresh, Ordering::SeqCst);
                    }
                    Err(error) => log::error!("no free port: {error}"),
                }
            }
            instance::forget_port(&instance_dir);
            Spec {
                program: sidecar_path.clone(),
                args: vec!["serve".into()],
                env: server_env(&inherited, &path, current),
                cwd: home.clone(),
                log: Some(log.clone()),
            }
        };
        let me = self.me.clone();
        Supervisor::start(next_spec, Backoff::default(), move |event| {
            if let Some(shell) = me.upgrade() {
                shell.on_event(event);
            }
        })
    }

    fn on_event(&self, event: Event) {
        match event {
            Event::Started { pid, attempt } => {
                let port = self.port().unwrap_or_default();
                log::info!("server started: pid {pid}, port {port}, start #{}", attempt + 1);
                let record = PidRecord {
                    pid,
                    exe: self.sidecar.clone(),
                    port,
                };
                if let Err(error) = record.save(&self.dirs.pid_file()) {
                    log::warn!("cannot record the server pid: {error}");
                }
                if attempt > 0 {
                    self.after_restart(port);
                }
            }
            Event::Exited {
                pid,
                code,
                signal,
                requested,
            } => {
                PidRecord::clear(&self.dirs.pid_file(), pid);
                if code == Some(sidecar::INSTANCE_HELD_EXIT) {
                    let holder = instance::recorded_holder(&self.instance_dir);
                    log::warn!("server {pid} found instance {INSTANCE} held by another server (pid {holder:?})");
                    self.inner().held_by = Some(holder);
                } else if requested {
                    log::info!("server stopped: pid {pid}, code {code:?}, signal {signal:?}");
                } else {
                    log::warn!("server exited: pid {pid}, code {code:?}, signal {signal:?}");
                }
                if !requested && self.phase() == Phase::Running {
                    self.set_phase(Phase::Restarting);
                }
            }
            Event::SpawnFailed { error } => log::error!("cannot start the server: {error}"),
            Event::Restarting { after } => log::info!("restarting the server in {after:?}"),
        }
    }

    /// A restarted server keeps its accounts and logins (they are in its
    /// database), so the window's token still works and the web app reconnects
    /// by itself — unless the window has nothing to show yet (the start failed,
    /// or never got a login) or the port, and with it the web app's origin,
    /// moved. Then the shell connects again.
    fn after_restart(&self, port: u16) {
        let Some(shell) = self.me.upgrade() else { return };
        std::thread::spawn(move || {
            let healthy = server::wait_healthy(port, Instant::now() + Duration::from_secs(60), || shell.server_running());
            if let Err(error) = healthy {
                log::warn!("restarted server is not answering yet: {error}");
                return;
            }
            // A start or a re-login in progress handles this server itself.
            let Ok(guard) = shell.connecting.try_lock() else { return };
            let (needs_login, booting, quitting) = {
                let inner = shell.inner();
                let failed = matches!(inner.phase, Phase::Failed(_));
                (
                    needs_login(inner.token.is_some(), failed, inner.shown_port, port),
                    inner.booting,
                    inner.quitting,
                )
            };
            if booting || quitting {
                return;
            }
            if !needs_login {
                log::info!("server back on port {port}");
                shell.inner().held_by = None;
                shell.set_phase(Phase::Running);
                return;
            }
            if !shell.count_relogin() {
                shell.fail(format!(
                    "Droppen keeps restarting and losing its sign-in on this device ({RELOGINS} times in {} minutes), so it stopped signing in \
                     again by itself. Try again; if it keeps happening, quit Droppen and open it again.",
                    RELOGIN_WINDOW.as_secs() / 60
                ));
                return;
            }
            log::info!("server back on port {port}; logging in again");
            match shell.connect_locked(&guard, "/", MAIN) {
                Ok(()) => shell.set_phase(Phase::Running),
                Err(error) => shell.fail(error),
            }
        });
    }

    fn server_running(&self) -> bool {
        self.inner().supervisor.as_ref().is_some_and(Supervisor::is_running)
    }

    /// *Try again* on the app's page.
    pub fn retry(&self) {
        if matches!(self.phase(), Phase::Failed(_)) {
            log::info!("trying again");
            self.relogins.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clear();
            self.boot();
        }
    }

    /// Stop everything, at quit: revoke the app's login, stop the server
    /// (`SIGTERM`, then `SIGKILL` after the grace period), join any in-flight
    /// boot thread so no server can start behind a quitting app, and forget its pid.
    pub fn shutdown(&self) {
        let (supervisor, token, boot_thread) = {
            let mut inner = self.inner();
            inner.quitting = true;
            (inner.supervisor.take(), inner.token.take(), inner.boot_thread.take())
        };
        if let (Some(token), Some(port)) = (token, self.port()) {
            match server::logout(port, &token) {
                Ok(()) => log::info!("logged out"),
                Err(error) => log::warn!("logout at quit: {error}"),
            }
        }
        if let Some(supervisor) = supervisor {
            let pid = supervisor.pid();
            let stopped = supervisor.stop(STOP_GRACE);
            log::info!("server stopped at quit: {stopped:?} (pid {pid:?})");
            if let Some(pid) = pid {
                PidRecord::clear(&self.dirs.pid_file(), pid);
            }
        }
        if let Some(handle) = boot_thread {
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
        let late = self.inner().supervisor.take();
        if let Some(supervisor) = late {
            let pid = supervisor.pid();
            let stopped = supervisor.stop(STOP_GRACE);
            log::info!("late server stopped at quit: {stopped:?} (pid {pid:?})");
            if let Some(pid) = pid {
                PidRecord::clear(&self.dirs.pid_file(), pid);
            }
        }
        self.set_phase(Phase::Stopped);
    }
}

fn default_shell() -> String {
    #[cfg(target_os = "macos")]
    {
        "/bin/zsh".into()
    }
    #[cfg(not(target_os = "macos"))]
    {
        if std::path::Path::new("/bin/bash").is_file() {
            "/bin/bash".into()
        } else {
            "/bin/sh".into()
        }
    }
}

/// Whether a server that came back on `port` needs a fresh login and hand-off:
/// the window has no login (`has_token` false), the start failed, or the
/// window shows another port (another origin) than the server's.
fn needs_login(has_token: bool, failed: bool, shown_port: Option<u16>, port: u16) -> bool {
    !has_token || failed || shown_port != Some(port)
}

/// What to tell the person when another server holds the app's instance.
fn held_message(holder: Option<u32>) -> String {
    let who = holder.map(|pid| format!(" (pid {pid})")).unwrap_or_default();
    format!("Another Droppen server{who} is already running the app's instance \"{INSTANCE}\" on this device. Quit it, then try again.")
}

#[cfg(test)]
mod tests;
