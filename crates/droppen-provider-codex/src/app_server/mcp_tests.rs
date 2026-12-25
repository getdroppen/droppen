use droppen_base::process_env::{MCP_TOKEN_ENV, MCP_URL_ENV};

use super::*;

#[test]
fn codex_mcp_args_carry_only_the_config_path_and_never_the_token() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = dir.path().join("mcp-configs").join("codex-shim.json");
    let server = StdioMcpServer {
        name: "droppen-agents".to_string(),
        command: PathBuf::from("/usr/local/bin/droppen"),
        args: vec!["mcp-agents".to_string()],
        env: vec![
            (AGENTS_URL_ENV.to_string(), "http://127.0.0.1:9999".to_string()),
            (AGENTS_TOKEN_ENV.to_string(), "rha1.secret-token".to_string()),
            (AGENTS_SCHEDULES_ENV.to_string(), "read".to_string()),
        ],
    };
    let args = codex_mcp_args(&server, &cfg);
    assert_eq!(
        args[5],
        format!(
            "mcp_servers.droppen_agents.env={{{AGENTS_CONFIG_ENV}={},{AGENTS_SCHEDULES_ENV}=\"read\"}}",
            toml_string(&cfg.to_string_lossy())
        ),
        "which tools it lists is known before there are credentials"
    );
    assert!(
        args.iter().all(|a| !a.contains("rha1.secret-token")),
        "token must stay out of argv: {args:?}"
    );
    assert_eq!(args[0], "-c");
    assert_eq!(args[1], "mcp_servers.droppen_agents.command=\"/usr/local/bin/droppen\"");
    assert_eq!(args[3], "mcp_servers.droppen_agents.args=[\"mcp-agents\"]");
    assert!(args[5].contains(AGENTS_CONFIG_ENV), "{args:?}");

    write_codex_mcp_config(&cfg, &server).expect("write private config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let body: serde_json::Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
    assert_eq!(body["url"], "http://127.0.0.1:9999");
    assert_eq!(body["token"], "rha1.secret-token");
}

