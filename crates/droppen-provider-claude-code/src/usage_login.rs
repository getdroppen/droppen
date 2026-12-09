//! `claude auth login`, run in a terminal against one account's probe directory.
//!
//! Port of the `startUsageLogin` half of the former TypeScript server's
//! `usage-login.ts` and the route that drives it in its `app.ts`. The other
//! half — `verifyUsageLogin`, which is a plain `claude auth status --json` with
//! no pty involved — is [`verify_usage_login`], beside the login it checks.
//!
//! A `setup-token` token can run sessions but cannot read usage: its scope is
//! `user:inference` only. Reading the quota needs a real login, so each account
//! gets an isolated `CLAUDE_CONFIG_DIR` that `claude auth login` fills in and the
//! quota probe later reuses. Refreshing that login is the CLI's own business —
//! every `claude -p /usage` spawn renews the token it finds there.

use std::sync::Arc;
use std::time::Duration;

use gotcha::axum::extract::FromRef;
use gotcha::axum::http::StatusCode;
use gotcha::{api, GotchaRouter, Json, Schematic, State, WithStatus};
use serde::{Deserialize, Serialize};

use droppen_http::error::ApiError;
use droppen_http::extract::ApiPath;
use droppen_http::openapi_ext::Optional;
use droppen_base::process_env::{apply_env, claude_env, clean_env_bare, resolve_on_path};
use droppen_workbench::terminals::{CreateSpec, Registry};

use droppen_accounts::login_terminal::{SpawnLoginError, LOGIN_LOCK_WAIT};
use droppen_accounts::quota::readings::{probe_lock_path, UsageLogin};
use droppen_accounts::quota::QuotaCache;
use droppen_accounts::store::{Account, AccountKind, AccountPatch, AccountProvider, AccountsStore};
use droppen_accounts::{account_not_found, parse_auth_status, AccountInputExt};

pub use droppen_accounts::login_terminal::UsageLogins;

/// `POST /api/accounts/{id}/usage-login` response.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct UsageLoginStarted {
    /// Attach this terminal to drive the login.
    pub terminal_id: String,
}

/// `POST /api/accounts/{id}/usage-verify` response.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct UsageVerifyResult {
    /// Whether the account's probe directory holds a live login.
    pub logged_in: bool,
    /// The address that login belongs to, when the CLI reported one.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub email: Optional<String>,
}

/// Why this account cannot take part in a Claude OAuth flow, if it cannot.
///
/// Every wizard and login in this module drives `claude` against an account's
/// own probe directory, and only an *OAuth* account has one to drive: a pasted
/// key or bearer token authenticates per request, and a codex account holds a
/// key for a different vendor's CLI entirely. The codex answer names codex
/// rather than reusing `usage_not_supported`, because "this is the wrong CLI"
/// and "this kind of credential has no login" are different things to fix.
fn claude_oauth_refusal(account: &Account, verb: &str) -> Option<String> {
    if account.provider == AccountProvider::Codex {
        return Some(format!("codex accounts hold a local API key, so there is no login to {verb}"));
    }
    if account.provider == AccountProvider::Agy {
        return Some(format!(
            "Antigravity accounts sign in through `agy`, so there is no Claude login to {verb}"
        ));
    }
    (account.kind != AccountKind::OauthToken).then(|| "usage_not_supported".to_string())
}

/// [`claude_oauth_refusal`] as the `409` the routes answer with.
fn claude_oauth_only(account: &Account, verb: &str) -> Option<ApiError> {
    claude_oauth_refusal(account, verb).map(ApiError::conflict)
}

/// Why the login wizard could not be started.
#[derive(Debug, thiserror::Error)]
pub enum UsageLoginError {
    /// A pasted key or bearer token authenticates per request, and a codex
    /// account has no Claude login at all; neither has a login to perform.
    #[error("{0}")]
    NotSupported(String),
    /// A background `/usage` or model probe still holds this account's probe lock.
    #[error("a background usage or model probe is currently running for this account — wait a few seconds and try again")]
    Busy,
    /// `claude` is not installed, or not on this server's `PATH`.
    #[error("the `claude` CLI is not on PATH, so the login wizard cannot start")]
    NoCli,
    /// The account's probe directories could not be made.
    #[error("cannot prepare the account's probe directory: {0}")]
    Probe(String),
    /// The pty could not be opened, or `claude` could not be spawned.
    #[error("cannot start the login wizard")]
    Terminal,
}

