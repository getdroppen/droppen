use super::*;

/// A rotation keeps everything a session's environment holds but the
/// account: the old account's variables go (back to the server's own value
/// where it has one), the new one's come in, the rest is untouched.
#[test]
fn swapping_accounts_changes_only_the_account_in_an_environment() {
    let pair = |key: &str, value: &str| (key.to_string(), value.to_string());
    let env: Env = [
        pair("PATH", "/session-bin:/usr/bin"),
        pair("CLAUDE_CONFIG_DIR", "/data/instances/default/claude"),
        pair("DROPPEN_NOTIFY_TOKEN", "minted-for-this-session"),
        pair("ANTHROPIC_AUTH_TOKEN", "relay-token"),
        pair("ANTHROPIC_BASE_URL", "https://relay.example"),
        pair("HTTPS_PROXY", "http://account-proxy"),
    ]
    .into_iter()
    .collect();
    let old = [
        pair("ANTHROPIC_AUTH_TOKEN", "relay-token"),
        pair("ANTHROPIC_BASE_URL", "https://relay.example"),
        pair("HTTPS_PROXY", "http://account-proxy"),
    ];
    let new = [pair("CLAUDE_CODE_OAUTH_TOKEN", "oauth-token")];
    let server = |key: &str| (key == "HTTPS_PROXY").then(|| "http://server-proxy".to_string());

    let swapped = swap_account_env(&env, &old, &new, server);
    let expected: Env = [
        pair("PATH", "/session-bin:/usr/bin"),
        pair("CLAUDE_CONFIG_DIR", "/data/instances/default/claude"),
        pair("DROPPEN_NOTIFY_TOKEN", "minted-for-this-session"),
        pair("HTTPS_PROXY", "http://server-proxy"),
        pair("CLAUDE_CODE_OAUTH_TOKEN", "oauth-token"),
    ]
    .into_iter()
    .collect();
    assert_eq!(swapped, expected);
}

fn options() -> SendOptions {
    SendOptions::default()
}

fn paths() -> Paths {
    Paths::new(std::path::PathBuf::from("/home/me"))
}

/// The prompt is no longer on the command line at all — it goes in over
/// stdin — and what is left is exactly the settings a resident is pinned
/// to. Both halves matter: a prompt that leaked back into argv would make
/// every message a new process again, and a settings flag that went missing
/// would silently run the turn under the wrong model.
#[test]
fn a_resident_carries_its_settings_and_never_the_prompt() {
    let mut options = options();
    options.model = Some("opus".into());
    options.effort = Some("high".into());
    options.permission = Some("acceptEdits".into());
    options.images = vec!["/uploads/a.png".into()];
    let args = claude_resident_flags(&paths(), &options);
    assert_eq!(
        args,
        [
            "--model",
            "opus",
            "--effort",
            "high",
            "--permission-mode",
            "acceptEdits",
            "--permission-prompt-tool",
            "stdio",
            "--add-dir",
            "/home/me/.local/share/remote-hand/uploads",
            "--disallowedTools",
            "EnterPlanMode",
            "ExitPlanMode",
        ]
    );
    assert!(!args.iter().any(|arg| arg == "--"), "nothing positional is left to guard");
    assert!(!args.iter().any(|arg| arg.contains("hello")), "the prompt goes over stdin");
    // And the attachment still reaches claude, through the prompt text the
    // driver writes rather than through a flag.
    assert!(with_claude_attachments("hello", &options).starts_with("hello\n\n[1 attached file(s)"));
}

