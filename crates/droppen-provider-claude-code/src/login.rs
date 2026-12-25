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
mod tests {
    use super::*;
    use droppen_base::env_block::parse_env_block;
    use droppen_accounts::verify::StubCli;
    use droppen_base::process_env::set_child_path;
    use droppen_accounts::quota::{QuotaReadingSource, QuotaWindow};

    #[test]
    fn model_ids_and_aliases_name_their_family() {
        let family = |model| ClaudeCodeLogin.model_family(model);
        assert_eq!(family(Some("claude-fable-5-1")), Some("fable"));
        assert_eq!(family(Some("fable")), Some("fable"));
        assert_eq!(family(Some("opus[1m]")), Some("opus"));
        assert_eq!(family(Some("claude-sonnet-4-5-20250929")), Some("sonnet"));
        assert_eq!(family(Some("Claude-Haiku-4-5")), Some("haiku"));
        assert_eq!(family(Some("glm-4.6")), None, "a gateway's model is nobody's family");
        assert_eq!(family(None), None);
    }

    /// A CLI that fell over is not a CLI that turned the credential down.
    ///
    /// The failure mode being kept out: an older `claude` that does not know one
    /// of the probe's flags exits non-zero on *every* token, and reading that as
    /// a refusal would lock the user out of adding an account at all.
    #[test]
    fn only_the_cli_talking_about_credentials_counts_as_a_refusal() {
        assert!(is_credential_refusal("Invalid bearer token"));
        assert!(is_credential_refusal("API Error: 401 {\"type\":\"error\"}"));
        assert!(is_credential_refusal("Authentication failed"));
        assert!(is_credential_refusal("OAuth token has expired · please run /login"));
        assert!(is_credential_refusal("403 Forbidden"));

        assert!(!is_credential_refusal("error: unknown option '--no-session-persistence'"));
        assert!(!is_credential_refusal("getaddrinfo ENOTFOUND api.anthropic.com"));
        assert!(!is_credential_refusal("Killed: 9"));
        assert!(
            !is_credential_refusal("wrote 2401 tokens to the transcript"),
            "a status code is three digits standing on their own, not any three digits"
        );
    }

    /// Each marker is enough on its own: every line here is matched by exactly
    /// one of them, so a marker that goes missing turns its line into a miss.
    #[test]
    fn each_refusal_marker_counts_on_its_own() {
        for text in [
            "authentication_error",
            "could not authenticate",
            "Request failed: Unauthorized",
            "Forbidden",
            "Invalid API key",
            "invalid bearer",
            "Invalid token",
            "invalid_api_key",
            "Session expired",
            "OAuth error",
            "Please run /login",
            "Not logged in",
            "API Error: 401",
            "API Error: 403",
        ] {
            assert!(is_credential_refusal(text), "{text}");
        }
    }

    /// A finished check is judged by its exit status first, then, on a
    /// failure, by its words: over its limit is a working account, a refusal
    /// is quoted without the credential, and anything else proves nothing.
    #[test]
    fn a_finished_check_is_judged_by_its_exit_and_then_its_words() {
        let login = ClaudeCodeLogin;
        assert_eq!(login.verdict(&oauth_launch(), true, "{\"result\":\"pong\"}", "", &[]), Verdict::Valid);
        assert_eq!(
            login.verdict(&oauth_launch(), true, "", "unauthorized", &[]),
            Verdict::Valid,
            "a clean exit is a request that went through, whatever was printed beside it"
        );

        let refused = login.verdict(
            &oauth_launch(),
            false,
            "",
            "API Error: 401 Unauthorized for not-a-real-token",
            &["not-a-real-token"],
        );
        let Verdict::Invalid(why) = refused else { panic!("a refusal: {refused:?}") };
        assert!(why.starts_with("the token was refused: "), "{why}");
        assert!(!why.contains("not-a-real-token"), "the credential is taken out: {why}");

        assert_eq!(
            login.verdict(&oauth_launch(), false, "", "HTTP 429 Too Many Requests: unauthorized", &[]),
            Verdict::Unverifiable("the account is rate-limited, so the token could not be checked".to_string()),
            "a rate limit outranks words that would otherwise be a refusal"
        );
        let failed = login.verdict(&oauth_launch(), false, "", "getaddrinfo ENOTFOUND api.anthropic.com", &[]);
        let Verdict::Unverifiable(why) = failed else { panic!("no verdict: {failed:?}") };
        assert!(
            why.starts_with("the check itself failed, so the token was not tested: getaddrinfo ENOTFOUND"),
            "{why}"
        );
    }

