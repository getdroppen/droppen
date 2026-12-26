//! Does this credential actually work? Asked of Anthropic, not of a regex.
//!
//! Everything else in [`super`] takes a secret on trust: the store checks its
//! *shape* (non-empty, no whitespace, not absurdly long) and files it. That was
//! enough right up until the token wizard handed over a token the terminal had
//! wrapped, whose first 101 characters look exactly like a whole one — and every
//! session started under that account then failed with a 401 the user could only
//! read as "remote-hand is broken".
//!
//! So a credential is now *used* once before it is kept. The probe is the
//! cheapest real thing there is: one `claude -p` (or `codex exec`) with the
//! credential in the environment, in a config directory holding no login of
//! its own, so the only way it can succeed is the credential itself. Each CLI's
//! probe is its login's [`super::login::Login::verify`]; this module holds what
//! they share.
//!
//! # Three answers, not two
//!
//! A probe that did not run says nothing about the credential. `claude` may not
//! be installed, the machine may be offline, the account may be rate-limited —
//! refusing a perfectly good token for any of those would be a worse bug than
//! the one this exists to fix. So the verdict is three-valued, and only
//! [`Verdict::Invalid`] — the CLI ran and Anthropic turned the credential down —
//! keeps a secret out of the store.
//!
//! A non-zero exit is not by itself a refusal, and reading it as one is the
//! failure this splits hairs to avoid: an older CLI that does not know one of
//! the probe's flags, a DNS failure behind a proxy, a crash, all exit non-zero
//! on *every* token, and a user whose CLI is one version behind would be unable
//! to add an account at all. So the output has to say something about
//! credentials (claude's `is_credential_refusal`, codex's `is_codex_refusal`)
//! before a refusal is believed.
//!
//! What the caller does with [`Verdict::Unverifiable`] is the caller's business,
//! and the two callers differ: a pasted credential is stored with the reason
//! attached, so the UI can say "saved, but nothing proved this works", while a
//! capture with two possible readings refuses to guess — see
//! `droppen_provider_claude_code::setup_token::choose_reading`.

mod echo;

use std::path::PathBuf;
use std::time::Duration;

use droppen_instance::paths::Paths;

use super::login::Logins;
use super::quota::CliTextExt;
use super::store::{AccountError, AccountProvider, Credential};

/// The prompt the probe sends. Short on purpose: it is billed like any other.
pub const PROBE_PROMPT: &str = "ping";
/// A cold `claude` start plus one round trip, with room for a slow link.
///
/// Under a minute on purpose: this runs inside a `POST`/`PATCH`, and the reverse
/// proxy in front of a typical deployment gives up on a response at 60 s. A
/// check that outlived the request it belongs to would reach the user as a
/// gateway error rather than as a verdict.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// How many times a probe's CLI may retry a request that failed.
///
/// Left to themselves both CLIs keep retrying an address that does not answer
/// for longer than [`PROBE_TIMEOUT`], so a mistyped base URL was reported as a
/// timeout and the CLI's own explanation was never seen. Two retries take a
/// couple of seconds. Not zero, so that one dropped connection does not leave a
/// working credential unchecked.
pub const PROBE_RETRIES: u32 = 2;
/// How much of a failing CLI's output is quoted back to the user.
const MAX_REASON: usize = 300;

/// What one probe concluded about a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The CLI ran a real request with this credential and it worked.
    Valid,
    /// The CLI ran and the credential was turned down. Carries the CLI's own
    /// words, redacted, so the UI can say *why*.
    Invalid(String),
    /// The probe did not happen. Says nothing about the credential.
    Unverifiable(String),
}

impl Verdict {
    /// The same verdict with `advice` after its reason, for a user who has to
    /// find out what to change. A credential that works needs none.
    pub fn with_advice(self, advice: &str) -> Self {
        match self {
            Verdict::Valid => Verdict::Valid,
            Verdict::Invalid(reason) => Verdict::Invalid(format!("{reason} · {advice}")),
            Verdict::Unverifiable(why) => Verdict::Unverifiable(format!("{why} · {advice}")),
        }
    }
}

