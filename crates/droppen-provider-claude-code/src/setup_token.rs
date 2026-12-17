//! `claude setup-token`, captured off a pty.
//!
//! Port of the former TypeScript server's `setup-token.ts` plus the two routes
//! that drive it in its `app.ts`.
//!
//! `claude setup-token` is an OAuth dance: the CLI prints an authorization URL,
//! the user authorizes it and pastes the code back, and the CLI finally prints a
//! long-lived token. There is no machine-readable output and no file to read, so
//! the token is taken the only way it is offered — off the terminal's own byte
//! stream — verified against Anthropic, and handed to the accounts store.
//!
//! The token it mints carries the `user:inference` scope only. It can run
//! sessions but cannot read usage; that needs the separate `claude auth login`
//! in [`super::usage_login`].
//!
//! # Nothing opens a browser
//!
//! The CLI's first move is to run the platform's browser opener (`open` on
//! macOS, `xdg-open` elsewhere) on a URL whose redirect goes to a `localhost`
//! port *on this server's machine*. For a remote-hand reached from a phone that
//! is not merely useless, it is a window opening on somebody else's desktop. So
//! the wizard's `PATH` is prefixed with a directory of no-op openers
//! ([`stub_browser_openers`]) and its `BROWSER` points at one of them: the
//! attempt succeeds, silently, and does nothing.
//!
//! The CLI then falls back to printing the URL it *meant* to open — the
//! `code=true` variant, whose redirect shows the user a code to copy. That URL
//! is scraped off the stream ([`find_auth_url`]) and reported to the browser,
//! which shows it as copyable text; the code comes back through
//! [`submit_setup_token_code`] and is typed into the pty.
//!
//! The one exception is the desktop app asking its own server from this very
//! device ([`AppWindow::app_caller`](droppen_http::app_window::AppWindow::app_caller)):
//! there the browser the CLI opens *is* the user's, so the stubs are left out
//! and the authorization page simply opens. The URL is still scraped and shown,
//! as the fallback for a browser that did not come up.
//!
//! # Wrapped output
//!
//! The CLI hard-wraps at the terminal width — which used to be the pty's width,
//! which the attached browser set to whatever its pane happened to be. A
//! ~108-character token printed into a 101-column terminal arrives as two lines,
//! and a scanner that stops at the first line stores 101 characters of a token:
//! a credential that looks entirely plausible and 401s on every request.
//!
//! Three things now stand between that and the store, in order of how much they
//! are relied on. The pty's width is pinned wide ([`WIZARD_SIZE`]) and no client
//! can narrow it, so nothing the wizard prints reaches a margin. The scanners
//! rejoin runs across a line break anyway ([`scanner::wrapped_segments`]), for a CLI that
//! wraps to something narrower than its terminal. And because a rejoin cannot be
//! told from a hint printed on the next line, the token scanner reports *both*
//! readings and [`droppen_accounts::verify`] puts the question to Anthropic rather than
//! guessing.
//!
//! # Shape
//!
//! The TypeScript queues the capture and the exit cleanup behind one promise
//! chain, because both mutate the same record from the node event loop. Here the
//! two pty hooks are plain synchronous callbacks that can fire from different
//! threads, so they only *report*: each sends an [`Event`] down an unbounded
//! channel, and one task per capture ([`run_capture`]) consumes it in order and
//! owns every mutation. That is the same serialization, expressed as ownership
//! rather than as a promise chain.
//!
//! [`run_capture`]: TokenWizardState::run_capture

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, State, WithStatus};
use tokio::sync::mpsc;

use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath};
use droppen_http::app_window::AppWindow;
use droppen_http::SendResult;
use droppen_base::process_env::{claude_env, clean_env_bare, resolve_on_path};
use droppen_workbench::terminals::{CreateSpec, Registry};
use droppen_instance::paths::Paths;

use droppen_accounts::store::{AccountError, AccountKind, AccountPatch, AccountProvider, AccountsStore, Credential};
use droppen_accounts::verify::Verdict;
use droppen_accounts::AccountInputExt;

mod scanner;
mod state;