/// Machine-readable `code` on a `409 Conflict` busy response when this
/// server's own `claude auth login` terminal is still running for the account.
pub const CODE_LOGIN_TERMINAL_RUNNING: &str = "login_terminal_running";
/// Machine-readable `code` on a `409 Conflict` busy response when a background
/// `/usage` or model probe holds the account's probe lock.
pub const CODE_PROBE_HOLDING_LOCK: &str = "probe_holding_lock";

/// Body of a `409` busy response on `usage-login` / `usage-verify`: keeps
/// `error` human-readable for plain HTTP callers while giving web clients a
/// stable machine-readable `code` to branch and translate on.
#[derive(Debug, Clone, Serialize)]
struct UsageLoginBusy<'a> {
    error: &'a str,
    code: &'a str,
}

fn busy_conflict(code: &'static str, error: &'static str) -> ApiError {
    ApiError::refusal(StatusCode::CONFLICT, UsageLoginBusy { error, code })
}

/// How long `verify_usage_login` waits for an in-flight `/usage` or model probe
/// to release the probe lock before reporting `probe_holding_lock`.
const VERIFY_LOCK_WAIT: Duration = Duration::from_secs(10);
/// Upper bound on `claude auth status --json` output.
const MAX_STATUS_OUTPUT: usize = 256 * 1024;

/// Put `claude auth login` on screen against this account's probe directory.
///
/// The api-key rejection comes first, deliberately: nothing is spawned and no
/// directory is created for an account that can never have a login. Replaces
/// any previous dangling login terminal for the same account, holds the
/// account's [`droppen_accounts::quota::readings::ProbeLock`] until the login
/// terminal exits so no background `/usage` or model probe can race
/// `claude auth login` against the same `CLAUDE_CONFIG_DIR`, and reaps an
/// abandoned login terminal after [`droppen_accounts::login_terminal::LOGIN_TERMINAL_TIMEOUT`].
pub async fn start(
    accounts: &AccountsStore,
    terminals: &Arc<Registry>,
    logins: &Arc<UsageLogins>,
    account: &Account,
) -> Result<UsageLoginStarted, UsageLoginError> {
    if let Some(refusal) = claude_oauth_refusal(account, "perform") {
        return Err(UsageLoginError::NotSupported(refusal));
    }
    if resolve_on_path("claude", &clean_env_bare()).is_none() {
        return Err(UsageLoginError::NoCli);
    }
    start_with_options(accounts, terminals, logins, account, "claude", LOGIN_LOCK_WAIT, logins.login_timeout()).await
}

/// Inner implementation of [`start`] with configurable binary and timeouts for tests.
async fn start_with_options(
    accounts: &AccountsStore,
    terminals: &Arc<Registry>,
    logins: &Arc<UsageLogins>,
    account: &Account,
    program: &str,
    lock_wait: Duration,
    login_timeout: Duration,
) -> Result<UsageLoginStarted, UsageLoginError> {
    if let Some(refusal) = claude_oauth_refusal(account, "perform") {
        return Err(UsageLoginError::NotSupported(refusal));
    }

    let probe = |dir: Result<std::path::PathBuf, droppen_accounts::store::AccountError>| dir.map_err(|error| UsageLoginError::Probe(error.to_string()));
    let config_dir = probe(accounts.usage_config_dir(&account.id))?;
    // An empty working directory, so the CLI adopts no project of the user's.
    let cwd = probe(accounts.usage_cwd(&account.id))?;
    for dir in [&config_dir, &cwd] {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|error| UsageLoginError::Probe(error.to_string()))?;
    }

    let mut spec = CreateSpec::new(program, vec!["auth".to_string(), "login".to_string()]);
    spec.env = Some(claude_env([
        ("CLAUDE_CONFIG_DIR".to_string(), config_dir.to_string_lossy().into_owned()),
        ("TERM".to_string(), "xterm-256color".to_string()),
    ]));
    spec.cwd = Some(cwd.to_string_lossy().into_owned());
    spec.title = Some(format!("claude auth login — {}", account.label));

    let terminal_id = logins
        .spawn_locked(
            terminals,
            &account.id,
            &probe_lock_path(&config_dir),
            lock_wait,
            login_timeout,
            spec,
        )
        .await
        .map_err(|err| match err {
            SpawnLoginError::Busy => UsageLoginError::Busy,
            SpawnLoginError::LockIo(error) => UsageLoginError::Probe(error.to_string()),
            SpawnLoginError::Terminal(error) => {
                tracing::error!(%error, "the usage-login wizard could not open a terminal");
                UsageLoginError::Terminal
            }
        })?;
    Ok(UsageLoginStarted { terminal_id })
}