    /// The hint goes in front of whatever the check concludes, including the
    /// verdicts it reaches without running the CLI, and only for a `/v1` root.
    #[tokio::test]
    async fn a_check_that_cannot_run_proves_nothing_and_still_carries_the_hint() {
        // An empty `PATH`, whatever this machine has installed, so the words
        // can only be claude's own check stopping. The override is this test
        // thread's own (`process_env`).
        let empty = tempfile::tempdir().expect("a PATH directory with nothing in it");
        set_child_path(Some(empty.path().to_string_lossy().into_owned()));
        let home = tempfile::tempdir().expect("tempdir");
        let paths = droppen_accounts::verify::paths_where_no_scratch_can_be_made(home.path());
        let not_on_path = "the `claude` CLI is not on PATH, so the token cannot be checked";

        let verdict = ClaudeCodeLogin.verify(&paths, &launch("https://gw.example.com/v1"), &[]).await;
        assert_eq!(verdict, Verdict::Unverifiable(format!("{CLAUDE_BASE_URL_HINT}{not_on_path}")), "the hint goes first");

        let verdict = ClaudeCodeLogin.verify(&paths, &launch("https://gw.example.com"), &[]).await;
        assert_eq!(verdict, Verdict::Unverifiable(not_on_path.to_string()), "a root gets no hint");
    }