pub use scanner::{find_auth_url, TokenMatch, TokenScanner};
pub use state::{
    Captures, SetupTokenCode, SetupTokenError, SetupTokenStart, SetupTokenStarted, SetupTokenState, SetupTokenStatus, Target,
};

/// How long a finished capture stays pollable.
const EXPIRY: Duration = Duration::from_secs(60 * 60);
/// Long enough for the CLI to print its closing hint and exit by itself.
const CAPTURE_GRACE: Duration = Duration::from_secs(1);

/// The wizard's pty size: opened this wide, and not narrowable by any client.
///
/// This is the *first* of the defences against a wrapped token, and the one that
/// stops the problem happening: the CLI hard-wraps at the terminal width, and at
/// 400 columns neither the token (~110 characters) nor the authorization URL
/// (~330) reaches the margin. The rejoining below is the second defence, for a
/// CLI that wraps to something narrower than its terminal.
const WIZARD_SIZE: (u16, u16) = (400, 40);

// ----------------------------------------------------------- browser openers

/// Every name a "please open this URL" call might reach for.
///
/// A `PATH` shadow, so it covers a call by *name* — which is what every
/// launcher library actually does. It does not cover an absolute path
/// (`/usr/bin/open`) or a direct syscall, and cannot: those would need a
/// sandbox, not an environment variable. That is an accepted limit. The CLI
/// today calls the bare name, and if a future one stops doing so the fallback it
/// already prints — the URL, on screen — is what this flow reads anyway.
const BROWSER_OPENERS: [&str; 18] = [
    "open",
    "xdg-open",
    "gnome-open",
    "kde-open",
    "gio",
    "wslview",
    "termux-open-url",
    "x-www-browser",
    "www-browser",
    "sensible-browser",
    "firefox",
    "google-chrome",
    "chrome",
    "chromium",
    "chromium-browser",
    "microsoft-edge",
    "brave",
    "opera",
];

/// Fill `dir` with openers that do nothing, and return the `PATH`/`BROWSER`
/// entries that make the wizard find them first.
///
/// A stub per *name* rather than one environment variable, because there is no
/// one variable: the CLI shells out to the platform opener directly, and
/// `BROWSER` is only honoured by some of the libraries that might be underneath.
/// Shadowing the names on `PATH` covers both, and covers whatever the next
/// version reaches for.
async fn stub_browser_openers(dir: &Path) -> std::io::Result<Vec<(String, String)>> {
    tokio::fs::create_dir_all(dir).await?;
    for name in BROWSER_OPENERS {
        let path = dir.join(name);
        tokio::fs::write(&path, "#!/bin/sh\nexit 0\n").await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).await?;
        }
    }
    // The children's PATH, not the inherited one: a CLI the guide found off
    // the PATH ([`droppen_setup`]) must still be found behind the stubs.
    let inherited = droppen_base::process_env::child_path();
    Ok(vec![
        ("PATH".to_string(), format!("{}:{inherited}", dir.display())),
        ("BROWSER".to_string(), dir.join("open").to_string_lossy().into_owned()),
    ])
}

// ------------------------------------------------------------------ the wizard

/// What a pty hook tells [`run_capture`](TokenWizardState::run_capture).
#[derive(Debug)]
enum Event {
    /// The CLI printed the URL the user has to authorize.
    AuthUrl(String),
    /// A whole token was seen on the stream.
    Token(TokenMatch),
    /// The process is gone.
    Exit(i32),
}

