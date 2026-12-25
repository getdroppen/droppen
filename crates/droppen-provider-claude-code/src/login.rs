//! Claude Code's part of the accounts: how a credential starts `claude`, and
//! the check that proves one works before it is kept.

use futures_util::future::BoxFuture;

use droppen_accounts::login::{local_state_from_reading, LocalPlan, Login};
use droppen_accounts::local_login::LocalLoginState;
use droppen_accounts::quota::readings::SharedReading;
use crate::quota::ClaudeUsageProbeExt;
use droppen_accounts::rotation::FAMILIES;
use droppen_accounts::quota::{CliTextExt, ProbeRoots, UsageProbe};
#[cfg(test)]
use droppen_accounts::quota::QuotaProbeError;
use droppen_accounts::store::{AccountError, AccountKind, AccountLaunch, AccountProvider};
use droppen_base::env_block::EnvVar;
use droppen_accounts::verify::{CliOutput, NoAnswer, Scratch, Verdict, PROBE_PROMPT, PROBE_RETRIES};
use crate::claude_roots::ClaudeRoots;
use droppen_base::process_env::{claude_env, clean_env_bare, resolve_on_path};
use droppen_instance::paths::Paths;
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

/// What `ANTHROPIC_BASE_URL` is called, for a claude account that names one.
pub const CLAUDE_BASE_URL_ENV: &str = "ANTHROPIC_BASE_URL";

/// How often the CLI retries a failed API request; ten times unless told
/// otherwise. A CLI too old to know the variable ignores it.
const MAX_RETRIES_ENV: &str = "CLAUDE_CODE_MAX_RETRIES";

/// `--no-session-persistence` keeps the probe out of the session list, exactly
/// as the quota probe does.
const PROBE_ARGS: [&str; 5] = ["-p", PROBE_PROMPT, "--output-format", "json", "--no-session-persistence"];

/// The one misconfiguration whose symptom names the wrong thing entirely.
///
/// `ANTHROPIC_BASE_URL` is a *root*: the SDK inside claude appends
/// `/v1/messages` to it. A gateway's documentation almost always shows the
/// endpoint as `https://host/v1`, so pasting that in is the obvious move and
/// produces `https://host/v1/v1/messages` — a 404, which the CLI reports as
/// "There's an issue with the selected model". The user then spends their time
/// on the model picker, which is the one place the problem is not.
///
/// So it is said here, where the block is in hand, and said as a *prefix* to
/// whatever the CLI actually complained about rather than instead of it: this
/// is a guess about a plausible mistake, not a verdict, and the CLI's own words
/// are still the evidence.
const CLAUDE_BASE_URL_HINT: &str = "ANTHROPIC_BASE_URL ends with /v1 — claude appends /v1/messages itself, so drop the trailing /v1. ";

/// Said after a failure of a launch that names its own API address: a wrong
/// one is the usual cause, and the CLI's words never mention the variable.
const CLAUDE_BASE_URL_ADVICE: &str = "Check ANTHROPIC_BASE_URL in the environment block.";

/// The hint, as what a launch can say about its own `ANTHROPIC_BASE_URL`.
///
/// An extension trait rather than inherent methods: the launch is the
/// accounts' type, and the hint is Claude Code's.
trait BaseUrlHintExt {
    /// This launch's `ANTHROPIC_BASE_URL`, unless it names none or a blank one.
    fn base_url(&self) -> Option<&str>;

    /// Put [`CLAUDE_BASE_URL_ADVICE`] after a verdict the address may explain.
    /// Left out for a `/v1` root, whose own hint already names the variable.
    fn with_base_url_advice(&self, verdict: Verdict) -> Verdict;

    /// Whether this launch's `ANTHROPIC_BASE_URL` is a root with `/v1` already on it.
    ///
    /// The scheme is stripped first so that `https://v1` — a host called `v1`, which
    /// is legal and would otherwise end in the same three characters — is not read
    /// as a path. A trailing slash is the same URL, so it goes too.
    fn base_url_has_v1(&self) -> bool;

    /// Put the hint in front of a verdict that did not go well.
    ///
    /// Never a refusal of its own: a `/v1` root is unusual rather than wrong — a
    /// relay is free to serve `/v1/v1/messages` — and this method only ever
    /// changes what a failure *says*. A credential that works is left alone, hint
    /// or no hint, because there is nothing to explain.
    fn with_base_url_hint(&self, verdict: Verdict) -> Verdict;
}

impl BaseUrlHintExt for AccountLaunch {
    fn base_url(&self) -> Option<&str> {
        let (_, value) = self.env.iter().find(|(key, _)| key == CLAUDE_BASE_URL_ENV)?;
        Some(value.trim()).filter(|url| !url.is_empty())
    }

    fn with_base_url_advice(&self, verdict: Verdict) -> Verdict {
        if self.base_url().is_none() || self.base_url_has_v1() {
            return verdict;
        }
        verdict.with_advice(CLAUDE_BASE_URL_ADVICE)
    }