#[test]
fn toml_string_escapes_del_quotes_and_backslashes() {
    assert_eq!(toml_string("plain"), "\"plain\"");
    assert_eq!(toml_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
    assert_eq!(toml_string("bad\x7fdel"), "\"bad\\u007fdel\"");
    assert!(!toml_string("x\x7fy").contains('\x7f'));
}

#[test]
fn codex_mcp_args_handles_special_paths_and_rejects_empty_names() {
    let cfg = PathBuf::from(r#"/tmp/my "quoted"\path with spaces/codex-1.json"#);
    let server = StdioMcpServer {
        name: "droppen-agents".to_string(),
        command: PathBuf::from(r#"/Applications/My App/bin/droppen"quoted""#),
        args: vec!["mcp-agents".to_string(), "arg with \"space\"\\slash".to_string()],
        env: Vec::new(),
    };
    let args = codex_mcp_args(&server, &cfg);
    assert_eq!(args.len(), 6);
    assert_eq!(
        args[1],
        r#"mcp_servers.droppen_agents.command="/Applications/My App/bin/droppen\"quoted\"""#
    );
    assert_eq!(args[3], r#"mcp_servers.droppen_agents.args=["mcp-agents","arg with \"space\"\\slash"]"#);
    assert_eq!(
        args[5],
        format!(r#"mcp_servers.droppen_agents.env={{{AGENTS_CONFIG_ENV}="/tmp/my \"quoted\"\\path with spaces/codex-1.json"}}"#)
    );

    for invalid_name in ["", "   ", "---", "___"] {
        let bad = StdioMcpServer {
            name: invalid_name.to_string(),
            ..server.clone()
        };
        assert!(
            codex_mcp_args(&bad, &cfg).is_empty(),
            "invalid server name {invalid_name:?} must emit no TOML overrides"
        );
    }
}

fn mcp_server_with_env(name: &str, env: Vec<(&str, &str)>) -> StdioMcpServer {
    StdioMcpServer {
        name: name.to_string(),
        command: PathBuf::from("/usr/local/bin/droppen"),
        args: Vec::new(),
        env: env.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
    }
}

#[test]
fn write_codex_mcp_file_with_keys_exact_bytes_for_agents_extra_and_both() {
    let dir = tempfile::tempdir().expect("tempdir");
    let agents = mcp_server_with_env(
        "droppen-agents",
        vec![(AGENTS_URL_ENV, "http://127.0.0.1:4321"), (AGENTS_TOKEN_ENV, "test-agents-token")],
    );
    let extra = mcp_server_with_env(
        "sample-memory",
        vec![
            (MCP_URL_ENV, "http://127.0.0.1:4321/api/mcp-proxy/sample-memory"),
            (MCP_TOKEN_ENV, "test-extra-token"),
        ],
    );

    let agents_only = dir.path().join("agents-only").join("codex-1.json");
    mcp::write_codex_mcp_file_with_keys(&agents_only, Some(&agents), &[]).expect("write agents only");
    assert_eq!(
        std::fs::read(&agents_only).expect("read agents only"),
        br#"{"url":"http://127.0.0.1:4321","token":"test-agents-token"}"#,
    );

    let extra_only = dir.path().join("extra-only").join("codex-2.json");
    mcp::write_codex_mcp_file_with_keys(&extra_only, None, &[("sample-memory".to_string(), &extra)]).expect("write extra only");
    assert_eq!(
        std::fs::read(&extra_only).expect("read extra only"),
        br#"{"servers":{"sample-memory":{"url":"http://127.0.0.1:4321/api/mcp-proxy/sample-memory","token":"test-extra-token"}}}"#,
    );

    let both = dir.path().join("both").join("codex-3.json");
    mcp::write_codex_mcp_file_with_keys(&both, Some(&agents), &[("sample-memory".to_string(), &extra)]).expect("write both");
    assert_eq!(
        std::fs::read(&both).expect("read both"),
        concat!(
            r#"{"url":"http://127.0.0.1:4321","token":"test-agents-token","#,
            r#""servers":{"sample-memory":{"url":"http://127.0.0.1:4321/api/mcp-proxy/sample-memory","token":"test-extra-token"}}}"#,
        )
        .as_bytes(),
    );
}

#[test]
fn write_codex_mcp_file_with_keys_preserves_insertion_order_and_escapes_values() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = dir.path().join("order").join("codex-order.json");
    let agents = mcp_server_with_env(
        "droppen-agents",
        vec![
            (AGENTS_URL_ENV, r#"http://127.0.0.1:4321/agents"q"\中文"#),
            (AGENTS_TOKEN_ENV, r#"test-token-"agents"\令牌"#),
        ],
    );
    let zeta = mcp_server_with_env(
        "zeta-server",
        vec![
            (MCP_URL_ENV, r#"http://127.0.0.1:4321/zeta"引号"\路径"#),
            (MCP_TOKEN_ENV, r#"test-token-zeta\"中文""#),
        ],
    );
    let alpha = mcp_server_with_env(
        "alpha-server",
        vec![
            (MCP_URL_ENV, r#"http://127.0.0.1:4321/alpha\反斜杠"#),
            (MCP_TOKEN_ENV, "test-token-alpha"),
        ],
    );
    let middle = mcp_server_with_env(
        "middle-server",
        vec![(MCP_URL_ENV, "http://127.0.0.1:4321/middle"), (MCP_TOKEN_ENV, r#"中文"token"\end"#)],
    );
    let entries = vec![
        ("zeta-key".to_string(), &zeta),
        ("alpha-key".to_string(), &alpha),
        ("middle-key".to_string(), &middle),
    ];

    mcp::write_codex_mcp_file_with_keys(&cfg, Some(&agents), &entries).expect("write ordered");
    let expected = concat!(
        r#"{"url":"http://127.0.0.1:4321/agents\"q\"\\中文","token":"test-token-\"agents\"\\令牌","servers":{"#,
        r#""zeta-key":{"url":"http://127.0.0.1:4321/zeta\"引号\"\\路径","token":"test-token-zeta\\\"中文\""},"#,
        r#""alpha-key":{"url":"http://127.0.0.1:4321/alpha\\反斜杠","token":"test-token-alpha"},"#,
        r#""middle-key":{"url":"http://127.0.0.1:4321/middle","token":"中文\"token\"\\end"}"#,
        r#"}}"#,
    );
    assert_eq!(std::fs::read(&cfg).expect("read ordered"), expected.as_bytes());
}

#[test]
fn write_codex_mcp_file_with_keys_skips_incomplete_extra_and_omits_empty_servers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let agents = mcp_server_with_env(
        "droppen-agents",
        vec![(AGENTS_URL_ENV, "http://127.0.0.1:4321"), (AGENTS_TOKEN_ENV, "test-agents-token")],
    );
    let missing_url = mcp_server_with_env("no-url", vec![(MCP_TOKEN_ENV, "test-token-no-url")]);
    let missing_token = mcp_server_with_env("no-token", vec![(MCP_URL_ENV, "http://127.0.0.1:4321/no-token")]);
    let valid = mcp_server_with_env(
        "kept",
        vec![(MCP_URL_ENV, "http://127.0.0.1:4321/kept"), (MCP_TOKEN_ENV, "test-token-kept")],
    );

    let mixed_path = dir.path().join("mixed").join("codex-mixed.json");
    let mixed = vec![
        ("no-url".to_string(), &missing_url),
        ("kept".to_string(), &valid),
        ("no-token".to_string(), &missing_token),
    ];
    mcp::write_codex_mcp_file_with_keys(&mixed_path, None, &mixed).expect("write mixed");
    assert_eq!(
        std::fs::read(&mixed_path).expect("read mixed"),
        br#"{"servers":{"kept":{"url":"http://127.0.0.1:4321/kept","token":"test-token-kept"}}}"#,
    );

    let all_skipped_path = dir.path().join("skipped").join("codex-skipped.json");
    let all_skipped = vec![("no-url".to_string(), &missing_url), ("no-token".to_string(), &missing_token)];
    mcp::write_codex_mcp_file_with_keys(&all_skipped_path, Some(&agents), &all_skipped).expect("write agents with all skipped extra");
    assert_eq!(
        std::fs::read(&all_skipped_path).expect("read agents with all skipped extra"),
        br#"{"url":"http://127.0.0.1:4321","token":"test-agents-token"}"#,
    );
}

#[test]
fn write_codex_mcp_file_with_keys_duplicate_mount_key_replaces_in_place() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = dir.path().join("dup").join("codex-dup.json");
    let first = mcp_server_with_env(
        "first",
        vec![(MCP_URL_ENV, "http://127.0.0.1:4321/old"), (MCP_TOKEN_ENV, "test-token-old")],
    );
    let between = mcp_server_with_env(
        "between",
        vec![(MCP_URL_ENV, "http://127.0.0.1:4321/between"), (MCP_TOKEN_ENV, "test-token-between")],
    );
    let replacement = mcp_server_with_env(
        "replacement",
        vec![(MCP_URL_ENV, "http://127.0.0.1:4321/new"), (MCP_TOKEN_ENV, "test-token-new")],
    );
    let entries = vec![
        ("zeta-dup".to_string(), &first),
        ("alpha-between".to_string(), &between),
        ("zeta-dup".to_string(), &replacement),
    ];

    mcp::write_codex_mcp_file_with_keys(&cfg, None, &entries).expect("write duplicate mount keys");
    let expected = concat!(
        r#"{"servers":{"#,
        r#""zeta-dup":{"url":"http://127.0.0.1:4321/new","token":"test-token-new"},"#,
        r#""alpha-between":{"url":"http://127.0.0.1:4321/between","token":"test-token-between"}"#,
        r#"}}"#,
    );
    assert_eq!(std::fs::read(&cfg).expect("read duplicate mount keys"), expected.as_bytes());
}

#[test]
fn write_codex_mcp_file_with_keys_errors_match_text_and_create_no_dir_or_file() {
    let dir = tempfile::tempdir().expect("tempdir");

    let missing_both = mcp_server_with_env("droppen-agents", vec![]);
    let missing_both_parent = dir.path().join("err-missing-both");
    let missing_both_file = missing_both_parent.join("codex.json");
    let err = mcp::write_codex_mcp_file_with_keys(&missing_both_file, Some(&missing_both), &[]).expect_err("missing url checked first");
    assert_eq!(err, format!("missing {AGENTS_URL_ENV}"));
    assert!(!missing_both_parent.exists());
    assert!(!missing_both_file.exists());

    let missing_url = mcp_server_with_env("droppen-agents", vec![(AGENTS_TOKEN_ENV, "test-agents-token")]);
    let missing_url_parent = dir.path().join("err-missing-url");
    let missing_url_file = missing_url_parent.join("codex.json");
    let err = mcp::write_codex_mcp_file_with_keys(&missing_url_file, Some(&missing_url), &[]).expect_err("missing url");
    assert_eq!(err, format!("missing {AGENTS_URL_ENV}"));
    assert!(!missing_url_parent.exists());
    assert!(!missing_url_file.exists());

    let missing_token = mcp_server_with_env("droppen-agents", vec![(AGENTS_URL_ENV, "http://127.0.0.1:4321")]);
    let missing_token_parent = dir.path().join("err-missing-token");
    let missing_token_file = missing_token_parent.join("codex.json");
    let err = mcp::write_codex_mcp_file_with_keys(&missing_token_file, Some(&missing_token), &[]).expect_err("missing token");
    assert_eq!(err, format!("missing {AGENTS_TOKEN_ENV}"));
    assert!(!missing_token_parent.exists());
    assert!(!missing_token_file.exists());

    let empty_parent = dir.path().join("err-empty");
    let empty_file = empty_parent.join("codex.json");
    let err = mcp::write_codex_mcp_file_with_keys(&empty_file, None, &[]).expect_err("empty inputs");
    assert_eq!(err, "no Codex MCP credentials to write");
    assert!(!empty_parent.exists());
    assert!(!empty_file.exists());

    let skipped_url = mcp_server_with_env("no-url", vec![(MCP_TOKEN_ENV, "test-token")]);
    let skipped_token = mcp_server_with_env("no-token", vec![(MCP_URL_ENV, "http://127.0.0.1:4321/x")]);
    let all_skipped_parent = dir.path().join("err-all-skipped");
    let all_skipped_file = all_skipped_parent.join("codex.json");
    let skipped_entries = vec![("no-url".to_string(), &skipped_url), ("no-token".to_string(), &skipped_token)];
    let err = mcp::write_codex_mcp_file_with_keys(&all_skipped_file, None, &skipped_entries).expect_err("all extra skipped");
    assert_eq!(err, "no Codex MCP credentials to write");
    assert!(!all_skipped_parent.exists());
    assert!(!all_skipped_file.exists());
}