/// Start the wizard: a pty running `claude setup-token`, watched for a token.
///
/// `open_browser` leaves the CLI's browser opener alone (see the module docs:
/// only for the desktop app on its own device); otherwise every opener is a
/// no-op.
pub async fn start(state: TokenWizardState, target: Target, open_browser: bool) -> Result<SetupTokenStarted, SetupTokenError> {
    if resolve_on_path("claude", &clean_env_bare()).is_none() {
        return Err(SetupTokenError::NoCli);
    }

    let capture_id = uuid::Uuid::new_v4().to_string();
    // A directory of our own, never ~/.claude and never the managed root: the
    // wizard writes credentials there that we do not want and do not keep.
    let home = state.paths.data_dir().join("setup-token").join(&capture_id);
    let config_dir = home.join("claude");
    let _ = tokio::fs::remove_dir_all(&home).await;
    tokio::fs::create_dir_all(&config_dir)
        .await
        .map_err(|error| SetupTokenError::Scratch(error.to_string()))?;
    let no_browser = if open_browser {
        Vec::new()
    } else {
        stub_browser_openers(&home.join("bin"))
            .await
            .map_err(|error| SetupTokenError::Scratch(error.to_string()))?
    };

    let (events, incoming) = mpsc::unbounded_channel();
    let scanner = Arc::new(Mutex::new(TokenScanner::default()));
    let claimed = Arc::new(AtomicBool::new(false));
    let announced = Arc::new(AtomicBool::new(false));

    let mut spec = CreateSpec::new("claude", vec!["setup-token".to_string()]);
    spec.env = Some(claude_env(
        [
            ("CLAUDE_CONFIG_DIR".to_string(), config_dir.to_string_lossy().into_owned()),
            ("TERM".to_string(), "xterm-256color".to_string()),
        ]
        .into_iter()
        .chain(no_browser),
    ));
    spec.cwd = Some(home.to_string_lossy().into_owned());
    spec.title = Some(format!("claude setup-token — {}", target.label()));
    spec.size = Some(WIZARD_SIZE);
    spec.on_data = Some(Box::new({
        let (scanner, claimed, announced, events) = (scanner.clone(), claimed.clone(), announced.clone(), events.clone());
        move |chunk: &str| {
            if claimed.load(Ordering::SeqCst) {
                return;
            }
            let mut scanner = scanner.lock().expect("token scanner poisoned");
            let found = scanner.push(chunk);
            if !announced.load(Ordering::SeqCst) {
                if let Some(url) = scanner.auth_url() {
                    if !announced.swap(true, Ordering::SeqCst) {
                        let _ = events.send(Event::AuthUrl(url));
                    }
                }
            }
            drop(scanner);
            let Some(token) = found else { return };
            if !claimed.swap(true, Ordering::SeqCst) {
                let _ = events.send(Event::Token(token));
            }
        }
    }));
    spec.on_exit = Some(Box::new({
        let (scanner, claimed, events) = (scanner, claimed, events.clone());
        move |exit_code: i32| {
            if !claimed.load(Ordering::SeqCst) {
                let found = scanner.lock().expect("token scanner poisoned").flush();
                if let Some(token) = found {
                    if !claimed.swap(true, Ordering::SeqCst) {
                        let _ = events.send(Event::Token(token));
                    }
                }
            }
            let _ = events.send(Event::Exit(exit_code));
        }
    }));

    let info = state.terminals.create_terminal_with(spec).await.map_err(|error| {
        tracing::error!(%error, "the setup-token wizard could not open a terminal");
        SetupTokenError::Terminal
    })?;
    // The hooks hold the only senders left, so the channel closes — and
    // `run_capture` ends — once the terminal is gone for good.
    drop(events);

    state.wizards.insert(capture_id.clone(), info.id.clone(), home);
    tokio::spawn(state.run_capture(capture_id.clone(), target, incoming));
    Ok(SetupTokenStarted {
        capture_id,
        terminal_id: info.id,
    })
}