    fn base_url_has_v1(&self) -> bool {
        let Some(url) = self.base_url() else {
            return false;
        };
        let url = url.trim_end_matches('/');
        let path = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
        path.ends_with("/v1")
    }

    fn with_base_url_hint(&self, verdict: Verdict) -> Verdict {
        if !self.base_url_has_v1() {
            return verdict;
        }
        match verdict {
            Verdict::Valid => Verdict::Valid,
            Verdict::Invalid(reason) => Verdict::Invalid(format!("{CLAUDE_BASE_URL_HINT}{reason}")),
            Verdict::Unverifiable(why) => Verdict::Unverifiable(format!("{CLAUDE_BASE_URL_HINT}{why}")),
        }
    }
}

/// Whether the CLI's complaint is about the *credential* rather than about
/// itself, the network or its arguments.
///
/// Deliberately the narrow direction: a miss stores an unchecked credential and
/// says so, while a false positive refuses a working token with no way around it.
fn is_credential_refusal(text: &str) -> bool {
    // A certificate that ran out is the gateway's, not the credential's.
    let lower = text.to_ascii_lowercase().replace("certificate has expired", "");
    const MARKERS: [&str; 12] = [
        "authentication",
        "authenticate",
        "unauthorized",
        "forbidden",
        "invalid api key",
        "invalid bearer",
        "invalid token",
        "invalid_api_key",
        "expired",
        "oauth",
        "/login",
        "not logged in",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker)) || lower.mentions_status("401", None) || lower.mentions_status("403", None)
}

/// The part of `claude -p --output-format json` a failed check is read for.
///
/// The JSON around the CLI's words is not evidence: a `"duration_ms":401` would
/// read as a status code, and the words come so late in the line that a quote
/// of its start never reached them.
#[derive(Deserialize)]
struct CliResult {
    /// What the CLI would have shown a person.
    result: String,
    /// The HTTP status behind a failure, when a server answered at all.
    #[serde(default)]
    api_error_status: Option<u16>,
}

/// Claude Code's [`Login`].
pub struct ClaudeCodeLogin;

impl ClaudeCodeLogin {
    /// One `claude -p ping` with the credential in the environment.
    async fn check(&self, paths: &Paths, launch: &AccountLaunch, secrets: &[&str]) -> Verdict {
        if resolve_on_path("claude", &clean_env_bare()).is_none() {
            return Verdict::Unverifiable("the `claude` CLI is not on PATH, so the token cannot be checked".to_string());
        }
        let scratch = match Scratch::make(paths).await {
            Ok(scratch) => scratch,
            Err(error) => return Verdict::Unverifiable(format!("cannot prepare the check's config directory: {error}")),
        };

        let env = claude_env(
            [("CLAUDE_CONFIG_DIR".to_string(), scratch.config_dir().to_string_lossy().into_owned())]
                .into_iter()
                .chain(launch.env.iter().cloned())
                // Last, so that a block written for long unattended sessions does
                // not set how long this one request may take.
                .chain([(MAX_RETRIES_ENV.to_string(), PROBE_RETRIES.to_string())]),
        );
        match droppen_accounts::verify::run_cli_probe("claude", PROBE_ARGS, &scratch.cwd(), &env).await {
            Ok((success, stdout, stderr)) => self.verdict(launch, success, &stdout, &stderr, secrets),
            Err(NoAnswer::TimedOut) => launch.with_base_url_advice(NoAnswer::TimedOut.into()),
            Err(not_started) => not_started.into(),
        }
    }

    /// What one finished `claude -p ping` says about the credential `launch` ran
    /// it with: a clean exit is a request that went through, and a failure is
    /// read for what the CLI says about it.
    fn verdict(&self, launch: &AccountLaunch, success: bool, stdout: &str, stderr: &str, secrets: &[&str]) -> Verdict {
        if success {
            return Verdict::Valid;
        }
        let said = serde_json::from_str::<CliResult>(stdout.trim())
            .ok()
            .filter(|said| !said.result.trim().is_empty());
        // The result is the CLI's whole answer: beside it, stderr holds only
        // warnings, which would otherwise be quoted in its place.
        let (stdout, stderr) = match &said {
            Some(said) => (said.result.as_str(), ""),
            None => (stdout, stderr),
        };
        // An account over its request limit is a working account, and a refusal here
        // would send the user back through a wizard that cannot help.
        if stdout.is_rate_limited() || stderr.is_rate_limited() {
            return Verdict::Unverifiable("the account is rate-limited, so the token could not be checked".to_string());
        }
        let quoted = CliOutput { stdout, stderr }.reason(secrets);
        // A non-zero exit is not a verdict on the credential unless the CLI said so.
        // An older CLI that does not know one of these flags, a DNS failure behind a
        // proxy, a crash — all exit non-zero, and turning any of them into a refusal
        // would lock the user out of adding an account at all.
        // Neither is a server that broke down, whose name the CLI quotes: a host
        // called `oauth.example.com` would read as a complaint about the login.
        let server_error = said.as_ref().and_then(|said| said.api_error_status).is_some_and(|status| status >= 500);
        let refused = !server_error && (is_credential_refusal(stdout) || is_credential_refusal(stderr));
        launch.with_base_url_advice(if refused {
            Verdict::Invalid(format!("the token was refused: {quoted}"))
        } else {
            Verdict::Unverifiable(format!("the check itself failed, so the token was not tested: {quoted}"))
        })
    }
}

