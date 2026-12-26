//! Codex's part of the accounts: how a credential starts `codex`, and the
//! check that proves one works before it is kept.

use futures_util::future::BoxFuture;

use crate::quota::{app_server_call, CodexReadingExt};
use droppen_accounts::login::Login;
use droppen_accounts::quota::{CliTextExt, CodexQuota, ProbeRoots};
use droppen_accounts::store::{AccountError, AccountKind, AccountLaunch, AccountProvider, CODEX_BASE_URL_VAR, CODEX_KEY_CANDIDATES};
use droppen_accounts::verify::{with_inherited_proxies, CliOutput, NoAnswer, Scratch, Verdict, PROBE_PROMPT, PROBE_RETRIES};
use droppen_base::env_block::EnvVar;
use droppen_base::process_env::{clean_env, clean_env_bare, resolve_on_path, Env};
use droppen_instance::paths::Paths;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// The environment variable a codex account's key is read from.
///
/// Not `OPENAI_API_KEY` and not `CODEX_API_KEY`, because `codex app-server`
/// reads neither: it authenticates from `CODEX_HOME/auth.json` and nothing
/// else. The one lever left that keeps `~/.codex` — and therefore every session
/// this server discovers — exactly where it is, is a *custom model provider*
/// whose key comes from an environment variable of our choosing. This is that
/// variable, and [`CodexBaseUrl::provider_args`] is what tells codex to look at it.
///
/// `REMOTE_HAND_CODEX_API_KEY` before the rename to Droppen, and renamed
/// outright, with no fallback: the spawn that sets it is the spawn that names
/// it (`env_key`), so nothing else ever reads it, and a `codex` started under
/// the old name keeps the configuration it was started with.
pub const CODEX_API_KEY_ENV: &str = "DROPPEN_CODEX_API_KEY";
/// The id the injected provider is registered under in codex's config.
pub const CODEX_PROVIDER_ID: &str = "remote_hand";
/// Where a codex account talks when it names no base URL of its own.
pub const CODEX_DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

const MAX_BASE_URL_LENGTH: usize = 512;

/// A base URL fit to be interpolated into codex's inline TOML.
///
/// Its own type so that the only way to the command line is through
/// [`CodexBaseUrl::parse`]: a value that could close the TOML string would be
/// an injection into the CLI's own configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexBaseUrl(String);

impl CodexBaseUrl {
    /// Where a codex account talks when it names no base URL of its own
    /// ([`CODEX_DEFAULT_BASE_URL`]).
    pub fn vendor_default() -> Self {
        Self(CODEX_DEFAULT_BASE_URL.to_string())
    }

    /// `raw`, if it is fit to be interpolated into codex's inline TOML, or a refusal.
    ///
    /// The rules are narrow on purpose: this string is put inside a quoted TOML
    /// value on a command line, so a quote, a backslash or a control character in
    /// it is a way to say something to the child that nobody typed.
    pub fn parse(raw: &str) -> Result<Self, AccountError> {
        let url = raw.trim();
        if url.len() > MAX_BASE_URL_LENGTH {
            return Err(AccountError::Invalid(format!("{CODEX_BASE_URL_VAR} is implausibly long")));
        }
        let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) else {
            return Err(AccountError::Invalid(format!("{CODEX_BASE_URL_VAR} must start with http:// or https://")));
        };
        // `https:///v1` parses as a URL with no host, and a CLI pointed at one
        // fails somewhere far away from the field that was typed wrong.
        if rest.is_empty() || rest.starts_with('/') {
            return Err(AccountError::Invalid(format!("{CODEX_BASE_URL_VAR} has no host")));
        }
        if url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\\') {
            return Err(AccountError::Invalid(format!(
                "{CODEX_BASE_URL_VAR} cannot contain whitespace, a quote or a backslash"
            )));
        }
        Ok(Self(url.to_string()))
    }

    /// The `-c` overrides that point one `codex` spawn at an account's own key.
    ///
    /// Inline TOML on the command line, which is why [`CodexBaseUrl::parse`]
    /// refuses a quote, a backslash and anything that is not printable: the base
    /// URL is interpolated into the table below.
    ///
    /// `wire_api = "responses"` because that is the API the OpenAI-compatible
    /// endpoints codex speaks to expose; `name` is only ever shown to a human.
    pub fn provider_args(&self) -> Vec<String> {
        let base_url = &self.0;
        vec![
            "-c".to_string(),
            format!(
                "model_providers.{CODEX_PROVIDER_ID}={{name=\"remote-hand\",base_url=\"{base_url}\",env_key=\"{CODEX_API_KEY_ENV}\",wire_api=\"responses\"}}"
            ),
            "-c".to_string(),
            format!("model_provider={CODEX_PROVIDER_ID}"),
        ]
    }
}