/// Which reading of the capture Anthropic accepts.
///
/// Split from its caller so the decision can be tested against every order of
/// verdicts without a server, a pty or a network — the arithmetic below is the
/// part that decides whether a 401 gets written to disk.
///
/// Three rules, in the order they matter:
///
/// * a reading Anthropic accepts wins, whatever was said about the others;
/// * a reading Anthropic *refused* is never stored, and never becomes a fallback
///   for a later check that could not run;
/// * when the readings disagree and no check settled which is which, nothing is
///   stored. One of them is a token that will 401 on every request while looking
///   perfectly fine in the account list, and there is no honest way to pick.
///
/// The single-reading case is the exception, and deliberately so: with nothing
/// to choose between, an unrunnable check is the machine's problem rather than
/// the token's, and refusing every account on an offline box would be a worse
/// failure than the one this guards against.
async fn choose_reading<F, Fut>(found: &TokenMatch, check: F) -> Result<Reading, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Verdict>,
{
    let ambiguous = found.candidates().len() > 1;
    let mut refused = None;
    for candidate in found.candidates() {
        match check(candidate.clone()).await {
            Verdict::Valid => return Ok(Reading::checked(candidate)),
            Verdict::Invalid(reason) => refused = Some(reason),
            // The check is broken, not the token — and a second reading would
            // break it the same way, so stop rather than spend another probe.
            Verdict::Unverifiable(why) if !ambiguous => {
                tracing::warn!(%why, "storing a captured token without checking it");
                return Ok(Reading::unchecked(candidate, why));
            }
            Verdict::Unverifiable(why) => {
                return Err(format!(
                    "the terminal split the token across lines, so it could be read two ways, \
                     and the check that would say which could not run ({why}). Nothing was stored — run the wizard again."
                ))
            }
        }
    }
    Err(refused.unwrap_or_else(|| "the captured token was refused".to_string()))
}

/// The token to store, and whether anything actually vouched for it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reading {
    token: String,
    /// Why no check ran. `None` means Anthropic accepted this token.
    unverified: Option<String>,
}

impl Reading {
    fn checked(token: &str) -> Self {
        Self {
            token: token.to_string(),
            unverified: None,
        }
    }

    fn unchecked(token: &str, why: String) -> Self {
        Self {
            token: token.to_string(),
            unverified: Some(why),
        }
    }
}

impl TokenWizardState {
    /// The one owner of a capture's mutations, fed by the two pty hooks in order.
    async fn run_capture(self, capture_id: String, target: Target, mut incoming: mpsc::UnboundedReceiver<Event>) {
        while let Some(event) = incoming.recv().await {
            match event {
                Event::AuthUrl(url) => self.wizards.saw_auth_url(&capture_id, url),
                Event::Token(found) => {
                    self.store(&capture_id, &target, &found).await;
                    retire_terminal(&self.wizards, &self.terminals, &capture_id);
                }
                Event::Exit(exit_code) => {
                    self.wizards.note_exit(&capture_id, exit_code);
                    if let Some(home) = self.wizards.home(&capture_id) {
                        let _ = tokio::fs::remove_dir_all(&home).await;
                    }
                    expire_later(Arc::downgrade(&self.wizards), capture_id.clone());
                }
            }
        }
    }

    /// [`choose_reading`] against the real Anthropic check.
    async fn accepted_reading(&self, found: &TokenMatch) -> Result<Reading, String> {
        let paths = self.paths.clone();
        let logins = self.accounts.logins().clone();
        choose_reading(found, move |candidate| {
            let paths = paths.clone();
            let logins = logins.clone();
            async move {
                // A reading with nothing to check is a refused one: never stored.
                logins
                    .verify_secret(&paths, AccountProvider::Claude, &Credential::Oauth(candidate))
                    .await
                    .unwrap_or_else(|error| Verdict::Invalid(error.to_string()))
            }
        })
        .await
    }

    /// Hand the captured token to the accounts store, and record where it landed.
    async fn store(&self, capture_id: &str, target: &Target, found: &TokenMatch) {
        let reading = match self.accepted_reading(found).await {
            Ok(reading) => reading,
            Err(reason) => return self.wizards.failed(capture_id, reason),
        };
        let unverified = reading.unverified;
        match target {
            Target::New(label) => match self
                .accounts
                .create(label, AccountProvider::Claude, Credential::Oauth(reading.token.clone()))
                .await
            {
                Ok(account) => self.wizards.captured(capture_id, account.id, false, unverified),
                // Re-authorizing a login already on file is a success, not a clash. The
                // stored label wins: it is the one the user has been reading in the
                // account list, and this run only proved the token still works.
                Err(AccountError::Duplicate { existing_id, .. }) => {
                    let _ = self.accounts.update(&existing_id, AccountPatch::default()).await;
                    self.wizards.captured(capture_id, existing_id, true, unverified);
                }
                Err(error) => self.wizards.failed(capture_id, error.to_string()),
            },
            Target::Existing { id, .. } => {
                let patch = AccountPatch {
                    credential: Some(Credential::Oauth(reading.token)),
                    ..Default::default()
                };
                match self.accounts.update(id, patch).await {
                    Ok(Some(account)) => self.wizards.captured(capture_id, account.id, false, unverified),
                    Ok(None) => self.wizards.failed(capture_id, "that account is gone".to_string()),
                    Err(error) => self.wizards.failed(capture_id, error.to_string()),
                }
            }
        }
    }
}