    /// The check is one `claude -p ping` with the probe's own arguments, in a
    /// fresh config directory and an empty working directory under the
    /// instance's data, both gone once it answers, with the credential in its
    /// environment — and a refusal is quoted back without that credential.
    #[tokio::test]
    async fn the_check_runs_claude_in_a_scratch_of_its_own() {
        let claude = StubCli::new(
            "claude",
            &["CLAUDE_CONFIG_DIR", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_MAX_RETRIES"],
            "printf 'API Error: 401 Unauthorized for %s\\n' \"$ANTHROPIC_AUTH_TOKEN\" >&2\nexit 1\n",
        );
        set_child_path(Some(claude.path()));
        let home = tempfile::tempdir().expect("tempdir");
        // Canonical, because the stub reports its working directory physically.
        let paths = Paths::new(home.path().canonicalize().expect("canonical home"));
        let token = "not-a-real-gateway-token";
        let block = parse_env_block(&format!(
            "ANTHROPIC_AUTH_TOKEN={token}\nANTHROPIC_BASE_URL=https://gw.example.com\nCLAUDE_CODE_MAX_RETRIES=15"
        ))
        .expect("block");
        let launch = ClaudeCodeLogin.spawn_env(AccountKind::Env, "", &block).expect("a launch");

        let verdict = ClaudeCodeLogin.verify(&paths, &launch, &[token]).await;
        assert_eq!(
            verdict,
            Verdict::Invalid(
                "the token was refused: API Error: 401 Unauthorized for [redacted] · Check ANTHROPIC_BASE_URL in the environment block.".to_string()
            )
        );
        assert_eq!(
            claude.recorded("argv").lines().collect::<Vec<_>>(),
            ["-p", "ping", "--output-format", "json", "--no-session-persistence"]
        );
        assert!(claude.recorded("ANTHROPIC_AUTH_TOKEN") == token, "the credential reached the CLI");
        assert_eq!(
            claude.recorded("CLAUDE_CODE_MAX_RETRIES"),
            "2",
            "a check gives up in seconds, whatever the block says about sessions"
        );
        let config = std::path::PathBuf::from(claude.recorded("CLAUDE_CONFIG_DIR"));
        let scratch = config.parent().expect("the scratch");
        assert_eq!(scratch.parent(), Some(paths.data_dir().join("verify").as_path()));
        assert_eq!(config, scratch.join("claude"));
        assert_eq!(std::path::PathBuf::from(claude.recorded("cwd").trim_end()), scratch.join("cwd"));
        assert!(!scratch.exists(), "the scratch goes once the check has answered");
    }

    /// What claude 2.1.354 prints for a request that failed, around `result`.
    fn printed(duration_ms: u32, status: &str, result: &str) -> String {
        format!(
            r#"{{"duration_api_ms":0,"stop_reason":"stop_sequence","session_id":"d863213b-336f-41bc-8eb1-2fe066fe9ef8","total_cost_usd":0,"usage":{{"output_tokens_details":{{"thinking_tokens":0}},"input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":0,"server_tool_use":{{"web_search_requests":0,"web_fetch_requests":0}},"service_tier":"standard"}},"is_error":true,"num_turns":1,"subtype":"success","api_error_status":{status},"result":"{result}","type":"result","duration_ms":{duration_ms}}}"#
        )
    }

    /// The verdict on a stand-in `claude` that prints this and fails.
    async fn verdict_on(launch: &AccountLaunch, stdout: &str, stderr: &str, secrets: &[&str]) -> Verdict {
        let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
        let tail = format!("printf '%s' {}\nprintf '%s' {} >&2\nexit 1\n", quote(stdout), quote(stderr));
        let claude = StubCli::new("claude", &[], &tail);
        set_child_path(Some(claude.path()));
        let home = tempfile::tempdir().expect("tempdir");
        ClaudeCodeLogin.verify(&Paths::new(home.path().to_path_buf()), launch, secrets).await
    }

    /// A wrong address, a closed port and an untrusted certificate each reach
    /// the user in the CLI's own words, followed by the variable to look at —
    /// and none of them is held against the credential.
    #[tokio::test]
    async fn a_wrong_address_is_reported_in_the_clis_own_words() {
        for words in [
            "API Error: Can't reach the API server — check your internet or DNS (ENOTFOUND)",
            "API Error: Connection refused — a firewall or proxy may be blocking it (ECONNREFUSED)",
            "API Error: Unable to connect to API: Self-signed certificate detected (DEPTH_ZERO_SELF_SIGNED_CERT)",
            "API Error: Unable to connect to API: SSL certificate has expired",
        ] {
            assert_eq!(
                verdict_on(&launch("https://gw.example.com"), &printed(94, "null", words), "", &[]).await,
                Verdict::Unverifiable(format!(
                    "the check itself failed, so the token was not tested: {words} · Check ANTHROPIC_BASE_URL in the environment block."
                ))
            );
        }
    }

    /// A gateway that turns the key down is a refusal, with the same pointer, and
    /// a credential the gateway repeats is taken out of the words.
    #[tokio::test]
    async fn a_refused_key_is_reported_in_the_clis_own_words() {
        for (words, shown) in [
            ("Not logged in · Please run /login", "Not logged in · Please run /login"),
            (
                "Failed to authenticate. API Error: 401 key Bearer hunter2-gateway-issued-value is not known here",
                "Failed to authenticate. API Error: 401 key Bearer [redacted] is not known here",
            ),
        ] {
            let stdout = printed(94, "401", words);
            assert_eq!(
                verdict_on(&launch("https://gw.example.com"), &stdout, "", &["hunter2-gateway-issued-value"]).await,
                Verdict::Invalid(format!(
                    "the token was refused: {shown} · Check ANTHROPIC_BASE_URL in the environment block."
                ))
            );
        }
    }

    /// Only the CLI's words count. The JSON around them has numbers that look
    /// like a status code, stderr has warnings, and a gateway that broke down is
    /// quoted by a name that may sound like a login.
    #[tokio::test]
    async fn what_surrounds_the_clis_words_is_not_held_against_the_credential() {
        let offline = "API Error: Can't reach the API server (ENOTFOUND)";
        let broken = "API Error: 500 Internal server error. Check your inference gateway (oauth.example.com).";
        for (stdout, stderr, why) in [
            (printed(401, "null", offline), "", offline),
            (printed(403, "null", offline), "", offline),
            (printed(429, "null", offline), "", offline),
            (printed(94, "null", offline), "warning: your sign-in has expired", offline),
            (printed(94, "500", broken), "", broken),
            // A result with nothing in it, and an answer that is not JSON at
            // all, are read as they always were.
            (printed(94, "null", ""), "error: unknown option", "error: unknown option"),
            ("Killed: 9".to_string(), "", "Killed: 9"),
        ] {
            assert_eq!(
                verdict_on(&oauth_launch(), &stdout, stderr, &[]).await,
                Verdict::Unverifiable(format!("the check itself failed, so the token was not tested: {why}"))
            );
        }
        assert_eq!(
            verdict_on(
                &launch("https://gw.example.com"),
                &printed(94, "429", "API Error: Request rejected (429) · Too many requests"),
                "",
                &[]
            )
            .await,
            Verdict::Unverifiable("the account is rate-limited, so the token could not be checked".to_string()),
            "an address that answers with a limit is the right one"
        );
    }

    /// A gateway that takes the request and never answers still ends in a timeout,
    /// which points at the address too.
    #[tokio::test(start_paused = true)]
    async fn a_check_that_times_out_points_at_the_address() {
        let claude = StubCli::new("claude", &[], "while :; do :; done\n");
        set_child_path(Some(claude.path()));
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());

        let timed_out = "the check timed out before the CLI answered";
        assert_eq!(
            ClaudeCodeLogin.verify(&paths, &launch("https://gw.example.com"), &[]).await,
            Verdict::Unverifiable(format!("{timed_out} · Check ANTHROPIC_BASE_URL in the environment block."))
        );
        assert_eq!(
            ClaudeCodeLogin.verify(&paths, &oauth_launch(), &[]).await,
            Verdict::Unverifiable(timed_out.to_string()),
            "a token names no address to look at"
        );
    }

