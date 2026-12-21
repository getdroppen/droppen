//! Connecting the desktop shell to its local server: waiting for the child
//! process to answer, signing in with bounded recovery, re-logging in after a
//! restart or revoked session, and handing off one-time sign-ins for *Open in
//! Browser*.

use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use droppen_desktop_core::accounts::Cli;
use droppen_desktop_core::credentials::{generate_password, Credential};
use droppen_desktop_core::instance;
use droppen_desktop_core::server::{self, ApiError, Login};
// *Open in Browser*'s hand-off: AppleScript on macOS, a page only this user
// can read on Linux.
#[cfg(not(target_os = "linux"))]
use droppen_desktop_core::browser;
use droppen_desktop_core::{web, INSTANCE};

#[cfg(target_os = "linux")]
use crate::linux_browser as browser;

use super::{held_message, Budget, Phase, Shell};

/// How long a start may take, all retries included, before it is a failure.
const START_DEADLINE: Duration = Duration::from_secs(120);

/// At most this many re-logins in [`RELOGIN_WINDOW`]; past it the app shows its
/// own error page instead of logging in again.
pub(super) const RELOGINS: usize = 5;
pub(super) const RELOGIN_WINDOW: Duration = Duration::from_secs(600);

/// Why a login could not be had.
enum LoginFailure {
    /// Worth trying again in a moment (the server is restarting, say).
    Transient(String),
    /// Not without a person: shown on the app's own page.
    Fatal(String),
}

/// What *Open in Browser* did ([`Shell::open_in_browser`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opening {
    /// The browser has the page, signed in (or, in the end-to-end build, the
    /// log says it would).
    Done,
    /// The instance has a user account: open its plain page, the login page,
    /// on this port.
    PlainPage(u16),
}

impl Shell {
    /// Log in and hand the login to the windows: `asking` (a window's label) at
    /// `next`, every other window at the page it shows.
    pub(super) fn connect(&self, next: &str, asking: &str) -> Result<(), String> {
        let guard = self.connecting.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.connect_locked(&guard, next, asking)
    }