/// The token is on screen and in the terminal's replay buffer the instant it is
/// printed, so the buffer goes immediately; the pty itself gets a moment to exit
/// on its own (it prints a closing hint) before being killed.
fn retire_terminal(wizards: &Arc<Captures>, terminals: &Arc<Registry>, capture_id: &str) {
    let Some(terminal_id) = wizards.terminal_id(capture_id) else { return };
    terminals.clear_terminal_replay(&terminal_id);
    let terminals = terminals.clone();
    tokio::spawn(async move {
        tokio::time::sleep(CAPTURE_GRACE).await;
        terminals.clear_terminal_replay(&terminal_id);
        terminals.kill_terminal(&terminal_id);
    });
}

/// Forget a finished capture an hour later, holding nothing alive in the meantime.
fn expire_later(wizards: Weak<Captures>, capture_id: String) {
    tokio::spawn(async move {
        tokio::time::sleep(EXPIRY).await;
        if let Some(wizards) = wizards.upgrade() {
            wizards.remove(&capture_id);
        }
    });
}

// ------------------------------------------------------------------- the routes

/// What the setup-token routes use of the server's state.
#[derive(Clone)]
pub struct TokenWizardState {
    /// Where a capture's own home is made, and what its token is checked with.
    pub paths: Arc<Paths>,
    /// The stored logins a captured token is stored in.
    pub accounts: Arc<AccountsStore>,
    /// Every `claude setup-token` run this server has started.
    pub wizards: Arc<Captures>,
    /// Every live web terminal; the wizard runs in one.
    pub terminals: Arc<Registry>,
    /// The desktop app's window, which may let the CLI open the browser.
    pub app_window: AppWindow,
}
droppen_http::substate!(TokenWizardState);

impl TokenWizardState {
    /// The desktop app's window as this server knows it.
    fn window(&self) -> &AppWindow {
        &self.app_window
    }
}

/// Start the `claude setup-token` wizard in a terminal.
#[api(
    id = "start_setup_token",
    group = "accounts",
    summary = "Start the setup-token wizard",
    responses(201 = "Wizard running; attach the terminal and poll the capture"),
    errors(500 = "The wizard could not be started")
)]
pub async fn start_setup_token(
    State(state): State<TokenWizardState>,
    #[api(skip)] caller: droppen_http::app_window::Caller,
    ApiJson(body): ApiJson<SetupTokenStart>,
) -> Result<WithStatus<gotcha::Json<SetupTokenStarted>, 201>, ApiError> {
    // `z.string().min(1).max(100)`, which fails in the validator before the
    // TypeScript handler runs — so it is a 400 there too, undocumented.
    body.label.require_label()?;
    let open_browser = state.window().app_caller(&caller).is_ok();
    start(state, Target::New(body.label), open_browser)
        .await
        .map(|started| WithStatus::new(gotcha::Json(started)))
        .map_err(|error| ApiError::internal(error.to_string()))
}