/// A replacement takes what its message left open from the process it
/// replaces, and keeps everything the message did say — the settings it
/// named, its login, its environment and where it runs.
#[test]
fn a_replacement_takes_the_settings_its_message_left_open_from_the_running_process() {
    let login = ClaudeLogin {
        account: Some("acct-b".into()),
        credential: Some("hash-b".into()),
        compact_window: Some(500_000),
    };
    let env = env_of(&[("CLAUDE_CODE_OAUTH_TOKEN", "token-b")]);
    let live = resident::Fingerprint {
        model: Some("opus".into()),
        resolved: Some("claude-opus-5-5".into()),
        effort: Some("xhigh".into()),
        permission: Some("auto".into()),
        account: Some("acct-a".into()),
        ..Default::default()
    };

    // A cross-session message: no settings at all.
    let bus = claude_recipe(&paths(), Some("/work"), &options(), env.clone(), login.clone());
    let settled = with_open_settings_from(&bus, &live);
    assert_eq!(
        settled.args,
        claude_resident_flags(
            &paths(),
            &SendOptions {
                model: Some("opus".into()),
                effort: Some("xhigh".into()),
                permission: Some("auto".into()),
                ..options()
            }
        ),
        "exactly the line a send naming all three would have built"
    );
    assert_eq!(
        (
            settled.fingerprint.model.as_deref(),
            settled.fingerprint.effort.as_deref(),
            settled.fingerprint.permission.as_deref()
        ),
        (Some("opus"), Some("xhigh"), Some("auto"))
    );
    assert_eq!(settled.fingerprint.resolved, None, "only the CLI can say what it calls the model");
    assert_eq!(
        settled.fingerprint.account.as_deref(),
        Some("acct-b"),
        "the message's login, not the old process'"
    );
    assert_eq!(settled.fingerprint.credential.as_deref(), Some("hash-b"));
    assert_eq!(settled.fingerprint.compact_window, Some(500_000), "and the window it starts with");
    assert_eq!(settled.env, env);
    assert_eq!(settled.workdir, bus.workdir);

    // A message that named a setting keeps it; the rest still come along.
    let named = SendOptions {
        permission: Some("acceptEdits".into()),
        ..options()
    };
    let named = with_open_settings_from(&claude_recipe(&paths(), None, &named, Env::new(), ClaudeLogin::default()), &live);
    assert_eq!(named.fingerprint.permission.as_deref(), Some("acceptEdits"));
    assert_eq!(named.fingerprint.model.as_deref(), Some("opus"));
    assert_eq!(named.args.iter().filter(|arg| *arg == "--permission-mode").count(), 1, "{:?}", named.args);

    // Nothing open, nothing to take: the recipe is the one it was.
    let full = SendOptions {
        model: Some("sonnet".into()),
        effort: Some("low".into()),
        permission: Some("plan".into()),
        ..options()
    };
    let full = claude_recipe(&paths(), None, &full, Env::new(), ClaudeLogin::default());
    let kept = with_open_settings_from(&full, &live);
    assert_eq!((kept.args, kept.fingerprint), (full.args, full.fingerprint));

    // A chat takes no permission mode from anything.
    let chat_live = resident::Fingerprint {
        chat: true,
        permission: None,
        ..live.clone()
    };
    let chat = claude_recipe(
        &paths(),
        None,
        &SendOptions { chat: true, ..options() },
        Env::new(),
        ClaudeLogin::default(),
    );
    let chat = with_open_settings_from(&chat, &chat_live);
    assert_eq!(chat.fingerprint.permission, None);
    assert!(!chat.args.contains(&"--permission-mode".to_string()), "{:?}", chat.args);
    assert_eq!(chat.fingerprint.model.as_deref(), Some("opus"));
}

/// Both chats and sessions keep queued prompt text clean (no baked-in
/// upload suffix) and carry upload paths to delivery time.
#[test]
fn a_chat_prompt_names_no_upload_path() {
    let attached = SendOptions {
        chat: true,
        images: vec!["/uploads/a.png".into()],
        files: vec!["/uploads/a.txt".into()],
        ..options()
    };
    let (prompt, images, files) = claude_prompt_and_attachments("look", &attached);
    assert_eq!(prompt, "look");
    assert!(!prompt.contains("/uploads"), "no path for the model to read: {prompt}");
    assert_eq!(images, ["/uploads/a.png"]);
    assert_eq!(files, ["/uploads/a.txt"]);

    let session = SendOptions {
        images: vec!["/uploads/a.png".into()],
        files: vec!["/uploads/a.txt".into()],
        ..options()
    };
    let (prompt, images, files) = claude_prompt_and_attachments("look", &session);
    assert_eq!(prompt, "look");
    assert!(!prompt.contains("/uploads"), "session queued prompt stays clean until delivery");
    assert_eq!(images, ["/uploads/a.png"]);
    assert_eq!(files, ["/uploads/a.txt"]);
}