/// What the usage-login route uses of the server's state.
#[derive(Clone)]
pub struct UsageLoginState {
    /// The stored logins, and each account's probe directory a login runs in.
    pub accounts: Arc<AccountsStore>,
    /// Shared quota cache, cleared when a login is re-verified.
    pub quota: Arc<QuotaCache>,
    /// Every live web terminal; the login runs in one.
    pub terminals: Arc<Registry>,
    /// Active usage-login terminals per account.
    pub logins: Arc<UsageLogins>,
}
droppen_http::substate!(UsageLoginState);

/// Start `claude auth login` for one account, in a terminal.
#[api(
    id = "start_usage_login",
    group = "accounts",
    summary = "Start an account's usage login",
    responses(201 = "Login wizard running in a terminal; verify when it finishes"),
    errors(
        404 = "Account not found",
        409 = "API-key accounts have no login to perform, or a background probe holds the account's probe lock (`code: probe_holding_lock`)",
        500 = "The wizard could not be started"
    )
)]
pub async fn start_usage_login(
    State(state): State<UsageLoginState>,
    ApiPath(id): ApiPath<String>,
) -> Result<WithStatus<Json<UsageLoginStarted>, 201>, ApiError> {
    id.require_uuid()?;
    let Some(account) = state.accounts.get(&id).await else {
        return Err(ApiError::not_found("account not found"));
    };
    match start(&state.accounts, &state.terminals, &state.logins, &account).await {
        Ok(started) => Ok(WithStatus::new(Json(started))),
        Err(UsageLoginError::NotSupported(message)) => Err(ApiError::conflict(message)),
        Err(UsageLoginError::Busy) => Err(busy_conflict(
            CODE_PROBE_HOLDING_LOCK,
            "a background usage or model probe is currently running for this account — wait a few seconds and try again",
        )),
        Err(error) => Err(ApiError::internal(error.to_string())),
    }
}

const STATUS_TIMEOUT: Duration = Duration::from_secs(20);

/// Ask the CLI whether an account's probe directory holds a live login.
///
/// A missing CLI, a non-zero exit and a timeout all mean the same thing to the
/// caller: this config dir is not logged in.
async fn read_auth_status(config_dir: &std::path::Path, cwd: &std::path::Path) -> Option<serde_json::Map<String, serde_json::Value>> {
    let mut command = tokio::process::Command::new("claude");
    command.args(["auth", "status", "--json"]).current_dir(cwd);
    apply_env(
        &mut command,
        &claude_env([("CLAUDE_CONFIG_DIR".to_string(), config_dir.to_string_lossy().into_owned())]),
    );

    let Ok(Some(output)) = crate::probe_proc::run_output_graceful(&mut command, STATUS_TIMEOUT, MAX_STATUS_OUTPUT).await else {
        return None;
    };
    if !output.status.success() {
        return None;
    }
    parse_auth_status(&String::from_utf8_lossy(&output.stdout))
}