/// What a codex probe runs. `--skip-git-repo-check` because the scratch
/// directory is deliberately not a repository, and the account's own provider
/// override is appended by [`AccountLaunch::extra_args`].
const CODEX_PROBE_ARGS: [&str; 2] = ["exec", "--skip-git-repo-check"];

/// Said after a failure of a launch that names its own API address: a wrong
/// one is the usual cause, and codex's words never mention the variable.
const CODEX_BASE_URL_ADVICE: &str = "Check OPENAI_BASE_URL in the environment block.";

/// The `-c` overrides that make a probe give up in seconds instead of retrying
/// until it is stopped. They follow [`CodexBaseUrl::provider_args`], whose table
/// the first two add to, and are a probe's only: a session keeps codex's own
/// patience.
///
/// The two retry counts multiply, since each new stream sends its request that
/// many times over. One of them is therefore zero, and the other alone says how
/// often the probe asks.
///
/// The feature is what makes codex wait for the network without end when an
/// address does not answer; a codex that does not know it ignores the key.
fn probe_retry_args() -> [String; 6] {
    [
        "-c".to_string(),
        format!("model_providers.{CODEX_PROVIDER_ID}.request_max_retries=0"),
        "-c".to_string(),
        format!("model_providers.{CODEX_PROVIDER_ID}.stream_max_retries={PROBE_RETRIES}"),
        "-c".to_string(),
        "features.unbounded_connection_retries=false".to_string(),
    ]
}

/// The last error in what codex printed, or everything it printed at the end
/// when no line of that is marked as one.
///
/// `codex exec` opens its stderr with a banner and warnings that fill a quote on
/// their own, and says what went wrong at the very end. Before that it announces
/// each retry as an error too, which is no reason: the end starts after those,
/// so that a crash is not explained by the retry before it.
fn last_error(stderr: &str) -> &str {
    const RETRY: &str = "ERROR: Reconnecting";
    let after_retries = stderr
        .rsplit_once(RETRY)
        .and_then(|(_, rest)| rest.split_once('\n'))
        .map_or("", |(_, rest)| rest);
    let end = if after_retries.trim().is_empty() { stderr } else { after_retries };
    end.lines()
        .rev()
        .map(str::trim)
        .find(|line| line.to_ascii_lowercase().starts_with("error:") && !line.starts_with(RETRY))
        .unwrap_or(end)
}

/// Whether codex is complaining about the *key* rather than about itself.
///
/// The same narrow direction as claude's `is_credential_refusal`: a miss stores an
/// unchecked key and says so, a false positive refuses a working one.
fn is_codex_refusal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const MARKERS: [&str; 5] = [
        "invalid_api_key",
        "incorrect api key",
        "unauthorized",
        "missing bearer",
        "invalid api key",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker)) || lower.mentions_status("401", None)
}

/// The advice, as what a launch can say about its own `OPENAI_BASE_URL`.
///
/// An extension trait rather than an inherent method: the launch is the
/// accounts' type, and the advice is Codex's.
trait BaseUrlAdviceExt {
    /// Put [`CODEX_BASE_URL_ADVICE`] after a verdict the address may explain, for
    /// a launch whose block names one.
    fn with_base_url_advice(&self, verdict: Verdict) -> Verdict;
}