#[test]
fn chat_flags_replace_the_persona_and_disable_every_tool() {
    let mut options = options();
    options.chat = true;
    let args = claude_resident_flags(&paths(), &options);
    assert!(args.contains(&"--disallowedTools".to_string()));
    assert_eq!(args.iter().filter(|a| *a == "*").count(), 1);
    assert!(!args.contains(&"--tools".to_string()), "a chat never gets a tool list: {args:?}");
    assert!(args.contains(&CHAT_SYSTEM_PROMPT.to_string()));
    // The variadic flags are last, which is what replaces the `--` guard:
    // with no positional argument there is nothing left for them to eat.
    assert_eq!(args.last().expect("a flag"), "*");
    // One `--disallowedTools`, not a second for the plan tools: `*` covers
    // them, and two of a variadic flag is a question for the CLI's parser
    // nobody needs to ask.
    assert_eq!(args.iter().filter(|a| *a == "--disallowedTools").count(), 1);
}

/// The prompt tool is what lets claude ask a question at all, and the plan
/// tools go with it: `EnterPlanMode` runs unasked and only a permission
/// prompt — which a resident always refuses — leads back out.
///
/// Recorded in the fingerprint, and never the reason for a restart: a
/// resident started before the flag existed takes a message that wants it,
/// and picks the flag up the next time it is replaced for a reason of its
/// own.
#[test]
fn every_resident_can_ask_and_none_can_shut_itself_in_plan_mode() {
    for chat in [false, true] {
        let recipe = claude_recipe(&paths(), None, &SendOptions { chat, ..options() }, Env::new(), ClaudeLogin::default());
        assert!(recipe.args.windows(2).any(|pair| pair == ["--permission-prompt-tool", "stdio"]));
        assert!(recipe.fingerprint.questions);
        // Whichever variadic flag ends the line, the flag and its values
        // are the end of it: nothing after can be swallowed.
        let disallowed = recipe.args.iter().position(|arg| arg == "--disallowedTools").expect("a deny list");
        let listed = &recipe.args[disallowed + 1..];
        assert!(
            listed.iter().all(|arg| !arg.starts_with("--")),
            "the variadic list is the end of the line: {listed:?}"
        );
        if chat {
            assert_eq!(listed, ["*"]);
            assert!(!recipe.args.contains(&"--tools".to_string()));
        } else {
            assert_eq!(listed, ["EnterPlanMode", "ExitPlanMode"]);
        }
    }
    let wants = claude_recipe(&paths(), None, &options(), Env::new(), ClaudeLogin::default()).fingerprint;
    let older = resident::Fingerprint {
        questions: false,
        ..wants.clone()
    };
    assert!(wants.satisfied_by(&older), "a resident from before the flag is not restarted for it");
}

/// A chat resident from the intermediate build that ran `--tools Read` is
/// A chat never fits a process started with a permission mode, whatever
/// the body asked for: the route drops it, and a resident an earlier build
/// started with one is replaced by a process that has none.
#[test]
fn a_chat_never_fits_a_process_with_a_permission_mode() {
    let wants = claude_recipe(
        &paths(),
        None,
        &SendOptions { chat: true, ..options() },
        Env::new(),
        ClaudeLogin::default(),
    )
    .fingerprint;
    let escalated = resident::Fingerprint {
        permission: Some("bypassPermissions".into()),
        ..wants.clone()
    };
    assert!(!wants.satisfied_by(&escalated));
    assert!(
        wants.differences(&escalated).contains("no permission mode"),
        "and the report says so: {}",
        wants.differences(&escalated)
    );
    let session = claude_recipe(&paths(), None, &options(), Env::new(), ClaudeLogin::default()).fingerprint;
    assert!(
        session.satisfied_by(&resident::Fingerprint {
            permission: Some("acceptEdits".into()),
            ..session.clone()
        }),
        "sessions keep their permission modes exactly as they were"
    );
}

