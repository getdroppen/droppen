//! Claude Code's part of the accounts: how a credential starts `claude`, and
//! the check that proves one works before it is kept.

use futures_util::future::BoxFuture;

use droppen_accounts::login::{local_state_from_reading, LocalPlan, Login};
use droppen_accounts::parse_auth_status;
use droppen_accounts::local_login::LocalLoginState;
use droppen_accounts::quota::readings::SharedReading;
use crate::quota::ClaudeUsageProbeExt;
use droppen_accounts::rotation::FAMILIES;
use droppen_accounts::quota::{CliTextExt, ProbeRoots, UsageProbe};
#[cfg(test)]
use droppen_accounts::quota::QuotaProbeError;
use droppen_accounts::store::{AccountError, AccountKind, AccountLaunch, AccountProvider};
use droppen_base::env_block::EnvVar;
use droppen_accounts::verify::{with_inherited_proxies, CliOutput, NoAnswer, Scratch, Verdict, PROBE_PROMPT, PROBE_RETRIES};
use crate::claude_roots::ClaudeRoots;
use droppen_base::process_env::{claude_env, clean_env_bare, resolve_on_path};
use droppen_instance::paths::Paths;
use serde_json::{Map, Value};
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
    let lower = text.to_ascii_lowercase();
    const MARKERS: [&str; 5] = ["authentication", "authenticate", "oauth", "/login", "not logged in"];
    // A certificate runs out too. That is the gateway's trouble, in whichever
    // words it comes: "certificate has expired", `CERT_HAS_EXPIRED`.
    let is_about_a_certificate = lower.contains("certificate") || lower.contains("cert_");
    is_refused_request(&lower) || MARKERS.iter().any(|marker| lower.contains(marker)) || (lower.contains("expired") && !is_about_a_certificate)
}

/// Whether `lower`, already in lower case, is a server's answer to a credential
/// it does not take, which leaves out what the CLI says about a login of its own.
fn is_refused_request(lower: &str) -> bool {
    const MARKERS: [&str; 6] = [
        "unauthorized",
        "forbidden",
        "invalid api key",
        "invalid bearer",
        "invalid token",
        "invalid_api_key",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker)) || lower.mentions_status("401", None) || lower.mentions_status("403", None)
}

/// The part of `claude -p --output-format json` a failed check is read for.
///
/// The JSON around the CLI's words is not evidence: a `"duration_ms":401` would
/// read as a status code, and the words come so late in the line that a quote
/// of its start never reached them.
struct CliResult {
    /// What the CLI would have shown a person. Empty when it gave no reason.
    words: String,
    /// The HTTP status behind a failure, when a server answered at all.
    status: Option<u64>,
}

impl CliResult {
    /// The result in what the CLI printed, which is one line and the last one,
    /// whatever was printed around it.
    fn read(stdout: &str) -> Option<Self> {
        stdout
            .lines()
            .rev()
            .chain([stdout])
            .filter_map(parse_auth_status)
            .find_map(|object| Self::from_object(&object))
    }

    /// Field by field rather than into a type of its own, so that a field that is
    /// not what it used to be costs that field and not the words beside it.
    fn from_object(object: &Map<String, Value>) -> Option<Self> {
        let words = object.get("result");
        if words.is_none() && object.get("type").and_then(Value::as_str) != Some("result") {
            return None;
        }
        // A CLI that failed before it asked anything leaves `result` out and
        // lists what went wrong in `errors`.
        let errors = || {
            object
                .get("errors")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
        };
        let words = words.and_then(Value::as_str).unwrap_or_default().trim();
        Some(Self {
            words: if words.is_empty() { errors().collect::<Vec<_>>().join("\n") } else { words.to_owned() },
            status: object
                .get("api_error_status")
                .and_then(|status| status.as_u64().or_else(|| status.as_str()?.trim().parse().ok())),
        })
    }
}

/// What stopped a check that failed.
enum Cause {
    /// The account is over its request limit, so it is a working account.
    RateLimited,
    /// The credential was turned down.
    Refused,
    /// Something that says nothing about the credential.
    Other,
}

/// A failed `claude -p ping`: what stopped it, and the words that say so.
struct Failure {
    cause: Cause,
    words: String,
    /// The HTTP status in its result, when a server answered.
    status: Option<u64>,
}