/// Run the wizard again for an account that already exists.
///
/// The account keeps its id, which is the whole point: `sessionAccounts` binds
/// sessions to that id, so a session mid-conversation carries on under the same
/// account with a credential that works again.
#[api(
    id = "reauth_account",
    group = "accounts",
    summary = "Re-authorize an account",
    responses(201 = "Wizard running for an account that already exists; its id and bindings are kept"),
    errors(404 = "Account not found", 409 = "API-key accounts have no OAuth flow", 500 = "The wizard could not be started")
)]
pub async fn reauth_account(
    State(state): State<TokenWizardState>,
    #[api(skip)] caller: droppen_http::app_window::Caller,
    ApiPath(id): ApiPath<String>,
) -> Result<WithStatus<gotcha::Json<SetupTokenStarted>, 201>, ApiError> {
    id.require_uuid()?;
    let Some(account) = state.accounts.get(&id).await else {
        return Err(ApiError::not_found("account not found"));
    };
    // `setup-token` mints a Claude OAuth token and nothing else: a pasted key
    // or bearer token is re-entered rather than re-authorized, and codex has no
    // OAuth token remote-hand could inject even if the wizard produced one.
    if account.provider == AccountProvider::Codex {
        return Err(ApiError::conflict(
            "codex accounts hold a local API key, so there is no OAuth wizard to run",
        ));
    }
    if account.kind != AccountKind::OauthToken {
        return Err(ApiError::conflict("setup_token_not_supported"));
    }
    let target = Target::Existing {
        id: account.id,
        label: account.label,
    };
    let open_browser = state.window().app_caller(&caller).is_ok();
    start(state, target, open_browser)
        .await
        .map(|started| WithStatus::new(gotcha::Json(started)))
        .map_err(|error| ApiError::internal(error.to_string()))
}

/// Type the authorization code into the waiting wizard.
///
/// The browser never sees the pty; it hands the code here and the server types
/// it, so the flow works from a phone that cannot reach this machine's terminal.
#[api(
    id = "submit_setup_token_code",
    group = "accounts",
    summary = "Submit the OAuth code to a capture",
    responses(200 = "The authorization code was typed into the wizard"),
    errors(400 = "Not an authorization code", 404 = "Unknown or expired capture", 409 = "This capture is no longer waiting for a code")
)]
pub async fn submit_setup_token_code(
    State(state): State<TokenWizardState>,
    ApiPath(capture_id): ApiPath<String>,
    ApiJson(body): ApiJson<SetupTokenCode>,
) -> Result<gotcha::Json<SendResult>, ApiError> {
    let code = body.code.trim();
    // One line of one paste. Anything with a control character in it is either a
    // mis-paste or an attempt to type something else into the wizard.
    if code.is_empty() || code.chars().count() > 1024 || code.chars().any(char::is_control) {
        return Err(ApiError::bad_request("that does not look like an authorization code"));
    }
    let Some(status) = state.wizards.status(&capture_id) else {
        return Err(ApiError::not_found("capture not found"));
    };
    if status.status != SetupTokenState::Pending {
        return Err(ApiError::conflict("this capture is no longer waiting for a code"));
    }
    if !state.terminals.write_terminal(&status.terminal_id, &format!("{code}\r")) {
        return Err(ApiError::conflict("the wizard's terminal is gone"));
    }
    Ok(gotcha::Json(SendResult { accepted: true }))
}

/// Where a capture stands (never the token itself).
#[api(
    id = "setup_token_status",
    group = "accounts",
    summary = "Poll a setup-token capture",
    responses(200 = "Where the capture stands (never the token itself)"),
    errors(404 = "Unknown or expired capture")
)]
pub async fn setup_token_status(
    State(state): State<TokenWizardState>,
    ApiPath(capture_id): ApiPath<String>,
) -> Result<gotcha::Json<SetupTokenStatus>, ApiError> {
    state
        .wizards
        .status(&capture_id)
        .map(gotcha::Json)
        .ok_or_else(|| ApiError::not_found("capture not found"))
}

impl TokenWizardState {
    /// Register the token wizard's routes.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        TokenWizardState: FromRef<S>,
    {
        router
            .post("/api/accounts/setup-token", start_setup_token)
            .get("/api/accounts/setup-token/{captureId}", setup_token_status)
            .post("/api/accounts/setup-token/{captureId}/code", submit_setup_token_code)
            .post("/api/accounts/{id}/setup-token", reauth_account)
    }
}

#[cfg(test)]
use droppen_http::openapi_ext::Optional;
#[cfg(test)]
use scanner::SCAN_CAP;
#[cfg(test)]
use std::path::PathBuf;

#[cfg(test)]
mod tests;