    /// The advice is for a launch that names an address, said once.
    #[test]
    fn the_address_advice_follows_only_a_block_that_names_one() {
        let failed = || Verdict::Unverifiable("the check itself failed".to_string());
        assert_eq!(launch("https://gw.example.com").with_base_url_advice(Verdict::Valid), Verdict::Valid);
        assert_eq!(
            launch("").with_base_url_advice(failed()),
            failed(),
            "a blank one is the vendor's own address"
        );
        assert_eq!(oauth_launch().with_base_url_advice(failed()), failed());
        assert_eq!(
            launch("https://gw.example.com/v1").with_base_url_advice(failed()),
            failed(),
            "the /v1 hint already names the variable"
        );
    }

    /// A stored token, which names no address of its own.
    fn oauth_launch() -> AccountLaunch {
        AccountLaunch {
            provider: AccountProvider::Claude,
            env: vec![("CLAUDE_CODE_OAUTH_TOKEN".to_string(), "sk-ant-oat01-whatever".to_string())],
            extra_args: Vec::new(),
        }
    }

    /// A block whose base URL already carries the path claude appends.
    fn launch(base_url: &str) -> AccountLaunch {
        AccountLaunch {
            provider: AccountProvider::Claude,
            env: vec![
                ("ANTHROPIC_AUTH_TOKEN".to_string(), "hunter2-gateway-issued-value".to_string()),
                (CLAUDE_BASE_URL_ENV.to_string(), base_url.to_string()),
            ],
            extra_args: Vec::new(),
        }
    }

    /// The 404 that reads as a model problem: `<base>/v1` + `/v1/messages`.
    #[test]
    fn a_base_url_that_already_ends_in_v1_is_pointed_out_before_the_clis_own_words() {
        for url in [
            "https://gw.example.com/v1",
            "https://gw.example.com/v1/",
            " https://gw.example.com/api/v1 ",
            "http://10.0.0.2:8000/v1",
        ] {
            assert!(launch(url).base_url_has_v1(), "{url} needs the hint");
        }
        let refused = launch("https://gw/v1").with_base_url_hint(Verdict::Invalid("the token was refused: 401".to_string()));
        assert_eq!(
            refused,
            Verdict::Invalid(format!("{CLAUDE_BASE_URL_HINT}the token was refused: 401")),
            "a prefix, not a replacement: the CLI's own words are still the evidence"
        );
        let unchecked = launch("https://gw/v1/").with_base_url_hint(Verdict::Unverifiable("the check itself failed".to_string()));
        assert_eq!(unchecked, Verdict::Unverifiable(format!("{CLAUDE_BASE_URL_HINT}the check itself failed")));
        // And it is a hint, never a refusal: a relay is free to serve
        // /v1/v1/messages, and one that works is one that works.
        assert_eq!(launch("https://gw/v1").with_base_url_hint(Verdict::Valid), Verdict::Valid);
    }