#[test]
fn uploads_are_a_startup_capability_not_a_per_message_setting() {
    let paths = paths();
    for chat in [false, true] {
        let plain = SendOptions { chat, ..options() };
        let first = claude_recipe(&paths, None, &plain, Env::new(), ClaudeLogin::default());
        assert_eq!(first.fingerprint.uploads, !chat);
        assert_eq!(
            first
                .args
                .windows(2)
                .any(|pair| pair == ["--add-dir", "/home/me/.local/share/remote-hand/uploads"]),
            !chat
        );
        for attached in [
            SendOptions {
                images: vec!["/uploads/a.png".into()],
                ..plain.clone()
            },
            SendOptions {
                files: vec!["/uploads/a.txt".into()],
                ..plain.clone()
            },
        ] {
            let next = claude_recipe(&paths, None, &attached, Env::new(), ClaudeLogin::default());
            assert_eq!(first.args, next.args);
            assert_eq!(first.fingerprint, next.fingerprint);
        }
    }
}

fn env_of(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect()
}

fn enforced(env: &mut Env, asked: Option<&str>) -> Option<String> {
    enforce_auto_compaction(env, asked);
    env.get(AUTO_COMPACT_WINDOW_ENV).cloned()
}

/// Third-party gateway sessions running a non-official `[1m]` model — whether
/// named on `--model`, via `ANTHROPIC_MODEL`, or through an alias mapping —
/// receive `CLAUDE_CODE_AUTO_COMPACT_WINDOW=1000000` so the CLI compacts
/// proactively rather than waiting for an unrecognised 400 error.
#[test]
fn a_third_party_gateway_long_context_model_gets_the_cli_compacting_on_its_own() {
    let base = (crate::login::CLAUDE_BASE_URL_ENV, "https://gateway.example.com");

    // Mapped alias on a third-party gateway.
    let mut env = env_of(&[base, (MAPPED_MODEL_ENV[0], "deepseek-v4.1-flash[1m]")]);
    assert_eq!(enforced(&mut env, Some("opus")), Some(LARGE_CONTEXT_WINDOW.to_string()));

    // Pinned via ANTHROPIC_MODEL with no --model flag.
    let mut env = env_of(&[base, (MODEL_ENV, "deepseek-v4.1-flash[1m]")]);
    assert_eq!(enforced(&mut env, None), Some(LARGE_CONTEXT_WINDOW.to_string()));

    // Asked directly on --model, case-insensitive, including a model whose name
    // embeds an official tier word as a non-prefix segment.
    for asked in [
        "synthetic-gateway-model[1m]",
        "DeepSeek-V4.1-Flash[1M]",
        "glm-haiku-fast[1m]",
        "deepseek/deepseek-v4.1-flash[1m]",
    ] {
        let mut env = env_of(&[base]);
        assert_eq!(enforced(&mut env, Some(asked)), Some(LARGE_CONTEXT_WINDOW.to_string()), "{asked}");
    }

    // Without a third-party ANTHROPIC_BASE_URL, even a custom [1m] model is not
    // auto-injected.
    assert_eq!(enforced(&mut Env::new(), Some("synthetic-gateway-model[1m]")), None);
}

