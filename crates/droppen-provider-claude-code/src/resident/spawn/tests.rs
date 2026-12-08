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
/// replaced, even though it carries the chat persona and the same account:
/// Read there is bounded by the user's own CLI settings, not by uploads.
/// Main's zero-tool chats and this build's chats fit.
#[test]
fn a_chat_from_the_read_enabled_build_is_replaced() {
    let wants = claude_recipe(
        &paths(),
        None,
        &SendOptions { chat: true, ..options() },
        Env::new(),
        ClaudeLogin::default(),
    )
    .fingerprint;
    assert!(!wants.chat_reads, "this build never writes the tombstone");
    let intermediate = resident::Fingerprint {
        chat_reads: true,
        ..wants.clone()
    };
    assert!(!wants.satisfied_by(&intermediate), "the Read tool must not survive the upgrade");
    let main = resident::Fingerprint {
        chat_reads: false,
        ..wants.clone()
    };
    assert!(wants.satisfied_by(&main), "main's chats have no tools either");

    // The tombstone is read and never written, so rows of this build stay
    // the bytes they always were.
    let row = serde_json::to_value(&wants).expect("encode");
    assert!(row.get("chat_reads").is_none(), "the tombstone is not serialized");
    let old = serde_json::from_str::<resident::Fingerprint>(r#"{"chat":true,"chat_reads":true}"#).expect("read an old row");
    assert!(old.chat_reads, "an old row still says it had Read");
}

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

/// A `[1m]` on an alias the account maps is what a gateway session looks
/// like: the ask is `opus` and only the environment names the real model.
/// The window is made explicit so the CLI compacts before the request
/// rather than waiting for a refusal it will not recognise.
#[test]
fn a_long_context_model_gets_the_cli_compacting_on_its_own() {
    let mut env = env_of(&[(MAPPED_MODEL_ENV[0], "deepseek-v4.1-flash[1m]")]);
    assert_eq!(enforced(&mut env, Some("opus")), Some(LARGE_CONTEXT_WINDOW.to_string()));
    // On the ask itself too, in any case.
    assert_eq!(
        enforced(&mut Env::new(), Some("DeepSeek-V4.1-Flash[1M]")),
        Some(LARGE_CONTEXT_WINDOW.to_string())
    );
    // A long-context generation with no marker is the same window.
    assert_eq!(enforced(&mut Env::new(), Some("fable")), Some(LARGE_CONTEXT_WINDOW.to_string()));
}

/// The window the account already declared for the gateway is the true
/// one, so that is the threshold — not the long-context default.
#[test]
fn the_declared_gateway_window_is_the_one_enforced() {
    let mut env = env_of(&[(MAX_CONTEXT_TOKENS_ENV, "500000"), (MAPPED_MODEL_ENV[1], "deepseek[1m]")]);
    assert_eq!(enforced(&mut env, Some("sonnet")), Some("500000".to_string()));
    // A declaration that is not a number is no declaration.
    let mut env = env_of(&[(MAX_CONTEXT_TOKENS_ENV, "lots"), (MAPPED_MODEL_ENV[1], "deepseek[1m]")]);
    assert_eq!(enforced(&mut env, Some("sonnet")), Some(LARGE_CONTEXT_WINDOW.to_string()));
}

#[test]
fn an_auto_compact_window_the_account_named_is_kept() {
    let mut env = env_of(&[
        (AUTO_COMPACT_WINDOW_ENV, "300000"),
        (MAPPED_MODEL_ENV[0], "deepseek[1m]"),
        (MAX_CONTEXT_TOKENS_ENV, "1000000"),
    ]);
    assert_eq!(enforced(&mut env, Some("opus")), Some("300000".to_string()));
}

/// The window an account's settings name is the window, for every model:
/// it reaches the spawn as the account's own variable, which the
/// long-context fill-in leaves alone. Cleared, the fill-in is back to what
/// it always was.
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
    assert_eq!(enforced(&mut launched.clone(), Some("fable")), Some(LARGE_CONTEXT_WINDOW.to_string()));
    assert_eq!(enforced(&mut launched.clone(), Some("sonnet")), None);
}

/// An ordinary 200k model already compacts on its own: the CLI recognises
/// it, so there is nothing to correct and no environment churn.
#[test]
fn an_ordinary_model_is_left_to_the_cli() {
    assert_eq!(enforced(&mut Env::new(), Some("sonnet")), None);
    assert_eq!(enforced(&mut Env::new(), Some("claude-sonnet-5")), None);
    assert_eq!(enforced(&mut Env::new(), None), None);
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
