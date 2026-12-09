//! Antigravity (`agy`)'s [`Login`] implementation for [`droppen_accounts`].

use std::path::Path;
use std::time::Duration;

use droppen_accounts::local_login::LocalLoginState;
use droppen_accounts::login::{LocalPlan, Login};
use droppen_accounts::quota::readings::SharedReading;
use droppen_accounts::quota::{CodexQuota, ProbeRoots, QuotaProbeError, UsageProbe};
use droppen_accounts::store::{agy_gemini_dir_in, AccountError, AccountKind, AccountLaunch, AccountProvider};
use droppen_accounts::verify::Verdict;
use droppen_base::env_block::EnvVar;
use droppen_base::process_env::Env;
use droppen_instance::paths::Paths;
use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::quota::{probe_agy_usage, AGY_FILE_TOKEN_ENV};

/// Map an Antigravity model id to its quota pool family (`"gemini"` or `"3p"`).
pub fn agy_model_family(model: Option<&str>) -> Option<&'static str> {
    let model = model?.trim();
    if model.is_empty() {
        return None;
    }
    let lower = model.to_ascii_lowercase();
    if lower.starts_with("claude") || lower.starts_with("gpt") || lower.starts_with("o1") || lower.starts_with("o3") || lower.starts_with("o4") {
        Some("3p")
    } else if lower.contains("gemini") || lower.contains("orchestrator") {
        Some("gemini")
    } else {
        None
    }
}

/// Antigravity (`agy`)'s [`Login`].
pub struct AgyLogin;

impl Login for AgyLogin {
    fn spawn_env(&self, kind: AccountKind, secret: &str, env: &[EnvVar]) -> Result<AccountLaunch, AccountError> {
        match kind {
            AccountKind::NativeLogin => Ok(AccountLaunch {
                provider: AccountProvider::Agy,
                env: vec![(AGY_FILE_TOKEN_ENV.to_string(), "1".to_string())],
                codex_args: Vec::new(),
                agy_args: Vec::new(),
            }),
            AccountKind::Env => Ok(AccountLaunch {
                provider: AccountProvider::Agy,
                env: kind.vars(secret, env),
                codex_args: Vec::new(),
                agy_args: vec!["--disable-telemetry".to_string()],
            }),
            AccountKind::OauthToken => Err(AccountError::Invalid(
                "an Antigravity account uses native login or an environment block, not a Claude OAuth token".to_string(),
            )),
        }
    }

    fn spawn_launch(
        &self,
        paths: &Paths,
        account_id: &str,
        kind: AccountKind,
        secret: &str,
        env: &[EnvVar],
    ) -> Result<AccountLaunch, AccountError> {
        match kind {
            AccountKind::NativeLogin => {
                let gemini_dir = agy_gemini_dir_in(paths, account_id)?;
                Ok(AccountLaunch {
                    provider: AccountProvider::Agy,
                    env: vec![(AGY_FILE_TOKEN_ENV.to_string(), "1".to_string())],
                    codex_args: Vec::new(),
                    agy_args: vec![
                        "--gemini-dir".to_string(),
                        gemini_dir.to_string_lossy().into_owned(),
                        "--disable-telemetry".to_string(),
                    ],
                })
            }
            other => self.spawn_env(other, secret, env),
        }
    }

    fn verify<'a>(&'a self, _paths: &'a Paths, launch: &'a AccountLaunch, _secrets: &'a [&'a str]) -> BoxFuture<'a, Verdict> {
        Box::pin(async move {
            if launch.provider != AccountProvider::Agy {
                return Verdict::Invalid("credential does not belong to Antigravity".to_string());
            }
            // Native-login accounts are verified interactively via
            // `POST /api/accounts/{id}/agy-verify`; env accounts are stored and
            // validated on first session start if no live probe ran.
            Verdict::Valid
        })
    }

    fn local_state(&self, refused_at: Option<i64>, local_reading: &SharedReading) -> LocalLoginState {
        let reading_at = local_reading.newest().map(|w| w.read_at_ms);
        let probe_signed_out_at = (local_reading.probe_error == Some(QuotaProbeError::NotLoggedIn))
            .then_some(local_reading.probe_error_at_ms.or(local_reading.probed_at_ms))
            .flatten();
        let signed_out_at = match (refused_at, probe_signed_out_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        match (reading_at, signed_out_at) {
            (Some(read), Some(out)) if read > out => LocalLoginState::SignedIn,
            (_, Some(_)) => LocalLoginState::SignedOut,
            (Some(_), None) => LocalLoginState::SignedIn,
            (None, None) => LocalLoginState::Unknown,
        }
    }

    fn probe<'a>(&'a self, roots: &'a ProbeRoots, config_dir: Option<&'a Path>) -> Option<BoxFuture<'a, UsageProbe>> {
        Some(Box::pin(probe_agy_usage(roots, config_dir)))
    }

    fn local_plan<'a>(&'a self, _paths: &'a Paths) -> Option<BoxFuture<'a, LocalPlan>> {
        None
    }

    fn plan_label(&self, _subscription: Option<&str>, _tier: Option<&str>) -> Option<String> {
        None
    }

    fn local_quota<'a>(&'a self, _roots: &'a ProbeRoots) -> Option<BoxFuture<'a, Option<CodexQuota>>> {
        None
    }

    fn app_server_call<'a>(
        &'a self,
        _program: &'a Path,
        _cwd: &'a Path,
        _env: &'a Env,
        _method: &'a str,
        _timeout: Duration,
    ) -> Option<BoxFuture<'a, Option<Value>>> {
        None
    }

    fn rotates(&self) -> bool {
        true
    }

    fn model_family(&self, model: Option<&str>) -> Option<&'static str> {
        agy_model_family(model)
    }

    fn reads_per_login(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_agy_models_to_quota_families() {
        assert_eq!(agy_model_family(Some("gemini-4-neon-high")), Some("gemini"));
        assert_eq!(agy_model_family(Some("gemini-pro-orchestrator-neon")), Some("gemini"));
        assert_eq!(agy_model_family(Some("claude-opus-5-5-high")), Some("3p"));
        assert_eq!(agy_model_family(Some("gpt-5")), Some("3p"));
        assert_eq!(agy_model_family(None), None);
    }

    #[test]
    fn native_login_spawn_launch_isolates_gemini_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let id = "11111111-2222-4333-8444-555555555555";
        let launch = AgyLogin
            .spawn_launch(&paths, id, AccountKind::NativeLogin, "", &[])
            .expect("launch");
        assert_eq!(launch.provider, AccountProvider::Agy);
        assert!(launch.env.iter().any(|(k, v)| k == AGY_FILE_TOKEN_ENV && v == "1"));
        assert_eq!(launch.agy_args[0], "--gemini-dir");
        assert!(launch.agy_args[1].ends_with(&format!("accounts/{id}/agy/.gemini")));
    }
}