    pub(super) fn connect_locked(&self, _guard: &MutexGuard<'_, ()>, next: &str, asking: &str) -> Result<(), String> {
        let deadline = Instant::now() + START_DEADLINE;
        let mut last = String::from("the server did not start");
        let (port, login) = loop {
            if Instant::now() >= deadline {
                return Err(format!("Droppen did not come up within {}s: {last}", START_DEADLINE.as_secs()));
            }
            {
                let inner = self.inner();
                if inner.quitting {
                    return Err("Droppen is quitting.".into());
                }
                if let Some(holder) = inner.held_by {
                    return Err(held_message(holder));
                }
            }
            let Some(port) = self.port() else {
                return Err("Droppen has no port for its server.".into());
            };
            let attempt_deadline = (Instant::now() + Duration::from_secs(30)).min(deadline);
            if let Err(error) = server::wait_healthy(port, attempt_deadline, || self.server_running()) {
                last = error.to_string();
                // The supervisor restarts a server that died; give it the time.
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
            if !self.wait_until_ours(port, Duration::from_secs(5)) {
                last = format!("the server on port {port} could not be shown to be the app's own");
                log::warn!("{last}; not sending it the password");
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            match self.login_recovering(port) {
                Ok((port, login)) => break (port, login),
                Err(LoginFailure::Fatal(message)) => return Err(message),
                Err(LoginFailure::Transient(why)) => {
                    last = why;
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        };
        // The port can move under a restart; ask the one the login was made on.
        match server::instance(port, &login.token) {
            Ok(instance) if instance == INSTANCE => {}
            other => {
                let _ = server::logout(port, &login.token);
                return Err(match other {
                    Ok(instance) => format!("The server on port {port} is instance \"{instance}\", not the app's. The app logged out of it."),
                    Err(error) => format!("Droppen could not confirm its server: {error}"),
                });
            }
        }
        log::info!("logged in as {} on port {port}; token expires {}", login.username, login.expires_at);
        let (superseded, entry) = {
            let mut inner = self.inner();
            let superseded = inner.token.replace(login.token.clone()).filter(|old| *old != login.token);
            inner.shown_port = Some(port);
            inner.held_by = None;
            let entry = web::Entry {
                nonce: self.nonce.clone(),
                translocated: self.translocated,
            };
            (superseded, entry)
        };
        if let Some(old) = superseded {
            // The login this one replaces is of no use to anyone now.
            match server::logout(port, &old) {
                Ok(()) => log::info!("revoked the login this one replaces"),
                Err(error) => log::warn!("could not revoke the replaced login: {error}"),
            }
        }
        self.ui.hand_off(web::Handoff::new(port, &login.token, entry, asking, next));
        self.inner().handed_off = Some(Instant::now());
        Ok(())
    }

    /// *Open in Browser*: the page in this device's default browser, signed in
    /// with a one-time token while the instance has no user account
    /// ([`Opening::Done`]), or the plain page — its login page — once it has one
    /// ([`Opening::PlainPage`]). The token is asked for with the window's own
    /// login (`POST /api/auth/local-open/grant`, [`server::local_open_grant`]):
    /// the server's control socket, which any process of this user could ask,
    /// opens nothing on the app's instance. It goes to the browser on
    /// `osascript`'s standard input, or on Linux in a page only this user can
    /// read ([`browser::open_secret`]) — on no command line, in no log.
    /// Blocking: call it off the main thread. On failure, why, and the port
    /// for opening the plain page instead.
    pub fn open_in_browser(&self) -> Result<Opening, (String, Option<u16>)> {
        let Some(port) = self.port() else {
            return Err(("the server has no port yet".into(), None));
        };
        if !self.server_running() {
            return Err(("the server is not running".into(), Some(port)));
        }
        let Some(login) = self.login_token() else {
            return Err(("the window is not signed in yet".into(), Some(port)));
        };
        // Where there is no way to hand the browser a sign-in, none is even
        // asked for.
        if cfg!(not(any(target_os = "macos", target_os = "linux"))) {
            return Err(("this platform cannot hand the browser a sign-in".into(), Some(port)));
        }
        // The end-to-end build opens no browser: it says what it would have done.
        let e2e = cfg!(feature = "e2e");
        // A window login the server no longer takes (expired, revoked) is made
        // again — every window back to the page it shows — and asked once more.
        let grant = server::grant_signing_in_again(&login, |token| server::local_open_grant(port, token), || {
            self.sign_in_again()?;
            self.login_token().ok_or_else(|| "the window is not signed in".to_string())
        });
        match grant {
            Ok(Some(token)) => {
                if e2e {
                    log::info!("would open the page in the browser with a one-time sign-in (e2e build: not opened)");
                    return Ok(Opening::Done);
                }
                // What goes wrong is logged: never with the token in it.
                browser::open_secret(&server::signed_in_page(port, &token))
                    .map_err(|why| (droppen_desktop_core::browser::without_secret(why, &token), Some(port)))?;
                log::info!("opened the page in the browser, signed in as this device's owner");
                Ok(Opening::Done)
            }
            Ok(None) => {
                if e2e {
                    log::info!("would open the page in the browser at its login page (e2e build: not opened)");
                    return Ok(Opening::Done);
                }
                log::info!("the instance has an account: opening its login page in the browser");
                Ok(Opening::PlainPage(port))
            }
            Err(why) => Err((why, Some(port))),
        }
    }

    /// Sign the windows in again, each back to the page it shows, for
    /// something the app asks its server with the window's login and the
    /// server no longer takes. Counted with the windows' own re-logins
    /// ([`RELOGINS`]).
    fn sign_in_again(&self) -> Result<(), String> {
        let guard = self.connecting.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.count_relogin() {
            return Err(format!("signed in again {RELOGINS} times in {} minutes already", RELOGIN_WINDOW.as_secs() / 60));
        }
        // No window is the asking one: each goes back to the page it shows.
        self.connect_locked(&guard, "/", "")?;
        log::info!("logged in again (for Open in Browser)");
        self.set_phase(Phase::Running);
        Ok(())
    }

    /// Whether the server on `port` is provably the supervised child: the
    /// instance's lock holder and recorded port say so ([`instance::serves_on`]).
    /// Waits a moment, since the port file is written just after the bind.
    fn wait_until_ours(&self, port: u16, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(pid) = self.server_pid() {
                if instance::serves_on(&self.instance_dir, pid, port) {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Log in with the stored password, spending the recoveries a refusal
    /// allows: one server restart (which clears a lockout, kept in memory by
    /// the server), then one new password. Returns the port the login actually
    /// succeeded on (a restart may move the server to a new port).
    fn login_recovering(&self, port: u16) -> Result<(u16, Login), LoginFailure> {
        let credential = self
            .inner()
            .credential
            .clone()
            .ok_or_else(|| LoginFailure::Fatal("Droppen has no login for its server yet.".into()))?;
        match server::login(port, &credential.username, &credential.password) {
            Ok(login) => return Ok((port, login)),
            Err(ApiError::Refused) => log::warn!("the server refused the stored login"),
            Err(error) => return Err(LoginFailure::Transient(error.to_string())),
        }

        // The harmless recovery first: a restart clears a lockout (the
        // server keeps it in memory) and changes nothing else. Only if the
        // password itself is wrong does the app make a new one — which also
        // revokes every login of the account.
        let mut active_port = port;
        if self.spend(|budget| &mut budget.lockout_restart) {
            log::warn!("restarting the server to clear a lockout (once per run)");
            let Some(restarted_port) = self.restart_server(Duration::from_secs(60)) else {
                return Err(LoginFailure::Transient("the server did not come back after the restart".into()));
            };
            active_port = restarted_port;
            match server::login(active_port, &credential.username, &credential.password) {
                Ok(login) => return Ok((active_port, login)),
                Err(ApiError::Refused) => log::warn!("refused after a restart too: the stored password is probably not the account's"),
                Err(error) => return Err(LoginFailure::Transient(error.to_string())),
            }
        }

        if self.spend(|budget| &mut budget.password_reset) {
            log::warn!("setting a new password for {} (once per run)", credential.username);
            let path = self.inner().path.clone();
            let port = self.port().unwrap_or(active_port);
            let credential = self
                .reset_password(&credential.username, &self.cli(&path, port))
                .map_err(LoginFailure::Fatal)?;
            match server::login(port, &credential.username, &credential.password) {
                Ok(login) => return Ok((port, login)),
                Err(ApiError::Refused) => log::error!("the new password was refused too"),
                Err(error) => return Err(LoginFailure::Transient(error.to_string())),
            }
        }

        Err(LoginFailure::Fatal(
            "Droppen could not sign in to its own server on this device: it refused the app's login, even after a restart and \
             a new password. Something on this device may be trying passwords. Try again; if it keeps happening, quit Droppen \
             and open it again."
                .into(),
        ))
    }

    /// Take one recovery out of the budget, if it is still there.
    fn spend(&self, which: impl Fn(&mut Budget) -> &mut bool) -> bool {
        let mut inner = self.inner();
        let left = which(&mut inner.budget);
        std::mem::replace(left, false)
    }

    /// Restart the server and wait until a new, provably own child answers.
    /// The port it came back on, or `None`.
    fn restart_server(&self, wait: Duration) -> Option<u16> {
        let old = self.server_pid();
        if let Some(supervisor) = self.inner().supervisor.as_ref() {
            supervisor.restart();
        }
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            if let (Some(pid), Some(port)) = (self.server_pid(), self.port()) {
                if Some(pid) != old
                    && server::wait_healthy(port, (Instant::now() + Duration::from_secs(5)).min(deadline), || self.server_running()).is_ok()
                    && self.wait_until_ours(port, Duration::from_secs(5))
                {
                    return Some(port);
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        None
    }

    fn reset_password(&self, username: &str, cli: &Cli) -> Result<Credential, String> {
        let credential = Credential {
            username: username.to_string(),
            password: generate_password().map_err(|error| format!("Droppen could not make a password: {error}"))?,
        };
        cli.ensure(&credential, true)?;
        let kind = self
            .store
            .save(&credential)
            .map_err(|error| format!("Droppen could not keep its login: {error}"))?;
        log::info!("new password for {username} kept in the {kind}");
        self.inner().credential = Some(credential.clone());
        Ok(credential)
    }

    /// The web app in the window labelled `asking` went to its login page
    /// (logged out, its token expired or was revoked): log in again, send that
    /// window where it wanted to go, and every other window back to its page
    /// with the same login — they all had the one just lost. The login page
    /// itself is never shown; past [`RELOGINS`] in [`RELOGIN_WINDOW`] the app's
    /// own page explains instead.
    ///
    /// Windows that find the same dead login at once all ask; the first is
    /// answered with a login for every window, and the ones asked for before it
    /// was handed out are left at that.
    pub fn relogin(&self, next: String, asking: String) {
        let asked = Instant::now();
        let Some(shell) = self.me.upgrade() else { return };
        std::thread::spawn(move || {
            let guard = shell.connecting.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let handed_off = shell.inner().handed_off;
            if handed_off_since(handed_off, asked) {
                log::info!("window {asking} asked for a login that reached every window since; not logging in again");
                return;
            }
            if !shell.count_relogin() {
                shell.fail(format!(
                    "Droppen keeps losing its sign-in on this device ({RELOGINS} times in {} minutes), so it stopped signing in \
                     again by itself. Try again; if it keeps happening, quit Droppen and open it again.",
                    RELOGIN_WINDOW.as_secs() / 60
                ));
                return;
            }
            match shell.connect_locked(&guard, &next, &asking) {
                Ok(()) => {
                    log::info!("logged in again (asked by window {asking})");
                    shell.set_phase(Phase::Running);
                }
                Err(error) => shell.fail(error),
            }
        });
    }

    /// Count one re-login; `false` once [`RELOGINS`] were made in
    /// [`RELOGIN_WINDOW`].
    pub(super) fn count_relogin(&self) -> bool {
        let mut recent = self.relogins.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        while recent.front().is_some_and(|at| now.duration_since(*at) > RELOGIN_WINDOW) {
            recent.pop_front();
        }
        if recent.len() >= RELOGINS {
            return false;
        }
        recent.push_back(now);
        true
    }
}

/// Whether a login was handed to every window after a window asked for one
/// at `asked` — which then has it already.
pub(super) fn handed_off_since(handed_off: Option<Instant>, asked: Instant) -> bool {
    handed_off.is_some_and(|at| at > asked)
}
