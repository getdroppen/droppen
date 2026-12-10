//! Antigravity (`agy`)'s [`Login`] implementation for [`droppen_accounts`].

use std::path::Path;

use droppen_accounts::local_login::LocalLoginState;
use droppen_accounts::login::{local_state_from_reading, Login};
use droppen_accounts::quota::readings::SharedReading;
use droppen_accounts::quota::{ProbeRoots, UsageProbe};
use droppen_accounts::store::{agy_gemini_dir_in, AccountError, AccountKind, AccountLaunch, AccountProvider};
use droppen_accounts::verify::Verdict;
use droppen_base::env_block::EnvVar;
use droppen_instance::paths::Paths;
use futures_util::future::BoxFuture;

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
            // Local Antigravity runs directly against `~/.gemini` with neither
            // `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1` nor `--gemini-dir`.
            AccountKind::Local => Ok(AccountLaunch {
                provider: AccountProvider::Agy,
                env: Vec::new(),
                extra_args: Vec::new(),
            }),
            AccountKind::NativeLogin => Ok(AccountLaunch {
                provider: AccountProvider::Agy,
                env: vec![(AGY_FILE_TOKEN_ENV.to_string(), "1".to_string())],
                extra_args: Vec::new(),
            }),
            AccountKind::Env => Ok(AccountLaunch {
                provider: AccountProvider::Agy,
                env: kind.vars(secret, env),
                extra_args: vec!["--disable-telemetry".to_string()],
            }),
            AccountKind::OauthToken => Err(AccountError::Invalid(
                "an Antigravity account uses local login, native login, or an environment block, not a Claude OAuth token".to_string(),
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
                    extra_args: vec![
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
        local_state_from_reading(refused_at, local_reading)
    }

    fn probe<'a>(&'a self, roots: &'a ProbeRoots, config_dir: Option<&'a Path>) -> Option<BoxFuture<'a, UsageProbe>> {
        Some(Box::pin(probe_agy_usage(roots, config_dir)))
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
        assert_eq!(launch.extra_args[0], "--gemini-dir");
        assert!(launch.extra_args[1].ends_with(&format!("accounts/{id}/agy/.gemini")));
    }

    #[test]
    fn local_launch_never_injects_file_token_env_or_gemini_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let id = "22222222-3333-4444-8555-666666666666";
        let launch = AgyLogin
            .spawn_launch(&paths, id, AccountKind::Local, "", &[])
            .expect("local launch");
        assert_eq!(launch.provider, AccountProvider::Agy);
        assert!(
            !launch.env.iter().any(|(k, _)| k == AGY_FILE_TOKEN_ENV),
            "AGY Local must never inject {AGY_FILE_TOKEN_ENV}: {:?}",
            launch.env
        );
        assert!(
            !launch.extra_args.iter().any(|arg| arg == "--gemini-dir"),
            "AGY Local must never pass --gemini-dir: {:?}",
            launch.extra_args
        );
    }
}