/// Why [`run_cli_probe`] has nothing a CLI said to judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoAnswer {
    /// The CLI could not be started. Carries the reason.
    NotStarted(String),
    /// The CLI was still running after [`PROBE_TIMEOUT`].
    TimedOut,
}

impl From<NoAnswer> for Verdict {
    fn from(no_answer: NoAnswer) -> Self {
        Verdict::Unverifiable(match no_answer {
            NoAnswer::NotStarted(reason) => reason,
            NoAnswer::TimedOut => "the check timed out before the CLI answered".to_string(),
        })
    }
}

/// What a CLI printed: its standard output and its standard error.
#[derive(Debug, Clone, Copy)]
pub struct CliOutput<'a> {
    /// Standard output.
    pub stdout: &'a str,
    /// Standard error.
    pub stderr: &'a str,
}

impl CliOutput<'_> {
    /// Why the CLI failed, fit to be shown: the first few lines of `words`, the
    /// part of this output that says so.
    ///
    /// A failing CLI happily echoes the credential it was handed ("Authentication
    /// failed for sk-ant-…"), and this string ends up in an API response, in the
    /// log and in the capture status the browser polls. The credential is known
    /// *here*, before anything has been stored, so it is taken out by value rather
    /// than guessed at by shape: every one of `values`, what the CLI was started
    /// with, because any of them can be the one it quotes back. A gateway's bearer
    /// token and a relay key are arbitrary strings, which no pattern finds. The
    /// pattern still runs, for the ones this probe was never handed — a
    /// `CLAUDE_CONFIG_DIR` login the CLI mentions, a key in its own diagnostics.
    ///
    /// Where that may leave a part of a value behind ([`echo::quotable`]), the
    /// words are left out, and the reason is only what sort of failure it was. An
    /// HTTP `status` that the CLI gave apart from its words says that best.
    pub fn reason(&self, words: &str, status: Option<u64>, values: &[&str]) -> String {
        if words.trim().is_empty() {
            return "the claude CLI rejected the token without saying why".to_string();
        }
        let Some(words) = echo::quotable(words, [self.stdout, self.stderr], values) else {
            return match sort_of_failure(status, words) {
                Some(sort) => format!("{sort} · {WORDS_LEFT_OUT}"),
                None => WORDS_LEFT_OUT.to_string(),
            };
        };
        let mut text = words
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        // Cut only now: half a credential is one that nothing recognizes.
        text.truncate(text.floor_char_boundary(MAX_REASON));
        text
    }
}

/// Said where a CLI's words are not shown.
const WORDS_LEFT_OUT: &str = "the CLI's own words are not shown, because a password or a key may be in them";

/// What sort of failure `words` tell of, in words of our own. `None` when they
/// tell of none of these.
fn sort_of_failure(status: Option<u64>, words: &str) -> Option<String> {
    const STATUSES: [&str; 14] = [
        "400", "401", "402", "403", "404", "405", "407", "413", "422", "500", "502", "503", "504", "529",
    ];
    /// The first that fits counts: a certificate is also a failed connection.
    const SORTS: [(&[&str], &str); 4] = [
        (&["certificate", "cert_"], "the server's certificate was not accepted"),
        (&["invalid url", "builder error"], "the address is not a valid URL"),
        (
            &[
                "enotfound",
                "econn",
                "etimedout",
                "connection",
                "connect to",
                "can't reach",
                "error sending request",
            ],
            "the server could not be reached",
        ),
        (&["high demand", "overloaded"], "the server is overloaded or out of order"),
    ];
    let lower = words.to_ascii_lowercase();
    let status = status
        .filter(|status| (100..600).contains(status))
        .map(|status| status.to_string())
        .or_else(|| {
            let beside_a_marker = Some((["status", "error"].as_slice(), 12));
            let status = STATUSES.into_iter().find(|status| lower.mentions_status(status, beside_a_marker))?;
            Some(status.to_string())
        });
    if let Some(status) = status {
        return Some(format!("the server answered with HTTP status {status}"));
    }
    let (_, sort) = SORTS.iter().find(|(markers, _)| markers.iter().any(|marker| lower.contains(marker)))?;
    Some((*sort).to_string())
}

