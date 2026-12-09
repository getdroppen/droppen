//! Interactive in-app PTY login wizard (`agy acp --login`) and verification
//! (`agy usage --json`) for Antigravity native-login accounts.
//!
//! Mirrors `droppen_provider_claude_code::usage_login`: the user clicks Sign in
//! inside Settings › Agents & accounts, completes Google login inside an
//! embedded terminal pointed at the account's isolated `--gemini-dir`, then
//! clicks Verify to confirm credentials and immediately populate quota windows.

use std::sync::Arc;

use droppen_accounts::login_terminal::{SpawnLoginError, UsageLogins, LOGIN_LOCK_WAIT};
use droppen_accounts::quota::readings::{probe_lock_path, UsageLogin};
use droppen_accounts::quota::{ProbeRoots, QuotaCache, QuotaProbeError};
use droppen_accounts::store::{agy_gemini_dir_in, agy_home_dir_in, Account, AccountKind, AccountPatch, AccountProvider, AccountsStore};
use droppen_accounts::{account_not_found, AccountInputExt};
use droppen_acp::acp_base_env;
use droppen_base::process_env::resolve_on_path;
use droppen_http::error::ApiError;
use droppen_http::extract::ApiPath;
use droppen_http::openapi_ext::Optional;
use droppen_instance::paths::Paths;
use droppen_sessions::account::LimitClass;
use droppen_workbench::terminals::{CreateSpec, Registry};
use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, Schematic, State};
use serde::{Deserialize, Serialize};

use crate::quota::{probe_agy_usage, AGY_FILE_TOKEN_ENV};

/// `POST /api/accounts/{id}/agy-login` response.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AgyLoginStarted {
    /// Attach this terminal to drive the interactive `agy acp --login` flow.
    pub terminal_id: String,
}

/// `POST /api/accounts/{id}/agy-verify` response.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AgyVerifyResult {
    /// Whether the account's isolated Antigravity directory holds a live login.
    pub logged_in: bool,
    /// Optional human-readable diagnostic when verification failed.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub message: Optional<String>,
}

/// State required by the Antigravity account login and verify routes.
#[derive(Clone)]
pub struct AgyLoginState {
    /// Stored accounts.
    pub accounts: Arc<AccountsStore>,
    /// Shared quota cache, populated immediately on successful verify.
    pub quota: Arc<QuotaCache>,
    /// Terminal registry used to spawn the interactive login PTY.
    pub terminals: Arc<Registry>,
    /// Machine & instance paths.
    pub paths: Arc<Paths>,
    /// Shared tracker for interactive login terminals (reaps dangling PTYs & holds ProbeLock).
    pub logins: Arc<UsageLogins>,
    /// Re-checks held queues after a login becomes usable again.
    pub recheck_holds: Arc<dyn Fn() + Send + Sync>,
}
droppen_http::substate!(AgyLoginState);

fn agy_native_only(account: &Account) -> Result<(), ApiError> {
    if account.provider != AccountProvider::Agy {
        return Err(ApiError::conflict(
            "this route is only for Antigravity accounts",
        ));
    }
    if account.kind != AccountKind::NativeLogin {
        return Err(ApiError::conflict(
            "only Antigravity native-login accounts use the interactive login wizard",
        ));
    }
    Ok(())
}

