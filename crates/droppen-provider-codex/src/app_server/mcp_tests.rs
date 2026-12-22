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