impl Failure {
    /// What the CLI says about its failure, judged by the first of these that is there:
    ///
    /// 1. the HTTP status in its result, which needs no words, since a gateway
    ///    words its answers as it likes and in any language;
    /// 2. the words of its result;
    /// 3. a line on stderr that is a server's refusal ([`is_refused_request`]),
    ///    unless it is a warning or an MCP server's. Nothing else on stderr counts
    ///    beside a result: most of it is about something else, such as an old
    ///    login that has expired;
    /// 4. without a result, everything the CLI printed.
    fn read(output: CliOutput<'_>) -> Self {
        let Some(CliResult { words, status }) = CliResult::read(output.stdout) else {
            return Self::without_a_result(output);
        };
        let refusal = || {
            output.stderr.lines().map(str::trim).find(|line| {
                let lower = line.to_ascii_lowercase();
                let is_about_another = ["warn", "mcp"].iter().any(|word| lower.contains(word));
                !is_about_another && !lower.is_rate_limited() && is_refused_request(&lower)
            })
        };
        let (cause, words) = match status {
            Some(429) => (Cause::RateLimited, words),
            Some(401 | 403) => (Cause::Refused, words),
            // A server that broke down, whose name the CLI quotes: a host called
            // `oauth.example.com` would read as a complaint about the login.
            Some(500..) => (Cause::Other, words),
            _ if words.is_rate_limited() => (Cause::RateLimited, words),
            _ if is_credential_refusal(&words) => (Cause::Refused, words),
            Some(_) => (Cause::Other, words),
            None => match refusal() {
                Some(line) => (Cause::Refused, line.to_owned()),
                None => (Cause::Other, words),
            },
        };
        let words = match status {
            _ if !words.trim().is_empty() => words,
            _ if !output.stderr.trim().is_empty() => output.stderr.to_owned(),
            Some(status) => format!("HTTP status {status}"),
            None => "claude gave no reason".to_owned(),
        };
        Self { cause, words, status }
    }

    /// The failure of a CLI that printed no result: one from before there was
    /// one, or one that fell over first. Its words may come on either stream.
    fn without_a_result(output: CliOutput<'_>) -> Self {
        // The numbers in JSON are durations and counts, not a status: those behind
        // a line's `{`, and those of a member that has a line to itself.
        let without_json_numbers = |text: &str| {
            text.lines()
                .map(|line| {
                    let is_member = line.trim_start().starts_with('"');
                    let (words, json) = line.split_at(if is_member { 0 } else { line.find('{').unwrap_or(line.len()) });
                    words.to_owned() + &json.replace(|c: char| c.is_ascii_digit(), "")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let printed = [output.stdout, output.stderr].map(without_json_numbers);
        let cause = if printed.iter().any(|text| text.is_rate_limited()) {
            Cause::RateLimited
        } else if printed.iter().any(|text| is_credential_refusal(text)) {
            Cause::Refused
        } else {
            Cause::Other
        };
        let words = if output.stderr.trim().is_empty() { output.stdout } else { output.stderr };
        Self {
            cause,
            words: words.to_owned(),
            status: None,
        }
    }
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
            Ok((success, stdout, stderr)) => {
                let output = CliOutput {
                    stdout: &stdout,
                    stderr: &stderr,
                };
                self.verdict(launch, success, output, &with_inherited_proxies(secrets, &env))
            }
            Err(NoAnswer::TimedOut) => launch.with_base_url_advice(NoAnswer::TimedOut.into()),
            Err(not_started) => not_started.into(),
        }
    }

    /// What one finished `claude -p ping` says about the credential `launch` ran
    /// it with: a clean exit is a request that went through, and a failure is
    /// read for what the CLI says about it.
    fn verdict(&self, launch: &AccountLaunch, success: bool, output: CliOutput<'_>, secrets: &[&str]) -> Verdict {
        if success {
            return Verdict::Valid;
        }
        let failure = Failure::read(output);
        let quoted = || output.reason(&failure.words, failure.status, secrets);
        launch.with_base_url_advice(match failure.cause {
            // A refusal here would send the user back through a wizard that cannot help.
            Cause::RateLimited => return Verdict::Unverifiable("the account is rate-limited, so the token could not be checked".to_string()),
            Cause::Refused => Verdict::Invalid(format!("the token was refused: {}", quoted())),
            // A non-zero exit is not a verdict on the credential unless the CLI said so.
            // An older CLI that does not know one of these flags, a DNS failure behind a
            // proxy, a crash — all exit non-zero, and turning any of them into a refusal
            // would lock the user out of adding an account at all.
            Cause::Other => Verdict::Unverifiable(format!("the check itself failed, so the token was not tested: {}", quoted())),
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