/// `values`, and every proxy with a secret in its address that the CLI gets from
/// this server's own environment in `env`. An error about a proxy names it.
pub fn with_inherited_proxies<'a>(values: &[&'a str], env: &'a droppen_base::process_env::Env) -> Vec<&'a str> {
    const PROXIES: [&str; 3] = ["http_proxy", "https_proxy", "all_proxy"];
    let proxies = env
        .iter()
        .filter(|(name, address)| PROXIES.contains(&name.to_ascii_lowercase().as_str()) && echo::has_secret_parts(address))
        .map(|(_, address)| address.as_str());
    values.iter().copied().chain(proxies).collect()
}

/// Where a probe runs: a config directory with no login of its own, plus an
/// empty working directory so the CLI adopts no project of the user's.
///
/// Fresh per probe, and removed afterwards. It must not be the managed root: the
/// probe must answer for this token alone, with no login of the root's own in
/// reach and no session state left behind in a root that real sessions use.
pub struct Scratch(PathBuf);

impl Scratch {
    /// A fresh scratch under the data directory, with its config, working and
    /// `CODEX_HOME` directories made.
    pub async fn make(paths: &Paths) -> std::io::Result<Self> {
        let root = paths.data_dir().join("verify").join(uuid::Uuid::new_v4().to_string());
        tokio::fs::create_dir_all(root.join("claude")).await?;
        tokio::fs::create_dir_all(root.join("cwd")).await?;
        tokio::fs::create_dir_all(root.join("codex")).await?;
        Ok(Self(root))
    }

    /// The config directory a probe's CLI is pointed at, with no login in it.
    pub fn config_dir(&self) -> PathBuf {
        self.0.join("claude")
    }

    /// The empty directory a probe runs in.
    pub fn cwd(&self) -> PathBuf {
        self.0.join("cwd")
    }

    /// `CODEX_HOME` for a codex probe. Created by [`Scratch::make`], never left
    /// to the CLI: `codex` exits with "Error finding codex home" rather than
    /// creating a `CODEX_HOME` that is not there.
    pub fn codex_home(&self) -> PathBuf {
        self.0.join("codex")
    }
}

/// Run a short-lived CLI verification probe with a clean stdin, `kill_on_drop`,
/// and [`PROBE_TIMEOUT`]. Returns `(success, stdout, stderr)`, or a [`NoAnswer`]
/// if the process could not be started or timed out.
pub async fn run_cli_probe<I, S>(
    program: &str,
    args: I,
    cwd: &std::path::Path,
    env: &droppen_base::process_env::Env,
) -> Result<(bool, String, String), NoAnswer>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        // Dropping the future on timeout must take the CLI with it, or a probe
        // outlives the request that started it.
        .kill_on_drop(true);
    droppen_base::process_env::apply_env(&mut command, env);

    let output = match tokio::time::timeout(PROBE_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => return Err(NoAnswer::NotStarted(format!("the `{program}` CLI could not be started: {error}"))),
        Err(_) => return Err(NoAnswer::TimedOut),
    };
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// The cleanup is a `Drop` rather than a call at the end of the happy path,
/// because there is no happy path to put it on: every early return in a login's
/// check after the scratch is made is a probe that failed, and those are exactly
/// the runs that would leave a directory behind. Synchronous removal inside an async fn is fine here — the
/// tree is two empty directories plus whatever the CLI wrote into a throwaway
/// config, so it is a handful of syscalls, not a walk of a project.
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A path set under `home` whose data directory is a file, so no check can make
/// its scratch directory, and every check stops before it starts a CLI.
#[cfg(any(test, feature = "test-support"))]
pub fn paths_where_no_scratch_can_be_made(home: &std::path::Path) -> Paths {
    let paths = Paths::new(home.to_path_buf());
    let data = paths.data_dir();
    assert!(
        data.starts_with(home),
        "DROPPEN_DATA_DIR is set, so this would write outside the test's home"
    );
    std::fs::create_dir_all(data.parent().expect("the data directory has a parent")).expect("data parent");
    std::fs::write(&data, "").expect("a file where the data directory goes");
    paths
}

/// A stand-in CLI, alone in a directory that is to be the whole `PATH` of a
/// check: a `sh` script that writes down how it was started — its arguments one
/// per line in `argv`, its working directory in `cwd`, each named variable in a
/// file of that name, all beside itself — and then runs the given tail. Builtins
/// only, because nothing else is on that `PATH`.
#[cfg(any(test, feature = "test-support"))]
pub struct StubCli(tempfile::TempDir);