/// Official Claude paths — OAuth, local bare login, direct official API key
/// (with or without explicit `api.anthropic.com`), and reverse proxies serving
/// official Claude models — never get `CLAUDE_CODE_AUTO_COMPACT_WINDOW`
/// injected, preserving `/autocompact`, `settings.json`, and the CLI default.
#[test]
fn official_claude_sessions_are_left_to_the_cli_even_on_1m_models() {
    let official_1m_models = [
        "claude-opus-4-8[1m]",
        "claude-sonnet-4-6[1M]",
        "opus[1m]",
        "sonnet[1m]",
        "haiku[1m]",
        "fable",
        "fable[1m]",
        "mythos",
        "opus-5",
        "claude-opus-5",
        "opusplan[1m]",
        "anthropic/claude-opus-4-8[1m]",
        "us.anthropic.claude-sonnet-4-6-v1:0[1m]",
        "anthropic.claude-opus-4-6-v1[1m]",
    ];

    // 1. OAuth account (no autoCompactWindow configured).
    for model in official_1m_models {
        let mut env = env_of(&[("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oauth-test")]);
        assert_eq!(enforced(&mut env, Some(model)), None, "oauth {model}");
    }

    // 2. Local bare login (empty env).
    for model in official_1m_models {
        assert_eq!(enforced(&mut Env::new(), Some(model)), None, "local {model}");
    }

    // 3. Direct official API key (without base URL, and with api.anthropic.com).
    for base in [
        None,
        Some(""),
        Some("   "),
        Some("https://api.anthropic.com"),
        Some("https://api.anthropic.com/"),
        Some("https://API.ANTHROPIC.COM:443/v1"),
        Some("https://api.anthropic.com./v1"),
    ] {
        let mut vars = vec![("ANTHROPIC_API_KEY", "sk-ant-api-test")];
        if let Some(url) = base {
            vars.push((crate::login::CLAUDE_BASE_URL_ENV, url));
        }
        for model in official_1m_models {
            let mut env = env_of(&vars);
            assert_eq!(enforced(&mut env, Some(model)), None, "api-key base={base:?} {model}");
        }
    }

    // 4. Reverse proxy (custom ANTHROPIC_BASE_URL) serving official Claude models
    //    via asked, ANTHROPIC_MODEL, or alias mappings.
    let proxy = (crate::login::CLAUDE_BASE_URL_ENV, "https://proxy.corp.example");
    for model in official_1m_models {
        let mut env = env_of(&[proxy, ("ANTHROPIC_AUTH_TOKEN", "proxy-token")]);
        assert_eq!(enforced(&mut env, Some(model)), None, "proxy asked {model}");

        let mut env = env_of(&[proxy, (MODEL_ENV, model)]);
        assert_eq!(enforced(&mut env, None), None, "proxy ANTHROPIC_MODEL {model}");

        let mut env = env_of(&[proxy, (MAPPED_MODEL_ENV[0], model)]);
        assert_eq!(enforced(&mut env, Some("opus")), None, "proxy mapped {model}");
    }
}

/// Exact classification boundary tests for official API host and model checks.
#[test]
fn official_host_and_model_predicates_match_documented_rules() {
    for official_url in [
        "https://api.anthropic.com",
        "https://api.anthropic.com/",
        "https://api.anthropic.com/v1",
        "http://api.anthropic.com:443/v1?x=1",
        "https://API.ANTHROPIC.COM./v1",
        "https://user@api.anthropic.com",
        "api.anthropic.com",
    ] {
        assert!(is_official_anthropic_base_url(official_url), "expected official: {official_url}");
    }
    for third_party_url in [
        "",
        "   ",
        "https://gateway.example.com",
        "https://api.anthropic.com.proxy.example.com",
        "https://proxy.example.com/api.anthropic.com",
        "http://127.0.0.1:8080",
        "http://[::1]:8080",
    ] {
        assert!(
            !is_official_anthropic_base_url(third_party_url),
            "expected non-official: {third_party_url}"
        );
    }

    for official_model in [
        "claude",
        "claude-opus-4-8[1m]",
        "CLAUDE-SONNET-4-6[1M]",
        "claude-opus-4-8@20260401[1m]",
        "anthropic/claude-opus-4-8[1m]",
        "publishers/anthropic/models/claude-sonnet-4-6[1m]",
        "anthropic.claude-opus-4-6-v1[1m]",
        "us.anthropic.claude-sonnet-4-6-v1:0[1m]",
        "opus[1m]",
        "opus-5",
        "opusplan[1m]",
        "sonnet[1m]",
        "haiku[1m]",
        "fable",
        "mythos",
    ] {
        assert!(is_official_claude_model(official_model), "expected official model: {official_model}");
    }
    for non_official_model in [
        "",
        "   ",
        "deepseek-v4.1-flash[1m]",
        "synthetic-gateway-model[1m]",
        "glm-5[1m]",
        "glm-haiku-fast[1m]",
        "acme-sonnet-coder[1m]",
        "opusx[1m]",
        "deepseek/deepseek-v4.1-flash[1m]",
        "anthropic/custom-model[1m]",
    ] {
        assert!(
            !is_official_claude_model(non_official_model),
            "expected non-official model: {non_official_model}"
        );
    }
}