    #[test]
    fn a_base_url_that_is_already_a_root_is_left_to_speak_for_itself() {
        for url in [
            "https://gw.example.com",
            "https://gw.example.com/",
            "https://gw.example.com/anthropic",
            "https://gw.example.com/v1/messages",
            "https://v1",
            "https://v2",
        ] {
            assert!(!launch(url).base_url_has_v1(), "{url} must not be second-guessed");
        }
        // An OAuth account names no base URL at all.
        let oauth = oauth_launch();
        assert!(!oauth.base_url_has_v1());
        let verdict = Verdict::Invalid("the token was refused".to_string());
        assert_eq!(oauth.with_base_url_hint(verdict.clone()), verdict);
    }

    #[test]
    fn the_plan_label_joins_the_subscription_and_the_multiplier() {
        let label = |subscription, tier| ClaudeCodeLogin.plan_label(subscription, tier);
        assert_eq!(label(Some("max"), Some("default_max_20x")).as_deref(), Some("Max 20x"));
        assert_eq!(label(Some("pro"), None).as_deref(), Some("Pro"));
        assert_eq!(label(None, Some("tier_5x")).as_deref(), Some("Claude 5x"));
        assert_eq!(label(None, None).as_deref(), Some("Claude"));
    }

    const MINUTE: i64 = 60_000;

    fn window(label: &str) -> QuotaWindow {
        QuotaWindow {
            label: label.to_string(),
            used_percent: 10.0,
            remaining_percent: 90.0,
            resets_at: droppen_http::openapi_ext::Nullable(None),
            window_minutes: 300,
            updated_at: droppen_http::openapi_ext::Optional(None),
        }
    }

    fn read_at(at: i64) -> SharedReading {
        let mut reading = SharedReading::default();
        reading.merge(vec![window("5h")], at, QuotaReadingSource::Session);
        reading
    }

    fn not_logged_in_at(mut reading: SharedReading, at: i64) -> SharedReading {
        reading.probe_error = Some(QuotaProbeError::NotLoggedIn);
        reading.probe_error_at_ms = Some(at);
        reading
    }

    #[test]
    fn nothing_known_is_unknown_and_a_reading_is_signed_in() {
        assert_eq!(ClaudeCodeLogin.local_state(None, &SharedReading::default()), LocalLoginState::Unknown);
        assert_eq!(ClaudeCodeLogin.local_state(None, &read_at(5 * MINUTE)), LocalLoginState::SignedIn);
    }

    /// A login whose OAuth token expired weeks ago: the probe found nobody
    /// signed in, a turn on it was refused, and nothing has worked since.
    #[test]
    fn a_refused_credential_or_an_empty_probe_is_signed_out() {
        let old_reading = read_at(MINUTE);
        assert_eq!(ClaudeCodeLogin.local_state(Some(10 * MINUTE), &old_reading), LocalLoginState::SignedOut);
        assert_eq!(
            ClaudeCodeLogin.local_state(None, &not_logged_in_at(old_reading.clone(), 10 * MINUTE)),
            LocalLoginState::SignedOut,
            "the probe's verdict alone is enough"
        );
        assert_eq!(ClaudeCodeLogin.local_state(Some(10 * MINUTE), &SharedReading::default()), LocalLoginState::SignedOut);
        assert_eq!(
            ClaudeCodeLogin.local_state(Some(10 * MINUTE), &read_at(10 * MINUTE)),
            LocalLoginState::SignedOut,
            "a tie goes to the refusal"
        );
    }

    /// Signing in again and running one turn is the whole fix: the reading that
    /// turn makes is newer than the rest, and nobody has to clear anything.
    #[test]
    fn a_reading_newer_than_the_refusal_heals_it() {
        assert_eq!(ClaudeCodeLogin.local_state(Some(MINUTE), &read_at(10 * MINUTE)), LocalLoginState::SignedIn);
        assert_eq!(
            ClaudeCodeLogin.local_state(None, &not_logged_in_at(read_at(10 * MINUTE), MINUTE)),
            LocalLoginState::SignedIn
        );
    }

    /// A probe that failed to run says nothing about the login.
    #[test]
    fn a_probe_that_failed_to_run_is_not_a_verdict() {
        let reading = SharedReading {
            probe_error: Some(QuotaProbeError::ProbeFailed),
            probe_error_at_ms: Some(MINUTE),
            ..Default::default()
        };
        assert_eq!(ClaudeCodeLogin.local_state(None, &reading), LocalLoginState::Unknown);
    }
}
