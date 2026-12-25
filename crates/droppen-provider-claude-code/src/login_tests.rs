use super::*;
use droppen_base::env_block::parse_env_block;
use droppen_accounts::verify::StubCli;
use droppen_base::process_env::{set_child_path, ChildPathGuard};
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

fn output<'a>(stdout: &'a str, stderr: &'a str) -> CliOutput<'a> {
    CliOutput { stdout, stderr }
}

/// A finished check is judged by its exit status first, then, on a
/// failure, by its words: over its limit is a working account, a refusal
/// is quoted without the credential, and anything else proves nothing.
#[test]
fn a_finished_check_is_judged_by_its_exit_and_then_its_words() {
    let login = ClaudeCodeLogin;
    assert_eq!(
        login.verdict(&oauth_launch(), true, output("{\"result\":\"pong\"}", ""), &[]),
        Verdict::Valid
    );
    assert_eq!(
        login.verdict(&oauth_launch(), true, output("", "unauthorized"), &[]),
        Verdict::Valid,
        "a clean exit is a request that went through, whatever was printed beside it"
    );

    let refused = login.verdict(
        &oauth_launch(),
        false,
        output("", "API Error: 401 Unauthorized for not-a-real-token"),
        &["not-a-real-token"],
    );
    let Verdict::Invalid(why) = refused else { panic!("a refusal: {refused:?}") };
    assert!(why.starts_with("the token was refused: "), "{why}");
    assert!(!why.contains("not-a-real-token"), "the credential is taken out: {why}");

    assert_eq!(
        login.verdict(&oauth_launch(), false, output("", "HTTP 429 Too Many Requests: unauthorized"), &[]),
        Verdict::Unverifiable("the account is rate-limited, so the token could not be checked".to_string()),
        "a rate limit outranks words that would otherwise be a refusal"
    );
    let failed = login.verdict(&oauth_launch(), false, output("", "getaddrinfo ENOTFOUND api.anthropic.com"), &[]);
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
    let _path = ChildPathGuard::take();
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
    let _path = ChildPathGuard::take();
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
    let _path = ChildPathGuard::take();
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
        "API Error: Unable to connect to API: certificate has expired (CERT_HAS_EXPIRED)",
        "API Error: Unable to connect to API (CERT_HAS_EXPIRED)",
        "API Error: SSL certificate expired",
        "API Error: the gateway sent an expired certificate",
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

/// A gateway words its refusals as it likes, in any language. The status beside
/// the words is what counts, and it counts against the words too.
#[tokio::test]
async fn the_status_decides_whatever_the_words_are() {
    let refused = |words: &str| Verdict::Invalid(format!("the token was refused: {words}"));
    let failed = |words: &str| Verdict::Unverifiable(format!("the check itself failed, so the token was not tested: {words}"));
    let limited = |_: &str| Verdict::Unverifiable("the account is rate-limited, so the token could not be checked".to_string());
    for (status, words, verdict) in [
        ("401", "密钥无效", &refused as &dyn Fn(&str) -> Verdict),
        ("401", "key revoked", &refused),
        (r#""401""#, "key revoked", &refused),
        ("403", "Access denied", &refused),
        ("429", "请求过于频繁", &limited),
        ("500", "authentication backend is down", &failed),
        ("503", "401 from upstream", &failed),
        ("404", "no such model", &failed),
        ("null", "密钥无效", &failed),
    ] {
        assert_eq!(
            verdict_on(&oauth_launch(), &printed(94, status, words), "", &[]).await,
            verdict(words),
            "{status}: {words}"
        );
    }
}

/// Without a status, stderr counts when it repeats a server's refusal. A
/// warning does not, nor does anything about a login: neither has to be about
/// the credential that was tried.
#[tokio::test]
async fn a_refusal_on_stderr_counts_where_the_result_has_no_status() {
    let stopped = "Execution error";
    for line in ["API Error: 401 key revoked", "Error: Invalid API key", "403 Forbidden"] {
        assert_eq!(
            verdict_on(&oauth_launch(), &printed(94, "null", stopped), &format!("starting\n{line}\nbye"), &[]).await,
            Verdict::Invalid(format!("the token was refused: {line}"))
        );
    }
    for line in [
        "warning: your sign-in has expired",
        "Your OAuth session has expired. Please run /login",
        "[WARN] telemetry: 401 Unauthorized",
        "MCP server docs: 401 Unauthorized",
        "HTTP 429 Too Many Requests: unauthorized",
    ] {
        let verdict = verdict_on(&oauth_launch(), &printed(94, "null", stopped), line, &[]).await;
        let wanted = Verdict::Unverifiable(format!("the check itself failed, so the token was not tested: {stopped}"));
        assert_eq!(verdict, wanted, "{line}");
    }
    assert!(
        matches!(
            verdict_on(&oauth_launch(), &printed(94, "500", stopped), "401 Unauthorized", &[]).await,
            Verdict::Unverifiable(_)
        ),
        "a status outranks stderr"
    );
}

/// The numbers of the JSON are not a status, whether or not there are words in
/// it, and whatever is printed around it or missing from it.
#[tokio::test]
async fn a_result_is_never_read_for_its_numbers() {
    let offline = "API Error: Can't reach the API server (ENOTFOUND)";
    let silent = printed(401, "null", "");
    let failed = |words: &str| Verdict::Unverifiable(format!("the check itself failed, so the token was not tested: {words}"));
    for (stdout, stderr, words) in [
        (silent.clone(), "", "claude gave no reason"),
        (silent.replace(r#""result":"""#, r#""result":null"#), "", "claude gave no reason"),
        (silent, "error: unknown option", "error: unknown option"),
        (printed(401, "404", ""), "", "HTTP status 404"),
        (format!("update available\n{}\nbye", printed(401, "null", offline)), "", offline),
        (format!("Welcome back!{}", printed(401, "null", offline)), "", offline),
        (printed(401, "null", offline).replace(',', ",\n"), "", offline),
        (
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"duration_ms":401,"errors":["no such model"]}"#.to_string(),
            "",
            "no such model",
        ),
        // Cut short, so nobody can tell what it says.
        (
            r#"{"type":"result","duration_ms":401,"resu"#.to_string(),
            "",
            r#"{"type":"result","duration_ms":401,"resu"#,
        ),
        (r#"Hello!{"duration_ms":401,"resu"#.to_string(), "", r#"Hello!{"duration_ms":401,"resu"#),
        ("{\n  \"duration_ms\": 401,\n  \"resu".to_string(), "", r#"{ · "duration_ms": 401, · "resu"#),
    ] {
        assert_eq!(verdict_on(&oauth_launch(), &stdout, stderr, &[]).await, failed(words), "{stdout}");
    }
    for stdout in [printed(94, "401", ""), format!("update available\n{}", printed(94, "401", ""))] {
        assert_eq!(
            verdict_on(&oauth_launch(), &stdout, "", &[]).await,
            Verdict::Invalid("the token was refused: HTTP status 401".to_string()),
            "a refusal without a word is still one"
        );
    }
}

/// The words of a CLI whose block has a secret in one of its addresses, or that
/// repeat a token in another shape than it was typed in, are not shown. What is
/// said instead is what sort of failure it was.
#[tokio::test]
async fn words_that_may_hold_a_secret_are_left_out() {
    const TOKEN: &str = "gateway-issued-0001";
    const PLAIN: &str = "https://gw.example.com";
    let unreachable = "the server could not be reached";
    let invalid = "the address is not a valid URL";
    let nested = format!("API Error: bad key gate%{}2Dway-0001", "25".repeat(6));
    let mut shown = Vec::new();
    // The address, the token, the status and the words of the CLI, what it is
    // told as, and what must not come back.
    for (address, token, status, words, sort, secret) in [
        // A password that starts with a digit or a slash, which ends the host early.
        (
            "https://user:1234/pass@gw.example.com/",
            TOKEN,
            "null",
            "Invalid URL: https://user:1234/pass@gw.example.com:443/",
            invalid,
            "1234/pass",
        ),
        (
            "https://user:/pass@gw.example.com/",
            TOKEN,
            "null",
            "Invalid URL: https://user:/pass@gw.example.com:443/",
            invalid,
            "/pass",
        ),
        // An `@` in the path as well.
        (
            "https://user:pa/ss@gw.example.com/@scope/proxy",
            TOKEN,
            "null",
            "Invalid URL: https://user:pa/ss@gw.example.com:443/",
            invalid,
            "pa/ss",
        ),
        // A short sign-in, with another scheme and with none.
        (
            "http://me:pass@gw.example.com",
            TOKEN,
            "null",
            "Can't reach https://me:pass@gw.example.com (ENOTFOUND)",
            unreachable,
            "me:pass",
        ),
        (
            "http://me:pass@gw.example.com",
            TOKEN,
            "null",
            "Can't reach me:pass@gw.example.com (ENOTFOUND)",
            unreachable,
            "me:pass",
        ),
        // A query before a fragment, and one of a few characters.
        (
            "https://gw.example.com/v1/x?key=hunter2-in-query#v1",
            TOKEN,
            "401",
            "no access to /v1/x?key=hunter2-in-query",
            "the server answered with HTTP status 401",
            "hunter2",
        ),
        (
            "https://gw.example.com/?k=1234",
            TOKEN,
            "502",
            "no answer from /?k=1234",
            "the server answered with HTTP status 502",
            "1234",
        ),
        // A token escaped as JSON that itself looks like an escaped URL.
        (
            PLAIN,
            r#"tok"en%2F1234"#,
            "400",
            r#"{\"error\":\"bad key tok\\\"en%2F1234\"}"#,
            "the server answered with HTTP status 400",
            "en%2F1234",
        ),
        // One escaped more often than anyone looks.
        (PLAIN, "gate-way-0001", "null", nested.as_str(), "", "way-0001"),
        // One in upper case, and one broken over two lines.
        (
            PLAIN,
            TOKEN,
            "401",
            "bad key GATEWAY-ISSUED-0001",
            "the server answered with HTTP status 401",
            "GATEWAY-ISSUED",
        ),
        (
            PLAIN,
            TOKEN,
            "500",
            r"bad key gateway-iss\n  ued-0001",
            "the server answered with HTTP status 500",
            "gateway-iss",
        ),
    ] {
        let verdict = verdict_on(&launch(address), &printed(94, status, words), "", &[token, address]).await;
        let prefix = match status {
            "401" => "the token was refused",
            _ => "the check itself failed, so the token was not tested",
        };
        let separator = if sort.is_empty() { "" } else { " · " };
        let expected = format!(
            "{prefix}: {sort}{separator}the CLI's own words are not shown, because a password or a key may be in them \
             · Check ANTHROPIC_BASE_URL in the environment block."
        );
        let (Verdict::Invalid(said) | Verdict::Unverifiable(said)) = &verdict else {
            panic!("{words}: {verdict:?}")
        };
        if said.contains(secret) || *said != expected || matches!(verdict, Verdict::Invalid(_)) != (status == "401") {
            shown.push(format!("{words}\n    -> {verdict:?}"));
        }
    }
    assert!(shown.is_empty(), "{} of them went wrong:\n{}", shown.len(), shown.join("\n"));
}

/// An ordinary address and an ordinary token leave the words worth reading. The
/// token is taken out where the gateway repeats it.
#[tokio::test]
async fn an_ordinary_gateway_is_quoted_without_the_token() {
    let address = "https://gw.example.com/v1/proxy";
    let secrets = ["gateway-issued-0001", address, "claude-opus-4-1@20250805"];
    let advice = "Check ANTHROPIC_BASE_URL in the environment block.";
    for (status, words, shown) in [
        (
            "401",
            "API Error: 401 no such key: gateway-issued-0001",
            "API Error: 401 no such key: [redacted]",
        ),
        ("500", "API Error: 500 Internal server error", "API Error: 500 Internal server error"),
        (
            "null",
            "API Error: Unable to connect to API: SSL certificate has expired",
            "API Error: Unable to connect to API: SSL certificate has expired",
        ),
    ] {
        let expected = match status {
            "401" => Verdict::Invalid(format!("the token was refused: {shown} · {advice}")),
            _ => Verdict::Unverifiable(format!("the check itself failed, so the token was not tested: {shown} · {advice}")),
        };
        assert_eq!(verdict_on(&launch(address), &printed(94, status, words), "", &secrets).await, expected);
    }
}

/// A gateway that takes the request and never answers still ends in a timeout,
/// which points at the address too.
#[tokio::test(start_paused = true)]
async fn a_check_that_times_out_points_at_the_address() {
    let claude = StubCli::new("claude", &[], "while :; do :; done\n");
    let _path = ChildPathGuard::take();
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