/// Start an interactive terminal running `agy acp --gemini-dir <account>/.gemini --login`.
#[api(
    id = "start_agy_login",
    group = "accounts",
    summary = "Start Antigravity interactive login for an account",
    responses(200 = "Terminal started for interactive Antigravity sign-in"),
    errors(
        404 = "Account not found",
        409 = "Account is not an Antigravity native-login account",
        500 = "Could not start the login terminal"
    )
)]
pub async fn start_agy_login(
    State(state): State<AgyLoginState>,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<AgyLoginStarted>, ApiError> {
    id.require_uuid()?;
    let Some(account) = state.accounts.get(&id).await else {
        return Err(account_not_found());
    };
    agy_native_only(&account)?;

    let env = acp_base_env(&state.paths.home);
    let Some(program) = resolve_on_path("agy", &env) else {
        return Err(ApiError::bad_request(
            "the `agy` CLI is not on PATH; install Antigravity CLI 1.5.26+ first",
        ));
    };

    let account_home = agy_home_dir_in(&state.paths, &id).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let gemini_dir = agy_gemini_dir_in(&state.paths, &id).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let cwd = state.accounts.usage_cwd(&id).map_err(|e| ApiError::bad_request(e.to_string()))?;
    tokio::fs::create_dir_all(&gemini_dir)
        .await
        .map_err(|e| ApiError::internal(format!("cannot prepare account directory: {e}")))?;
    tokio::fs::create_dir_all(&cwd)
        .await
        .map_err(|e| ApiError::internal(format!("cannot prepare login working directory: {e}")))?;

    let mut term_env = env;
    term_env.insert(AGY_FILE_TOKEN_ENV.to_string(), "1".to_string());
    term_env.insert("TERM".to_string(), "xterm-256color".to_string());

    let mut spec = CreateSpec::new(
        program.to_string_lossy().into_owned(),
        vec![
            "acp".to_string(),
            "--gemini-dir".to_string(),
            gemini_dir.to_string_lossy().into_owned(),
            "--disable-telemetry".to_string(),
            "--login".to_string(),
        ],
    );
    spec.cwd = Some(cwd.to_string_lossy().into_owned());
    spec.env = Some(term_env);
    spec.title = Some(format!("agy acp --login — {}", account.label));

    let terminal_id = state
        .logins
        .spawn_locked(
            &state.terminals,
            &id,
            &probe_lock_path(&account_home),
            LOGIN_LOCK_WAIT,
            state.logins.login_timeout(),
            spec,
        )
        .await
        .map_err(|err| match err {
            SpawnLoginError::Busy => ApiError::conflict(
                "a background usage probe is currently running for this account — wait a few seconds and try again",
            ),
            SpawnLoginError::LockIo(e) => ApiError::internal(format!("cannot prepare account lock: {e}")),
            SpawnLoginError::Terminal(e) => ApiError::internal(format!("cannot start Antigravity login terminal: {e}")),
        })?;

    Ok(Json(AgyLoginStarted { terminal_id }))
}

/// Verify an Antigravity native-login account by running `agy usage --json`
/// against its isolated directory, populating its quota windows immediately.
#[api(
    id = "verify_agy_login",
    group = "accounts",
    summary = "Verify Antigravity login for an account",
    responses(200 = "Verification result"),
    errors(
        404 = "Account not found",
        409 = "Account is not an Antigravity native-login account"
    )
)]
pub async fn verify_agy_login(
    State(state): State<AgyLoginState>,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<AgyVerifyResult>, ApiError> {
    id.require_uuid()?;
    let Some(account) = state.accounts.get(&id).await else {
        return Err(account_not_found());
    };
    agy_native_only(&account)?;

    let account_home = agy_home_dir_in(&state.paths, &id).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let roots = ProbeRoots::of(&state.paths);
    let probe = probe_agy_usage(&roots, Some(&account_home)).await;

    if probe.error.is_none() {
        let login = UsageLogin::Account(id.clone());
        state.quota.clear_probe_error(&login);
        state.quota.record_probe(&login, probe);
        let _ = state
            .accounts
            .update(
                &id,
                AccountPatch {
                    usage_enabled: Some(true),
                    ..Default::default()
                },
            )
            .await;
        let _ = state.accounts.limit_log().clear_class(&id, LimitClass::Auth);
        (state.recheck_holds)();
        return Ok(Json(AgyVerifyResult {
            logged_in: true,
            message: Optional(None),
        }));
    }

    let message = match probe.error {
        Some(QuotaProbeError::NotLoggedIn) => "not signed in yet — finish signing in via the terminal first".to_string(),
        _ if probe.rate_limited => "signed in, but Antigravity rate-limited the check — try again shortly".to_string(),
        _ => "could not run `agy usage --json` — check that `agy` 1.5.26+ is installed".to_string(),
    };
    Ok(Json(AgyVerifyResult {
        logged_in: false,
        message: Optional(Some(message)),
    }))
}

impl AgyLoginState {
    /// Register the Antigravity login wizard and verify routes.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        AgyLoginState: FromRef<S>,
    {
        router
            .post("/api/accounts/{id}/agy-login", start_agy_login)
            .post("/api/accounts/{id}/agy-verify", verify_agy_login)
    }
}