impl Login for ClaudeCodeLogin {
    /// The credential as it stands, and nothing on the command line: claude
    /// reads a token or a block out of its environment by itself.
    ///
    /// Never refused. A block is handed over as it stands — a token, a
    /// gateway's four variables, a Bedrock setup with no token at all: the CLI
    /// is the thing that knows which of those work, and second-guessing it here
    /// would refuse configurations that are fine.
    fn spawn_env(&self, kind: AccountKind, secret: &str, env: &[EnvVar]) -> Result<AccountLaunch, AccountError> {
        Ok(AccountLaunch {
            provider: AccountProvider::Claude,
            env: kind.vars(secret, env),
            extra_args: Vec::new(),
        })
    }

    /// One `claude -p ping`, with a hint in front of a failure when the block's
    /// `ANTHROPIC_BASE_URL` already ends in `/v1`.
    fn verify<'a>(&'a self, paths: &'a Paths, launch: &'a AccountLaunch, secrets: &'a [&'a str]) -> BoxFuture<'a, Verdict> {
        Box::pin(async move { launch.with_base_url_hint(self.check(paths, launch, secrets).await) })
    }

    /// The local login's state from its evidence, newest first: a refused
    /// credential (`refused_at`, when an active `auth` rest on it was seen), a
    /// `/usage` probe that found nobody signed in, and every reading a session
    /// or a probe made (`local_reading`, Claude Code's own reading of that
    /// login). Ties go to the refusal, the direction that costs a click rather
    /// than a failed session.
    fn local_state(&self, refused_at: Option<i64>, local_reading: &SharedReading) -> LocalLoginState {
        local_state_from_reading(refused_at, local_reading)
    }

    /// `claude -p /usage` against that config root ([`ClaudeUsageProbeExt::claude_usage`]).
    fn probe<'a>(&'a self, roots: &'a ProbeRoots, config_dir: Option<&'a Path>) -> Option<BoxFuture<'a, UsageProbe>> {
        Some(Box::pin(roots.claude_usage(config_dir)))
    }

    /// The two fields of the user's own `~/.claude/.credentials.json` that
    /// name the plan.
    fn local_plan<'a>(&'a self, paths: &'a Paths) -> Option<BoxFuture<'a, LocalPlan>> {
        Some(Box::pin(async move {
            let mut plan = None;
            let mut tier = None;
            // Read-only, and only these two fields: the credentials file is the
            // user's own login and nothing here may touch the rest of it.
            if let Ok(raw) = tokio::fs::read_to_string(ClaudeRoots::of(paths).local_credentials()).await {
                if let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&raw) {
                    if let Some(Value::Object(oauth)) = root.get("claudeAiOauth") {
                        let subscription_type = oauth.get("subscriptionType").and_then(Value::as_str).filter(|s| !s.is_empty());
                        tier = oauth
                            .get("rateLimitTier")
                            .and_then(Value::as_str)
                            .filter(|t| !t.is_empty())
                            .map(str::to_owned);
                        if subscription_type.is_some() || tier.is_some() {
                            plan = self.plan_label(subscription_type, tier.as_deref());
                        }
                    }
                }
            }
            LocalPlan { plan, tier }
        }))
    }

    /// `Max 20x` from `subscriptionType: "max"` plus `rateLimitTier: "…20x…"`,
    /// as `claude auth status` and the credentials file report them. Always a
    /// label: a login with neither is `Claude`.
    fn plan_label(&self, subscription_type: Option<&str>, tier: Option<&str>) -> Option<String> {
        let base = match subscription_type {
            Some(value) if !value.is_empty() => {
                let mut chars = value.chars();
                let first = chars.next().expect("non-empty").to_uppercase().to_string();
                format!("{first}{}", chars.as_str())
            }
            _ => "Claude".to_string(),
        };
        static MULT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let re = MULT.get_or_init(|| regex::Regex::new(r"(\d+)x").expect("valid multiplier pattern"));
        Some(match tier.and_then(|tier| re.captures(tier)) {
            Some(caps) => format!("{base} {}x", &caps[1]),
            None => base,
        })
    }

    /// A claude session moves, on a limit and off a resting default.
    fn rotates(&self) -> bool {
        true
    }

    /// `claude-fable-5-1`, `fable`, `opus[1m]` and `claude-opus-4-1` all say
    /// which family they are; a custom gateway model and the CLI's default
    /// name none.
    fn model_family(&self, model: Option<&str>) -> Option<&'static str> {
        let lower = model?.to_ascii_lowercase();
        FAMILIES.into_iter().find(|family| lower.contains(family))
    }

    /// Every claude login keeps its own `/usage` reading.
    fn reads_per_login(&self) -> bool {
        true
    }
}

#[cfg(test)]
#[path = "login_tests.rs"]
mod tests;