#[cfg(any(test, feature = "test-support"))]
impl StubCli {
    /// A stub called `name` that writes down `vars` and then runs `tail`.
    pub fn new(name: &str, vars: &[&str], tail: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("the stub's directory");
        let at = dir.path().display();
        let mut script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{at}/argv'\npwd -P > '{at}/cwd'\n");
        for var in vars {
            script.push_str(&format!("printf '%s' \"${var}\" > '{at}/{var}'\n"));
        }
        script.push_str(tail);
        let stub = dir.path().join(name);
        std::fs::write(&stub, script).expect("the stub");
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        Self(dir)
    }

    /// The `PATH` that finds the stub and nothing else.
    pub fn path(&self) -> String {
        self.0.path().to_string_lossy().into_owned()
    }

    /// What the stub wrote down under `what`.
    pub fn recorded(&self, what: &str) -> String {
        std::fs::read_to_string(self.0.path().join(what)).unwrap_or_else(|error| panic!("the stub never wrote {what}: {error}"))
    }
}

impl Logins {
    /// Spend one real request proving the credential works.
    ///
    /// Fails only where there is nothing to check, with the store's own error, so
    /// that the refusal reads exactly as the store's does. Otherwise never panics
    /// and never fails: everything that is not a clean run or a clean refusal
    /// comes back as [`Verdict::Unverifiable`].
    pub async fn verify_secret(&self, paths: &Paths, provider: AccountProvider, credential: &Credential) -> Result<Verdict, AccountError> {
        let (secret, env) = match credential {
            Credential::Oauth(secret) => (secret.as_str(), Vec::new()),
            Credential::Env(env) => ("", env.clone()),
            Credential::NativeLogin | Credential::Local => return Ok(Verdict::Valid),
        };
        // A block that cannot be turned into a spawn is refused outright rather
        // than probed: there is nothing to run. Only codex can say this, and only
        // about a block with no key variable in it.
        let login = self.of(provider);
        let launch = login.spawn_env(credential.kind(), secret, &env)?;
        // A launch says which CLI it starts, and only the credential's own may
        // check it: a login filed under the other CLI would run the wrong program
        // and vouch for a credential it never tested. Refused as the store refuses
        // such a launch for a spawn.
        if launch.provider != provider {
            return Err(AccountError::ProviderMismatch {
                account: provider,
                wanted: launch.provider,
            });
        }
        let values = credential.values();
        Ok(login.verify(paths, &launch, &values).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::login::Login;
    use crate::store::{AccountError, AccountKind, AccountLaunch};
    use droppen_base::env_block::{parse_env_block, EnvVar};
    use droppen_base::process_env::redact_values;
    use futures_util::future::BoxFuture;
    use std::sync::{Arc, Mutex};

    /// Which login checked which credential's values.
    type Calls = Arc<Mutex<Vec<(AccountProvider, Vec<String>)>>>;

    /// A login that builds launches for the CLI it was made as, and writes down
    /// each credential that reaches its check.
    struct Recording {
        provider: AccountProvider,
        calls: Calls,
    }

    impl Login for Recording {
        fn spawn_env(&self, kind: AccountKind, secret: &str, env: &[EnvVar]) -> Result<AccountLaunch, AccountError> {
            Ok(AccountLaunch {
                provider: self.provider,
                env: kind.vars(secret, env),
                extra_args: Vec::new(),
            })
        }

        fn verify<'a>(&'a self, _paths: &'a Paths, _launch: &'a AccountLaunch, secrets: &'a [&'a str]) -> BoxFuture<'a, Verdict> {
            let values = secrets.iter().map(|value| value.to_string()).collect();
            self.calls.lock().expect("calls").push((self.provider, values));
            Box::pin(async { Verdict::Valid })
        }
    }

    /// Two recording logins: the one filed under Claude makes launches for
    /// `claude`, the one filed under Codex for `codex`.
    fn recording(claude: AccountProvider, codex: AccountProvider) -> (Logins, Calls) {
        let calls = Calls::default();
        let logins = Logins {
            claude: Arc::new(Recording {
                provider: claude,
                calls: calls.clone(),
            }),
            codex: Arc::new(Recording {
                provider: codex,
                calls: calls.clone(),
            }),
            agy: Arc::new(Recording {
                provider: AccountProvider::Agy,
                calls: calls.clone(),
            }),
        };
        (logins, calls)
    }

    /// A login filed under the other CLI checks nothing: the launch it builds
    /// names its own CLI, and that is refused before any check runs.
    #[tokio::test]
    async fn a_login_filed_under_the_other_cli_checks_nothing() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = paths_where_no_scratch_can_be_made(home.path());
        let (logins, calls) = recording(AccountProvider::Codex, AccountProvider::Claude);
        let claude = Credential::Oauth("claude-test-token".to_string());
        let codex = Credential::Env(parse_env_block("OPENAI_API_KEY=codex-test-key").expect("block"));

        let refused = logins.verify_secret(&paths, AccountProvider::Claude, &claude).await;
        assert!(
            matches!(
                refused,
                Err(AccountError::ProviderMismatch {
                    account: AccountProvider::Claude,
                    wanted: AccountProvider::Codex
                })
            ),
            "{refused:?}"
        );
        let refused = logins.verify_secret(&paths, AccountProvider::Codex, &codex).await;
        assert!(
            matches!(
                refused,
                Err(AccountError::ProviderMismatch {
                    account: AccountProvider::Codex,
                    wanted: AccountProvider::Claude
                })
            ),
            "{refused:?}"
        );
        assert!(calls.lock().expect("calls").is_empty(), "no check ran");
    }

    /// Each credential is checked by its own CLI's login, with its own values
    /// to take out of whatever comes back.
    #[tokio::test]
    async fn each_credential_is_checked_by_its_own_clis_login() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = paths_where_no_scratch_can_be_made(home.path());
        let (logins, calls) = recording(AccountProvider::Claude, AccountProvider::Codex);
        let claude = Credential::Oauth("claude-test-token".to_string());
        let codex = Credential::Env(parse_env_block("OPENAI_API_KEY=codex-test-key").expect("block"));

        let checked = logins.verify_secret(&paths, AccountProvider::Claude, &claude).await;
        assert!(matches!(checked, Ok(Verdict::Valid)), "{checked:?}");
        let checked = logins.verify_secret(&paths, AccountProvider::Codex, &codex).await;
        assert!(matches!(checked, Ok(Verdict::Valid)), "{checked:?}");
        assert_eq!(
            *calls.lock().expect("calls"),
            vec![
                (AccountProvider::Claude, vec!["claude-test-token".to_string()]),
                (AccountProvider::Codex, vec!["codex-test-key".to_string()]),
            ]
        );
    }

    /// What is said of a CLI that printed `words` and nothing else.
    fn reason(words: &str, values: &[&str]) -> String {
        let output = CliOutput { stdout: "", stderr: words };
        output.reason(words, None, values)
    }

    #[test]
    fn a_refusal_is_quoted_back_without_the_credential_in_it() {
        let text = reason("Authentication failed for sk-ant-oat01-AbCdEfGhIjKlMnOp\n\nrun /login\n", &[]);
        assert!(!text.contains("AbCdEfGhIjKlMnOp"), "the secret must never reach a response: {text}");
        assert!(text.contains("[redacted]"), "{text}");
        assert_eq!(text, "Authentication failed for sk-ant-\u{2026}[redacted] · run /login");
    }

    /// The credential being checked is not in the store yet — a refusal never
    /// stores anything — and an `auth_token` or a relay key looks like nothing
    /// a pattern could find. So the probe redacts the one value it was handed.
    #[test]
    fn the_credential_being_probed_is_removed_by_value_before_it_is_ever_stored() {
        let secret = "hunter2-gateway-issued-value";
        let text = reason(&format!("401 unauthorized for {secret} at https://gw/v1"), &[secret]);
        assert!(!text.contains("hunter2"), "the value must not reach a 400 body: {text}");
        assert_eq!(text, "401 unauthorized for [redacted] at https://gw/v1");

        // And the pattern still runs underneath, for credentials this probe was
        // never handed — a login the CLI found for itself, a key in its output.
        let both = reason("bad token hunter2-gateway-issued-value; config has sk-ant-oat01-AbCdEfGhIj", &[secret]);
        assert!(!both.contains("hunter2") && !both.contains("AbCdEfGhIj"), "{both}");

        // A short "secret" is a word, and replacing every occurrence of one
        // would shred the sentence it appears in.
        assert_eq!(redact_values("the key is bad", ["key"]), "the key is bad");
        assert_eq!(redact_values("nothing here", [secret]), "nothing here");
    }

    #[test]
    fn a_failure_without_words_says_so() {
        assert_eq!(reason(" \n", &[]), "the claude CLI rejected the token without saying why");
    }

    /// Words that may hold a secret are left out, and what is said instead tells
    /// the kinds of failure apart that a user can do something about.
    #[test]
    fn words_left_out_leave_the_sort_of_failure() {
        let address = "https://me:pass@gw.example.com/v1";
        for (words, sort) in [
            (
                "ERROR: unexpected status 401 Unauthorized: no me:pass",
                "the server answered with HTTP status 401 · ",
            ),
            ("API Error: 502 Bad Gateway", "the server answered with HTTP status 502 · "),
            ("SSL certificate has expired", "the server's certificate was not accepted · "),
            (
                "Unable to connect to API (CERT_HAS_EXPIRED)",
                "the server's certificate was not accepted · ",
            ),
            ("Invalid URL: https://me:pass@gw.example.com", "the address is not a valid URL · "),
            ("Can't reach the API server (ENOTFOUND)", "the server could not be reached · "),
            ("Connection failed: error sending request", "the server could not be reached · "),
            ("We're currently experiencing high demand", "the server is overloaded or out of order · "),
            ("No such model, me:pass, on port 8502", ""),
        ] {
            assert_eq!(reason(words, &[address]), format!("{sort}{WORDS_LEFT_OUT}"), "{words}");
        }
        let output = CliOutput { stdout: "", stderr: "" };
        assert_eq!(
            output.reason("密钥无效", Some(401), &[address]),
            format!("the server answered with HTTP status 401 · {WORDS_LEFT_OUT}"),
            "a status the CLI gave apart from its words"
        );
    }

    /// The proxy of the machine reaches the CLI too, and is in no block.
    #[test]
    fn a_proxy_that_signs_in_counts_as_a_value_the_cli_was_started_with() {
        let env = [
            ("HTTPS_PROXY", "http://me:pass@proxy.example.com:3128"),
            ("http_proxy", "http://proxy.example.com:3128"),
            ("PATH", "/opt/python@3/bin:/usr/bin"),
        ];
        let env = env.map(|(name, value)| (name.to_string(), value.to_string())).into();
        assert_eq!(
            with_inherited_proxies(&["the-key"], &env),
            ["the-key", "http://me:pass@proxy.example.com:3128"]
        );
    }

    #[test]
    fn a_wall_of_output_is_cut_to_something_showable() {
        for wall in ["x", "é"] {
            let text = reason(&wall.repeat(4096), &[]);
            assert!(text.len() <= MAX_REASON && text.len() + 2 > MAX_REASON, "cut to {} bytes", text.len());
        }
    }

    /// `codex` refuses to start at all when `CODEX_HOME` names a path that is
    /// not there — "Error finding codex home: … but that path does not exist",
    /// verified against codex-cli 0.154.0. A scratch that left the directory to
    /// the CLI would therefore make *every* codex check answer `Unverifiable`
    /// without ever testing the key, which is the one thing a probe exists not
    /// to do.
    #[tokio::test]
    async fn a_scratch_has_both_clis_homes_on_disk_before_either_is_started() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let scratch = Scratch::make(&paths).await.expect("scratch");
        assert!(scratch.config_dir().is_dir(), "CLAUDE_CONFIG_DIR");
        assert!(scratch.cwd().is_dir(), "the working directory");
        assert!(scratch.codex_home().is_dir(), "CODEX_HOME: codex will not start without it");

        let root = scratch.codex_home().parent().expect("root").to_path_buf();
        drop(scratch);
        assert!(!root.exists(), "and the whole probe directory goes when it does");
    }
}