/// The window the account explicitly declared via `CLAUDE_CODE_MAX_CONTEXT_TOKENS`
/// is always enforced when it is a positive integer; non-numeric or zero values
/// are ignored and only fall back to `1000000` on a third-party gateway `[1m]`
/// model.
#[test]
fn the_declared_gateway_window_is_the_one_enforced() {
    let base = (crate::login::CLAUDE_BASE_URL_ENV, "https://gateway.example.com");

    let mut env = env_of(&[base, (MAX_CONTEXT_TOKENS_ENV, "500000"), (MAPPED_MODEL_ENV[1], "deepseek[1m]")]);
    assert_eq!(enforced(&mut env, Some("sonnet")), Some("500000".to_string()));

    // Positive CLAUDE_CODE_MAX_CONTEXT_TOKENS applies even without [1m] or base URL.
    let mut env = env_of(&[(MAX_CONTEXT_TOKENS_ENV, "256000")]);
    assert_eq!(enforced(&mut env, Some("sonnet")), Some("256000".to_string()));

    // A non-numeric or zero declaration is ignored: third-party gateway [1m]
    // falls back to 1000000, while non-gateway sessions remain unset.
    for invalid in ["lots", "0", ""] {
        let mut gw = env_of(&[base, (MAX_CONTEXT_TOKENS_ENV, invalid), (MAPPED_MODEL_ENV[1], "deepseek[1m]")]);
        assert_eq!(
            enforced(&mut gw, Some("sonnet")),
            Some(LARGE_CONTEXT_WINDOW.to_string()),
            "gw {invalid:?}"
        );

        let mut bare = env_of(&[(MAX_CONTEXT_TOKENS_ENV, invalid)]);
        assert_eq!(enforced(&mut bare, Some("claude-opus-4-8[1m]")), None, "bare {invalid:?}");
    }
}

#[test]
fn an_auto_compact_window_the_account_named_is_kept() {
    let mut env = env_of(&[
        (AUTO_COMPACT_WINDOW_ENV, "300000"),
        (crate::login::CLAUDE_BASE_URL_ENV, "https://gateway.example.com"),
        (MAPPED_MODEL_ENV[0], "deepseek[1m]"),
        (MAX_CONTEXT_TOKENS_ENV, "1000000"),
    ]);
    assert_eq!(enforced(&mut env, Some("opus")), Some("300000".to_string()));
}

/// The window an account's settings name is the window, for every model:
/// it reaches the spawn as the account's own variable, which
/// `enforce_auto_compaction` leaves alone. Once cleared on an OAuth account,
/// no variable is injected even for 1M models (`fable`, `claude-opus-4-8[1m]`),
/// returning the session to the CLI default.
#[tokio::test]
async fn an_accounts_window_setting_wins_over_the_long_context_fill_in() {
    use droppen_accounts::store::{AccountPatch, AccountsStore, Credential};
    let home = tempfile::tempdir().expect("tempdir");
    let store = AccountsStore::new(
        Arc::new(Paths::new(home.path().to_path_buf())),
        droppen_accounts::login::Logins::stand_ins(),
    );
    let account = store
        .create("Work", AccountProvider::Claude, Credential::Oauth("sk-ant-token-one".into()))
        .await
        .expect("account");
    let set = |window: Option<u64>| AccountPatch {
        auto_compact_window: Some(window),
        ..Default::default()
    };
    store.update(&account.id, set(Some(500_000))).await.expect("update").expect("found");
    let launched: Env = store.account_env(&account.id).await.expect("launch").env.into_iter().collect();
    for asked in [Some("fable"), Some("claude-opus-5-5"), Some("opus[1m]"), Some("sonnet"), None] {
        assert_eq!(enforced(&mut launched.clone(), asked), Some("500000".to_string()), "{asked:?}");
    }

    store.update(&account.id, set(None)).await.expect("update").expect("found");
    let launched: Env = store.account_env(&account.id).await.expect("launch").env.into_iter().collect();
    for asked in [Some("fable"), Some("claude-opus-4-8[1m]"), Some("opus[1m]"), Some("sonnet"), None] {
        assert_eq!(enforced(&mut launched.clone(), asked), None, "cleared oauth {asked:?}");
    }
}