impl BaseUrlAdviceExt for AccountLaunch {
    fn with_base_url_advice(&self, verdict: Verdict) -> Verdict {
        if self.env.iter().any(|(key, value)| key == CODEX_BASE_URL_VAR && !value.trim().is_empty()) {
            verdict.with_advice(CODEX_BASE_URL_ADVICE)
        } else {
            verdict
        }
    }
}

/// Codex's [`Login`].
pub struct CodexLogin;

impl CodexLogin {
    /// One `codex exec ping` through the account's own model provider.
    ///
    /// Two deliberate differences from the claude probe, both about *not touching
    /// the user's codex state*:
    ///
    /// * a scratch `CODEX_HOME`, so the run's rollout lands in a directory that is
    ///   deleted afterwards rather than appearing in the session list — and so the
    ///   probe cannot fall back on the user's own `auth.json` and answer for a login
    ///   that is not the one being checked;
    /// * the provider override from [`crate::login::CodexBaseUrl::provider_args`],
    ///   which is the whole of how a key reaches codex: `app-server` reads neither
    ///   `OPENAI_API_KEY` nor `CODEX_API_KEY`, so a probe that only set a variable
    ///   would be checking nothing at all.
    async fn check(&self, paths: &Paths, launch: &AccountLaunch, secrets: &[&str]) -> Verdict {
        if resolve_on_path("codex", &clean_env_bare()).is_none() {
            return Verdict::Unverifiable("the `codex` CLI is not on PATH, so the key cannot be checked".to_string());
        }
        let scratch = match Scratch::make(paths).await {
            Ok(scratch) => scratch,
            Err(error) => return Verdict::Unverifiable(format!("cannot prepare the check's config directory: {error}")),
        };

        let args = CODEX_PROBE_ARGS
            .iter()
            .map(|arg| arg.to_string())
            .chain(launch.extra_args.iter().cloned())
            .chain(probe_retry_args())
            .chain(std::iter::once(PROBE_PROMPT.to_string()));
        let env = clean_env(
            [("CODEX_HOME".to_string(), scratch.codex_home().to_string_lossy().into_owned())]
                .into_iter()
                .chain(launch.env.iter().cloned()),
        );
        match droppen_accounts::verify::run_cli_probe("codex", args, &scratch.cwd(), &env).await {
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

    /// What one finished `codex exec ping` says about the key `launch` ran it
    /// with: its words first, then its exit status.
    fn verdict(&self, launch: &AccountLaunch, success: bool, output: CliOutput<'_>, secrets: &[&str]) -> Verdict {
        let CliOutput { stdout, stderr } = output;
        let words = if stderr.trim().is_empty() { stdout } else { last_error(stderr) };
        let quoted = || output.reason(words, None, secrets);
        // `codex exec` reports a refusal on stderr and still exits zero often
        // enough that the exit code cannot be the test; the words are.
        if is_codex_refusal(stdout) || is_codex_refusal(stderr) {
            return launch.with_base_url_advice(Verdict::Invalid(format!("the key was refused: {}", quoted())));
        }
        if success {
            return Verdict::Valid;
        }
        if stdout.is_rate_limited() || stderr.is_rate_limited() {
            return Verdict::Unverifiable("the account is rate-limited, so the key could not be checked".to_string());
        }
        let failed = Verdict::Unverifiable(format!("the check itself failed, so the key was not tested: {}", quoted()));
        launch.with_base_url_advice(failed)
    }
}

impl Login for CodexLogin {
    /// The block, plus the translation `app-server` needs to read a key at all.
    ///
    /// Fallible, unlike claude's: codex cannot be handed a block as it stands,
    /// because `app-server` reads no key variable of its own, so the block has
    /// to be *translated* — and a translation needs something to translate.
    fn spawn_env(&self, kind: AccountKind, secret: &str, env: &[EnvVar]) -> Result<AccountLaunch, AccountError> {
        if kind == AccountKind::Local {
            return Ok(AccountLaunch {
                provider: AccountProvider::Codex,
                env: Vec::new(),
                extra_args: Vec::new(),
            });
        }
        let mut vars = kind.vars(secret, env);
        let key = CODEX_KEY_CANDIDATES
            .iter()
            .find_map(|name| env.iter().find(|var| &var.key == name))
            .ok_or_else(|| {
                AccountError::Invalid(format!(
                    "a codex account needs {} (or {}) in its environment block: `codex app-server` reads neither, so Droppen has to hand the key to a model provider of its own",
                    CODEX_KEY_CANDIDATES[0], CODEX_KEY_CANDIDATES[1]
                ))
            })?;
        // On top of the block rather than instead of it: the variables the user
        // typed still reach the child, and this is the one the injected provider
        // is told to read.
        vars.push((CODEX_API_KEY_ENV.to_string(), key.value.clone()));
        // A blank one is "the vendor default", as it was when the base URL was
        // a field of its own: `OPENAI_BASE_URL=` is how a pasted block says it
        // is not overriding anything, and v0.2.58 read it that way.
        let named = env.iter().find(|var| var.key == CODEX_BASE_URL_VAR && !var.value.trim().is_empty());
        let base_url = match named {
            Some(var) => CodexBaseUrl::parse(&var.value)?,
            None => CodexBaseUrl::vendor_default(),
        };
        let extra_args = base_url.provider_args();
        Ok(AccountLaunch {
            provider: AccountProvider::Codex,
            env: vars,
            extra_args,
        })
    }

    /// One `codex exec ping` through the account's own model provider.
    fn verify<'a>(&'a self, paths: &'a Paths, launch: &'a AccountLaunch, secrets: &'a [&'a str]) -> BoxFuture<'a, Verdict> {
        Box::pin(self.check(paths, launch, secrets))
    }

    /// The app server's `account/rateLimits/read` when it can be reached, the
    /// newest reading in the session logs when not ([`CodexReadingExt::codex`]).
    fn local_quota<'a>(&'a self, roots: &'a ProbeRoots) -> Option<BoxFuture<'a, Option<CodexQuota>>> {
        Some(Box::pin(roots.codex()))
    }

    /// `codex app-server`, one handshake and one question ([`app_server_call`]).
    fn app_server_call<'a>(
        &'a self,
        program: &'a Path,
        cwd: &'a Path,
        env: &'a Env,
        method: &'a str,
        timeout: Duration,
    ) -> Option<BoxFuture<'a, Option<Value>>> {
        Some(Box::pin(app_server_call(program, cwd, env, method, timeout)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppen_accounts::verify::StubCli;
    use droppen_base::env_block::parse_env_block;
    use droppen_base::process_env::{set_child_path, ChildPathGuard};

    /// A codex session stays on its account, whatever its model, and its
    /// accounts carry no reading each.
    #[test]
    fn codex_sessions_never_rotate_and_name_no_family() {
        assert!(!CodexLogin.rotates());
        assert_eq!(CodexLogin.model_family(Some("opus")), None, "not even a model that looks like claude's");
        assert!(!CodexLogin.reads_per_login());
    }

    /// Each marker is enough on its own, and words about codex itself, the
    /// network or its arguments count for nothing.
    #[test]
    fn only_codex_talking_about_the_key_counts_as_a_refusal() {
        // One marker each, so a marker that goes missing turns its line into a miss.
        for text in [
            "invalid_api_key",
            "Incorrect API key",
            "Unauthorized",
            "Missing bearer",
            "Invalid API key",
            "status 401",
        ] {
            assert!(is_codex_refusal(text), "{text}");
        }
        assert!(!is_codex_refusal("getaddrinfo ENOTFOUND api.openai.com"));
        assert!(!is_codex_refusal("error: unexpected argument '--skip-git-repo-check' found"));
        assert!(
            !is_codex_refusal("wrote 2401 tokens"),
            "a status code is three digits standing on their own, not any three digits"
        );
    }

    fn on_stderr(stderr: &str) -> CliOutput<'_> {
        CliOutput { stdout: "", stderr }
    }

    /// A finished check is judged by its words first, because `codex exec`
    /// can print a refusal and still exit zero; then by its exit status.
    #[test]
    fn a_finished_check_is_judged_by_its_words_and_then_its_exit() {
        let login = CodexLogin;
        let refused = login.verdict(
            &launch(""),
            true,
            on_stderr("ERROR: 401 Unauthorized: invalid_api_key for not-a-real-key"),
            &["not-a-real-key"],
        );
        let Verdict::Invalid(why) = refused else {
            panic!("a clean exit with a refusal is a refusal: {refused:?}")
        };
        assert!(why.starts_with("the key was refused: "), "{why}");
        assert!(!why.contains("not-a-real-key"), "the key is taken out: {why}");
        assert!(matches!(
            login.verdict(&launch(""), false, on_stderr("Incorrect API key provided"), &[]),
            Verdict::Invalid(_)
        ));

        assert_eq!(
            login.verdict(&launch(""), true, CliOutput { stdout: "pong", stderr: "" }, &[]),
            Verdict::Valid
        );
        assert_eq!(
            login.verdict(&launch(""), false, on_stderr("HTTP 429 Too Many Requests"), &[]),
            Verdict::Unverifiable("the account is rate-limited, so the key could not be checked".to_string())
        );
        let failed = login.verdict(&launch(""), false, on_stderr("getaddrinfo ENOTFOUND api.openai.com"), &[]);
        let Verdict::Unverifiable(why) = failed else {
            panic!("no verdict: {failed:?}")
        };
        assert!(
            why.starts_with("the check itself failed, so the key was not tested: getaddrinfo ENOTFOUND"),
            "{why}"
        );
    }

    /// A key account, whose block names `base_url` or leaves it blank.
    fn launch(base_url: &str) -> AccountLaunch {
        let block = parse_env_block(&format!("OPENAI_API_KEY=not-a-real-key\nOPENAI_BASE_URL={base_url}")).expect("block");
        CodexLogin.spawn_env(AccountKind::Env, "", &block).expect("a launch")
    }

    /// What codex 0.180 prints on stderr, up to the failure: more than a quote holds.
    const BANNER: &str = "Reading additional input from stdin. Close stdin to start the turn.\n\
        WARNING: This thread is configured to ask a human for approval. `codex exec` runs non-interactively and immediately rejects approval requests it receives.\n\
        - To review requests yourself, run this turn from the TUI.\n\
        - To change the thread's saved reviewer, pass `--approvals-reviewer auto-review` to `codex exec resume`.\n\
        OpenAI Codex v0.180.0\n--------\nprovider: remote_hand\n--------\nuser\nping\n\
        ERROR: Reconnecting... 1/2\nERROR: Reconnecting... 2/2\n";

    /// The verdict on a stand-in `codex` that prints the banner, then this, and fails.
    async fn verdict_on(launch: &AccountLaunch, error: &str, secrets: &[&str]) -> Verdict {
        let stderr = format!("{BANNER}{error}\n").replace('\'', r"'\''");
        let codex = StubCli::new("codex", &[], &format!("printf '%s' '{stderr}' >&2\nexit 1\n"));
        let _path = ChildPathGuard::take();
        set_child_path(Some(codex.path()));
        let home = tempfile::tempdir().expect("tempdir");
        CodexLogin.verify(&Paths::new(home.path().to_path_buf()), launch, secrets).await
    }

    /// A failure is quoted from where codex says it, the end of its output, and
    /// points at the address when the block names one.
    #[tokio::test]
    async fn a_failure_is_quoted_from_codexs_error_line() {
        let gateway = launch("https://gw.example.com/v1");
        let unreachable = "ERROR: Connection failed: error sending request";
        let failed = format!("the check itself failed, so the key was not tested: {unreachable}");
        assert_eq!(
            verdict_on(&gateway, unreachable, &[]).await,
            Verdict::Unverifiable(format!("{failed} · Check OPENAI_BASE_URL in the environment block."))
        );
        assert_eq!(
            verdict_on(&launch(""), unreachable, &[]).await,
            Verdict::Unverifiable(failed),
            "a blank address is the vendor's own"
        );
        assert_eq!(
            verdict_on(&gateway, "ERROR: unexpected status 401 Unauthorized: not-a-real-key is not known here", &["not-a-real-key"]).await,
            Verdict::Invalid(
                "the key was refused: ERROR: unexpected status 401 Unauthorized: [redacted] is not known here · Check OPENAI_BASE_URL in the environment block."
                    .to_string()
            )
        );
        assert_eq!(
            verdict_on(&gateway, "ERROR: exceeded retry limit, last status: 429 Too Many Requests", &[]).await,
            Verdict::Unverifiable("the account is rate-limited, so the key could not be checked".to_string()),
            "an address that answers with a limit is the right one"
        );
    }

    /// Codex announces a retry as an error too. What stopped it comes after the
    /// last of them, also where it is not marked as codex marks its errors.
    #[tokio::test]
    async fn a_retry_is_not_quoted_as_the_failure() {
        let crash = "thread 'main' panicked at exec/src/lib.rs:1:1:";
        for (error, words) in [
            ("Error: no such model", "Error: no such model"),
            (crash, crash),
            ("ERROR: bad request\nstack backtrace:", "ERROR: bad request"),
        ] {
            assert_eq!(
                verdict_on(&launch(""), error, &[]).await,
                Verdict::Unverifiable(format!("the check itself failed, so the key was not tested: {words}"))
            );
        }
        assert_eq!(last_error("ERROR: stream closed\nERROR: Reconnecting... 1/2\n"), "ERROR: stream closed");
    }

    /// Codex names the address it asked, path and all, with the key that is in it.
    /// And a key it breaks over two lines is still a key, although only the first
    /// of them is the line it marks as the error.
    #[tokio::test]
    async fn words_that_may_hold_a_secret_are_left_out() {
        let address = "https://gw.example.com/v1?key=hunter2-in-query";
        let left_out = "the CLI's own words are not shown, because a password or a key may be in them";
        let advice = "Check OPENAI_BASE_URL in the environment block.";
        let error = "ERROR: unexpected status 502 Bad Gateway, url: https://gw.example.com/v1/responses?key=hunter2-in-query";
        assert_eq!(
            verdict_on(&launch(address), error, &["not-a-real-key", address]).await,
            Verdict::Unverifiable(format!(
                "the check itself failed, so the key was not tested: the server answered with HTTP status 502 · {left_out} · {advice}"
            ))
        );
        let address = "https://gw.example.com/v1";
        let error = "ERROR: unexpected status 401 Unauthorized: no such key not-a-re\nal-key";
        assert_eq!(
            verdict_on(&launch(address), error, &["not-a-real-key", address]).await,
            Verdict::Invalid(format!(
                "the key was refused: the server answered with HTTP status 401 · {left_out} · {advice}"
            ))
        );
    }

    /// A provider that takes the request and never answers still ends in a
    /// timeout, which points at the address too.
    #[tokio::test(start_paused = true)]
    async fn a_check_that_times_out_points_at_the_address() {
        let codex = StubCli::new("codex", &[], "while :; do :; done\n");
        let _path = ChildPathGuard::take();
        set_child_path(Some(codex.path()));
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        assert_eq!(
            CodexLogin.verify(&paths, &launch("https://gw.example.com/v1"), &[]).await,
            Verdict::Unverifiable("the check timed out before the CLI answered · Check OPENAI_BASE_URL in the environment block.".to_string())
        );
    }

    /// A check that cannot run proves nothing, and says it in codex's words.
    #[tokio::test]
    async fn a_check_that_cannot_run_proves_nothing() {
        // An empty `PATH`, whatever this machine has installed, so the words
        // can only be codex's own check stopping. The override is this test
        // thread's own (`process_env`).
        let empty = tempfile::tempdir().expect("a PATH directory with nothing in it");
        let _path = ChildPathGuard::take();
        set_child_path(Some(empty.path().to_string_lossy().into_owned()));
        let home = tempfile::tempdir().expect("tempdir");
        let paths = droppen_accounts::verify::paths_where_no_scratch_can_be_made(home.path());
        let launch = AccountLaunch {
            provider: AccountProvider::Codex,
            env: vec![("OPENAI_API_KEY".to_string(), "not-a-real-key".to_string())],
            extra_args: CodexBaseUrl::vendor_default().provider_args(),
        };
        let verdict = CodexLogin.verify(&paths, &launch, &[]).await;
        assert_eq!(
            verdict,
            Verdict::Unverifiable("the `codex` CLI is not on PATH, so the key cannot be checked".to_string())
        );
    }

    /// The check is one `codex exec ping` through the account's own model
    /// provider, with the key in the variable that provider reads, in a fresh
    /// `CODEX_HOME` and an empty working directory under the instance's data,
    /// both gone once it answers — and a refusal printed beside a clean exit
    /// is still a refusal, quoted back without the key.
    #[tokio::test]
    async fn the_check_runs_codex_through_the_accounts_own_provider_in_a_scratch_home() {
        let codex = StubCli::new(
            "codex",
            &["CODEX_HOME", "DROPPEN_CODEX_API_KEY"],
            "printf 'ERROR: 401 Unauthorized: invalid_api_key %s\\n' \"$DROPPEN_CODEX_API_KEY\" >&2\nexit 0\n",
        );
        let _path = ChildPathGuard::take();
        set_child_path(Some(codex.path()));
        let home = tempfile::tempdir().expect("tempdir");
        // Canonical, because the stub reports its working directory physically.
        let paths = Paths::new(home.path().canonicalize().expect("canonical home"));
        let key = "not-a-real-openai-key";
        let block = parse_env_block(&format!("OPENAI_API_KEY={key}")).expect("block");
        let launch = CodexLogin.spawn_env(AccountKind::Env, "", &block).expect("a launch");

        let verdict = CodexLogin.verify(&paths, &launch, &[key]).await;
        assert_eq!(
            verdict,
            Verdict::Invalid("the key was refused: ERROR: 401 Unauthorized: invalid_api_key [redacted]".to_string())
        );
        assert_eq!(
            codex.recorded("argv").lines().collect::<Vec<_>>(),
            [
                "exec",
                "--skip-git-repo-check",
                "-c",
                "model_providers.remote_hand={name=\"remote-hand\",base_url=\"https://api.openai.com/v1\",env_key=\"DROPPEN_CODEX_API_KEY\",wire_api=\"responses\"}",
                "-c",
                "model_provider=remote_hand",
                "-c",
                "model_providers.remote_hand.request_max_retries=0",
                "-c",
                "model_providers.remote_hand.stream_max_retries=2",
                "-c",
                "features.unbounded_connection_retries=false",
                "ping",
            ]
        );
        assert!(codex.recorded("DROPPEN_CODEX_API_KEY") == key, "the key reached the provider's variable");
        let codex_home = std::path::PathBuf::from(codex.recorded("CODEX_HOME"));
        let scratch = codex_home.parent().expect("the scratch");
        assert_eq!(scratch.parent(), Some(paths.data_dir().join("verify").as_path()));
        assert_eq!(codex_home, scratch.join("codex"));
        assert_eq!(std::path::PathBuf::from(codex.recorded("cwd").trim_end()), scratch.join("cwd"));
        assert!(!scratch.exists(), "the scratch goes once the check has answered");
    }
}