/// Whether the account's probe directory holds a live login.
///
/// Makes the stored account agree with the answer. Never fails on a CLI
/// failure — an unusable login is a `false`, not a 500.
#[api(
    id = "verify_usage_login",
    group = "accounts",
    summary = "Verify an account's usage login",
    responses(200 = "Whether the account's probe directory holds a live login"),
    errors(
        404 = "Account not found",
        409 = "API-key accounts have no login to verify, or the login terminal / a background probe holds the probe lock (`code: login_terminal_running` | `probe_holding_lock`)"
    )
)]
pub async fn verify_usage_login(State(state): State<UsageLoginState>, ApiPath(id): ApiPath<String>) -> Result<Json<UsageVerifyResult>, ApiError> {
    // Acquires the account's probe lock around `claude auth status --json` so
    // it never races a probe or login wizard, and clears any remembered
    // `probeError` once verified.
    id.require_uuid()?;
    let accounts = &state.accounts;
    let Some(account) = accounts.get(&id).await else {
        return Err(account_not_found());
    };
    // A pasted key or bearer token authenticates per request, and a codex
    // account has no Claude login at all; neither has a login to verify.
    if let Some(refusal) = claude_oauth_only(&account, "verify") {
        return Err(refusal);
    }

    // If this server's own `claude auth login` terminal is still running for
    // this account, return immediately instead of spinning for
    // `VERIFY_LOCK_WAIT` waiting on the user to finish the OAuth flow.
    if state.logins.has_active(&id) {
        return Err(busy_conflict(
            CODE_LOGIN_TERMINAL_RUNNING,
            "the login terminal is still running — finish signing in first, then verify again",
        ));
    }

    let (Ok(config_dir), Ok(cwd)) = (accounts.usage_config_dir(&id), accounts.usage_cwd(&id)) else {
        return Ok(Json(UsageVerifyResult {
            logged_in: false,
            email: Optional(None),
        }));
    };
    // An unwritable probe directory is not a live login either.
    if tokio::fs::create_dir_all(&config_dir).await.is_err() || tokio::fs::create_dir_all(&cwd).await.is_err() {
        return Ok(Json(UsageVerifyResult {
            logged_in: false,
            email: Optional(None),
        }));
    }

    // Do not race an in-flight `/usage` or model probe on the same config dir.
    // Wait up to `VERIFY_LOCK_WAIT` for the holder to finish; if it is still
    // busy, report a structured 409 instead of a misleading `loggedIn: false`
    // (leaving `usage_enabled` untouched).
    let lock = match crate::probe_proc::acquire_probe_lock_within(&probe_lock_path(&config_dir), VERIFY_LOCK_WAIT).await {
        Ok(Some(lock)) => lock,
        Ok(None) | Err(_) => {
            if state.logins.has_active(&id) {
                return Err(busy_conflict(
                    CODE_LOGIN_TERMINAL_RUNNING,
                    "the login terminal is still running — finish signing in first, then verify again",
                ));
            }
            return Err(busy_conflict(
                CODE_PROBE_HOLDING_LOCK,
                "a background usage or model probe is still running for this account — wait a few seconds and verify again",
            ));
        }
    };
    let status = read_auth_status(&config_dir, &cwd).await;
    drop(lock);

    let logged_in = status
        .as_ref()
        .and_then(|s| s.get("loggedIn"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !logged_in {
        let _ = accounts
            .update(
                &id,
                AccountPatch {
                    usage_enabled: Some(false),
                    ..Default::default()
                },
            )
            .await;
        return Ok(Json(UsageVerifyResult {
            logged_in: false,
            email: Optional(None),
        }));
    }

    let email = status
        .and_then(|s| s.get("email").and_then(serde_json::Value::as_str).map(|e| e.trim().to_string()))
        .unwrap_or_default();
    let _ = accounts
        .update(
            &id,
            AccountPatch {
                usage_enabled: Some(true),
                email: Some(email.clone()),
                ..Default::default()
            },
        )
        .await;
    state.quota.clear_probe_error(&UsageLogin::Account(id.clone()));
    Ok(Json(UsageVerifyResult {
        logged_in: true,
        email: Optional((!email.is_empty()).then_some(email)),
    }))
}

impl UsageLoginState {
    /// Register the usage-login routes: the login, and the check of it.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        UsageLoginState: FromRef<S>,
    {
        router
            .post("/api/accounts/{id}/usage-verify", verify_usage_login)
            .post("/api/accounts/{id}/usage-login", start_usage_login)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only an OAuth account has a Claude login, and only a claude account has
    /// a *Claude* one — two different refusals, because they are two different
    /// things to fix.
    #[test]
    fn every_claude_wizard_refuses_a_codex_account_by_name() {
        let account = |provider: AccountProvider, kind: AccountKind| Account {
            id: "11111111-2222-3333-4444-555555555555".into(),
            label: "Account".into(),
            kind,
            email: Optional(None),
            usage_enabled: false,
            created_at: String::new(),
            updated_at: String::new(),
            unverified: Optional(None),
            provider,
            env_keys: Optional((kind == AccountKind::Env).then(|| vec!["ANTHROPIC_API_KEY".to_string()])),
            rest: Vec::new(),
            rotation: false,
            auto_compact_window: Optional(None),
        };

        assert_eq!(
            claude_oauth_refusal(&account(AccountProvider::Claude, AccountKind::OauthToken), "verify"),
            None,
            "the one account every wizard is for"
        );
        assert_eq!(
            claude_oauth_refusal(&account(AccountProvider::Claude, AccountKind::Env), "verify").as_deref(),
            Some("usage_not_supported"),
            "the wording env-mode clients already handle: a block authenticates per request"
        );
        let codex = claude_oauth_refusal(&account(AccountProvider::Codex, AccountKind::Env), "perform").expect("refused");
        assert!(codex.contains("codex"), "the refusal says which CLI it is about: {codex}");
    }

    /// `start_with_options` reports an actionable `Busy` error when an external
    /// probe holds `ProbeLock`.
    #[tokio::test]
    async fn start_with_options_reports_actionable_busy_on_probe_lock() {
        use droppen_accounts::quota::readings::ProbeLock;
        use droppen_instance::instance::InstanceDirs;
        use droppen_instance::paths::Paths;

        let logins = UsageLogins::with_timeout(Duration::from_secs(60));

        // External probe holding ProbeLock yields an actionable Busy error.
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Arc::new(Paths::new(home.path().to_path_buf()));
        let instance = InstanceDirs::new(&paths.data_dir(), "usage-login-test").expect("instance");
        instance.create().expect("create instance");
        let terminals = Registry::new(paths.clone(), Arc::new(instance));
        let accounts = AccountsStore::new(paths, droppen_accounts::login::Logins::stand_ins());

        let account = Account {
            id: "11111111-2222-3333-4444-555555555555".into(),
            label: "Alpha".into(),
            kind: AccountKind::OauthToken,
            email: Optional(None),
            usage_enabled: false,
            created_at: String::new(),
            updated_at: String::new(),
            unverified: Optional(None),
            provider: AccountProvider::Claude,
            env_keys: Optional(None),
            rest: Vec::new(),
            rotation: false,
            auto_compact_window: Optional(None),
        };
        let config_dir = accounts.usage_config_dir(&account.id).expect("config dir");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        let external = ProbeLock::try_acquire(&probe_lock_path(&config_dir))
            .expect("lockable")
            .expect("free");
        let err = start_with_options(
            &accounts,
            &terminals,
            &logins,
            &account,
            "/bin/true",
            Duration::from_millis(100),
            Duration::from_secs(30),
        )
        .await
        .expect_err("locked by external probe");
        assert!(matches!(err, UsageLoginError::Busy), "expected Busy, got {err:?}");
        assert!(err.to_string().contains("probe"), "actionable message: {err}");
        let conflict = busy_conflict(CODE_PROBE_HOLDING_LOCK, "probe busy");
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        assert_eq!(conflict.body()["code"], serde_json::json!("probe_holding_lock"));
        assert_eq!(conflict.body()["error"], serde_json::json!("probe busy"));
        drop(external);
    }
}