/// An ordinary 200k model already compacts on its own — even on a third-party
/// gateway — so there is nothing to correct and no environment churn.
#[test]
fn an_ordinary_model_is_left_to_the_cli() {
    assert_eq!(enforced(&mut Env::new(), Some("sonnet")), None);
    assert_eq!(enforced(&mut Env::new(), Some("claude-sonnet-5")), None);
    assert_eq!(enforced(&mut Env::new(), None), None);
    let mut gateway = env_of(&[(crate::login::CLAUDE_BASE_URL_ENV, "https://gateway.example.com"), (MODEL_ENV, "glm-5")]);
    assert_eq!(enforced(&mut gateway, Some("glm-5")), None);
}

#[test]
fn mcp_config_is_inserted_before_permission_prompt_tool() {
    let cfg = Path::new("/tmp/claude-shim.json");
    let mut session_args = claude_resident_flags(&paths(), &options());
    insert_mcp_config_arg(&mut session_args, cfg);
    let mcp_pos = session_args.iter().position(|a| a == "--mcp-config").expect("--mcp-config");
    let prompt_pos = session_args
        .iter()
        .position(|a| a == "--permission-prompt-tool")
        .expect("--permission-prompt-tool");
    assert_eq!(session_args[mcp_pos + 1], "/tmp/claude-shim.json");
    assert!(mcp_pos < prompt_pos, "--mcp-config must precede --permission-prompt-tool");
    assert_eq!(session_args.last().map(String::as_str), Some("ExitPlanMode"));

    let chat_args = claude_resident_flags(&paths(), &SendOptions { chat: true, ..options() });
    assert!(!chat_args.iter().any(|a| a == "--mcp-config"), "chats never receive MCP config");
}

/// A Claude session bound to `AccountKind::Local` resumes inside `~/.claude`
/// (no `CLAUDE_CONFIG_DIR`) while merging `CLAUDE_CODE_AUTO_COMPACT_WINDOW`,
/// refuses cross-root binding/switching, and `retarget_recipe` rejects
/// `AccountKind::Local` as either `from` or `to`.
#[tokio::test]
async fn claude_local_resume_stays_in_local_root_with_auto_compact_window_and_blocks_retarget() {
    use droppen_accounts::login::Logins;
    use droppen_accounts::quota::QuotaCache;
    use droppen_accounts::store::{AccountPatch, AccountsStore, Credential};
    use droppen_instance::instance::InstanceDirs;
    use droppen_provider::{InjectionRegistry, SpawnDecoration};

    struct NoopDecoration;
    impl SpawnDecoration for NoopDecoration {
        fn decorate<'a>(&'a self, _source: Source, _id: &'a str, _env: &'a mut Env) -> futures_util::future::BoxFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let instance = InstanceDirs::new(&paths.data_dir(), "default").expect("instance dirs");
    let accounts = Arc::new(AccountsStore::new(paths.clone(), Logins::stand_ins()));
    let quota = Arc::new(QuotaCache::new(paths.clone(), Logins::stand_ins()));
    let reg = InjectionRegistry::new(paths.clone(), &instance, accounts.clone(), quota, Arc::new(NoopDecoration));
    let runs = super::super::ClaudeCodeRuns::new(reg.host.clone(), &instance, Arc::new(NoopDecoration));

    let local = accounts
        .create("Local Claude", AccountProvider::Claude, Credential::Local)
        .await
        .expect("claude local");
    accounts
        .update(
            &local.id,
            AccountPatch {
                auto_compact_window: Some(Some(420_000)),
                ..Default::default()
            },
        )
        .await
        .expect("set auto compact window")
        .expect("found");
    let managed = accounts
        .create("Managed Claude", AccountProvider::Claude, Credential::Oauth("sk-ant-managed".into()))
        .await
        .expect("claude managed");

    let session_id = "11111111-2222-4333-8444-555555555555";
    accounts
        .bind_session_account(session_id, Some(&local.id), AccountProvider::Claude)
        .await
        .expect("bind local session");

    // Turn 2 resume BEFORE transcript lands on disk: still Local root (no CLAUDE_CONFIG_DIR) + auto_compact_window.
    let (env_before, login_before) = runs.resume_claude_env(session_id, &options()).await.expect("resume before transcript");
    assert_eq!(login_before.account.as_deref(), Some(local.id.as_str()));
    assert!(
        !env_before.contains_key("CLAUDE_CONFIG_DIR"),
        "Local session must NOT set CLAUDE_CONFIG_DIR"
    );
    assert_eq!(
        env_before.get(AUTO_COMPACT_WINDOW_ENV).map(String::as_str),
        Some("420000"),
        "Local session must still carry auto_compact_window"
    );

    // Turn 2 resume AFTER transcript lands in `~/.claude/projects`: still Local root + auto_compact_window.
    let local_proj = paths.claude_root(ClaudeRoot::Local).join("projects/demo");
    std::fs::create_dir_all(&local_proj).expect("mkdir local projects");
    let local_jsonl = local_proj.join(format!("{session_id}.jsonl"));
    std::fs::write(&local_jsonl, "{}\n").expect("write transcript");
    let (env_after, login_after) = runs.resume_claude_env(session_id, &options()).await.expect("resume after transcript");
    assert_eq!(login_after.account.as_deref(), Some(local.id.as_str()));
    assert!(!env_after.contains_key("CLAUDE_CONFIG_DIR"));
    assert_eq!(env_after.get(AUTO_COMPACT_WINDOW_ENV).map(String::as_str), Some("420000"));

    // Cross-root switches are refused in both directions.
    let mut ask_managed = options();
    ask_managed.account = AccountChoice::Account(managed.id.clone());
    assert!(matches!(
        runs.resume_claude_env(session_id, &ask_managed).await,
        Err(InjectError::LocalSessionAccount)
    ));
    let managed_sid = "22222222-3333-4444-8555-666666666666";
    let managed_proj = paths.claude_root(ClaudeRoot::Managed).join("projects/demo");
    std::fs::create_dir_all(&managed_proj).expect("mkdir managed projects");
    let managed_jsonl = managed_proj.join(format!("{managed_sid}.jsonl"));
    std::fs::write(&managed_jsonl, "{}\n").expect("write managed transcript");
    let mut ask_local = options();
    ask_local.account = AccountChoice::Account(local.id.clone());
    assert!(matches!(
        runs.resume_claude_env(managed_sid, &ask_local).await,
        Err(InjectError::LocalSessionAccount)
    ));

    // retarget_recipe hard-rejects Local as either `from` or `to`.
    let dummy_recipe = claude_recipe(&paths, Some("/work"), &options(), Env::new(), ClaudeLogin::default());
    assert!(matches!(
        runs.retarget_recipe(session_id, &dummy_recipe, &local.id, &managed.id).await,
        Err(InjectError::LocalSessionAccount)
    ));
    assert!(matches!(
        runs.retarget_recipe(managed_sid, &dummy_recipe, &managed.id, &local.id).await,
        Err(InjectError::LocalSessionAccount)
    ));

    // A legacy unbound session living in `~/.claude/projects` lazily adopts and
    // binds the Claude Local account on resume, receiving its auto_compact_window
    // while remaining in the local root (no CLAUDE_CONFIG_DIR).
    let legacy_sid = "33333333-4444-4555-8666-777777777777";
    std::fs::write(local_proj.join(format!("{legacy_sid}.jsonl")), "{}\n").expect("write legacy transcript");
    assert_eq!(accounts.session_account_id_for(legacy_sid, AccountProvider::Claude).await, None);
    let (legacy_env, legacy_login) = runs.resume_claude_env(legacy_sid, &options()).await.expect("resume legacy local session");
    assert_eq!(legacy_login.account.as_deref(), Some(local.id.as_str()));
    assert!(!legacy_env.contains_key("CLAUDE_CONFIG_DIR"));
    assert_eq!(legacy_env.get(AUTO_COMPACT_WINDOW_ENV).map(String::as_str), Some("420000"));
    assert_eq!(
        accounts.session_account_id_for(legacy_sid, AccountProvider::Claude).await.as_deref(),
        Some(local.id.as_str()),
        "legacy local-root session must be lazily bound to Claude Local on resume"
    );
}
