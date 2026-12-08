use super::*;
use serde_json::json;

fn proc(pid: u32, ppid: u32, pgid: u32, command: &str) -> ProcessInfo {
    ProcessInfo {
        pid,
        ppid,
        pgid,
        command: command.to_string(),
    }
}

#[test]
fn mcp_servers_and_their_subtrees_do_not_block_retirement() {
    let configured = vec![McpSpec {
        command: "/usr/local/bin/python3".into(),
        identifying_args: vec!["custom_tool_bridge.py".into()],
    }];
    let procs = vec![
        proc(100, 99, 100, "codex app-server"),
        proc(101, 100, 100, "/Applications/Droppen.app/Contents/MacOS/droppen-server mcp-agents"),
        proc(102, 100, 100, "tool-cli mcp"),
        proc(103, 100, 100, "npm exec chrome-devtools-mcp"),
        proc(104, 103, 100, "node /cache/chrome-devtools-mcp/index.js"),
        proc(105, 104, 100, "/Applications/Chromium --headless"),
        proc(106, 100, 100, "/usr/local/bin/python3 /opt/custom_tool_bridge.py"),
    ];
    assert!(!has_non_mcp_descendants_in(100, &procs, &configured));
}

#[test]
fn non_mcp_child_or_reparented_pgid_member_blocks_retirement() {
    let with_sleep = vec![
        proc(100, 99, 100, "codex app-server"),
        proc(101, 100, 100, "droppen-server mcp-agents"),
        proc(102, 100, 100, "sleep 60"),
    ];
    assert!(has_non_mcp_descendants_in(100, &with_sleep, &[]));

    let with_reparented = vec![
        proc(100, 99, 100, "acp-agent"),
        proc(101, 100, 100, "droppen-server mcp-agents"),
        proc(105, 1, 100, "tail -f /tmp/build.log"),
    ];
    assert!(has_non_mcp_descendants_in(100, &with_reparented, &[]));
}

#[tokio::test]
async fn process_list_failure_and_invalid_pid_fail_closed() {
    let failing = ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { None })));
    let empty = ProcessTableCache::with_lister(Arc::new(|| Box::pin(async { Some(Vec::new()) })));
    assert!(list_non_mcp_descendants(&failing, 12345, Vec::new(), &[]).await.is_err());
    assert!(list_non_mcp_descendants(&empty, 0, Vec::new(), &[]).await.is_err());
    assert!(list_non_mcp_descendants(&empty, 1, Vec::new(), &[]).await.is_err());
    assert!(has_non_mcp_descendants_in(0, &[], &[]));
    assert!(has_non_mcp_descendants_in(1, &[], &[]));
}

#[test]
fn codex_toml_mcp_specs_are_parsed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
model = "o3"

[mcp_servers.bridge]
command = "/opt/bin/python3"
args = ["/opt/custom_bridge.py", "--stdio"]
"#,
    )
    .expect("write");
    let specs = collect_mcp_specs_from_codex_toml(&path);
    assert_eq!(specs.len(), 1);
    assert!(is_mcp_process("/opt/bin/python3 /opt/custom_bridge.py --stdio", &specs));
    assert!(!is_mcp_process("/opt/bin/python3 /tmp/other.py", &specs));
}

#[test]
fn shebang_script_and_docker_specs_match_precisely() {
    let mut specs = Vec::new();
    collect_mcp_specs_from_json(
        &json!({
            "mcpServers": {
                "gh": {
                    "command": "docker",
                    "args": ["run", "-i", "--rm", "ghcr.io/example/gh-mcp-server"]
                },
                "py_script": {
                    "command": "/Users/ada/bin/server.py",
                    "args": ["--stdio"]
                }
            }
        }),
        &mut specs,
    );
    assert!(is_mcp_process("docker run -i --rm ghcr.io/example/gh-mcp-server", &specs));
    assert!(!is_mcp_process("docker run --rm postgres:16", &specs));
    assert!(is_mcp_process("python3 -u /Users/ada/bin/server.py --stdio", &specs));
    assert!(!is_mcp_process("python3 /tmp/user_job.py", &specs));
}

#[test]
fn child_label_strips_all_arguments_and_secrets() {
    let curl = child_label(
        1234,
        "/usr/bin/curl -H \"Authorization: Bearer ghp_secret123456\" https://alice:hunter2@db.example/api",
    );
    assert_eq!(curl, "pid 1234: curl");
    assert!(!curl.contains("ghp_secret123456"));
    assert!(!curl.contains("hunter2"));
    assert_eq!(child_label(42, "-bash -c 'export TOKEN=xyz'"), "pid 42: bash");
    assert_eq!(child_label(43, ""), "pid 43: unknown");
}

#[tokio::test]
async fn terminate_verified_children_checks_pgid_start_token_and_command() {
    let parent_pid = 1000;
    let targets = vec![
        ChildProcess {
            pid: 10_001,
            ppid: parent_pid,
            pgid: parent_pid,
            start_token: Some("tok-gone".into()),
            command: "echo done".into(),
        },
        ChildProcess {
            pid: 1001,
            ppid: parent_pid,
            pgid: parent_pid,
            start_token: Some("tok-1001".into()),
            command: "sleep 60".into(),
        },
        ChildProcess {
            pid: 1002,
            ppid: parent_pid,
            pgid: parent_pid,
            start_token: Some("tok-1002-old".into()),
            command: "npm run dev".into(),
        },
        ChildProcess {
            pid: 1003,
            ppid: parent_pid,
            pgid: parent_pid,
            start_token: Some("tok-1003".into()),
            command: "tail -f app.log".into(),
        },
        ChildProcess {
            pid: 1004,
            ppid: parent_pid,
            pgid: 1004,
            start_token: Some("tok-1004".into()),
            command: "nohup server".into(),
        },
        ChildProcess {
            pid: 1005,
            ppid: parent_pid,
            pgid: parent_pid,
            start_token: Some("tok-1005".into()),
            command: "stubborn-worker --token=secret".into(),
        },
        ChildProcess {
            pid: 1006,
            ppid: parent_pid,
            pgid: parent_pid,
            start_token: Some("tok-1006".into()),
            command: "mystery-job".into(),
        },
        ChildProcess {
            pid: 1007,
            ppid: parent_pid,
            pgid: parent_pid,
            start_token: Some("tok-1007".into()),
            command: "node dev-server.js".into(),
        },
    ];

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_for_lister = calls.clone();
    let cache = ProcessTableCache::with_lister_and_tokens(
        Arc::new(move || {
            let n = calls_for_lister.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                let mut list = vec![
                    proc(1002, 1, parent_pid, "npm run dev"),
                    proc(1003, 1, parent_pid, "unrelated-daemon"),
                    proc(1004, 1, 1004, "nohup server"),
                    proc(1005, 1, parent_pid, "stubborn-worker --token=secret"),
                    proc(1006, 1, parent_pid, "mystery-job"),
                    proc(
                        1007,
                        1,
                        if n == 0 { parent_pid } else { 1007 },
                        if n == 0 { "node dev-server.js" } else { "node shutting-down" },
                    ),
                ];
                if n == 0 {
                    list.push(proc(1001, 1, parent_pid, "sleep 60"));
                }
                Some(list)
            })
        }),
        Arc::new(|pid| match pid {
            1001 => Some("tok-1001".into()),
            1002 => Some("tok-1002-REUSED".into()),
            1003 => Some("tok-1003".into()),
            1004 => Some("tok-1004".into()),
            1005 => Some("tok-1005".into()),
            1006 => None,
            1007 => Some("tok-1007".into()),
            _ => None,
        }),
    );

    let mut signalled = Vec::new();
    let outcome = terminate_verified_children(
        &cache,
        parent_pid,
        &targets,
        Duration::from_millis(120),
        |pid| signalled.push(pid),
    )
    .await;

    assert_eq!(signalled, vec![1001, 1005, 1007]);
    assert_eq!(outcome.terminated, vec!["pid 10001: echo", "pid 1001: sleep"]);
    assert_eq!(
        outcome.surviving,
        vec![
            "pid 1002: npm",
            "pid 1003: tail",
            "pid 1004: nohup",
            "pid 1006: mystery-job",
            "pid 1005: stubborn-worker",
            "pid 1007: node",
        ]
    );
    for entry in outcome.terminated.iter().chain(outcome.surviving.iter()) {
        assert!(!entry.contains("secret"));
        assert!(!entry.contains("--token"));
    }
}

#[test]
fn codex_toml_parser_handles_multiline_args_single_quotes_dotted_keys_and_inline_tables() {
    let raw = r#"
[mcp_servers.alpha]
command = 'npx'
args = [
  "-y",
  "chrome-devtools-mcp@latest",
]

[mcp_servers."org.custom.bridge"]
command = "/usr/local/bin/node"
args = ["/opt/tools/bridge.mjs", "--stdio"]

[mcp_servers]
inline_srv = { command = "uv", args = ["run", "custom-tool"] }
"#;
    let specs = collect_mcp_specs_from_codex_toml_str(raw);
    assert_eq!(specs.len(), 3, "parsed specs: {specs:?}");
    assert!(is_mcp_process("npx -y chrome-devtools-mcp@latest", &specs));
    assert!(is_mcp_process("npx chrome-devtools-mcp@latest", &[]));
    assert!(is_mcp_process("node /opt/tools/bridge.mjs --stdio", &specs));
    assert!(is_mcp_process("uv run custom-tool", &specs));
    assert!(!is_mcp_process("node /tmp/user-dev-server.js", &specs));
}

#[test]
fn unrelated_processes_in_other_groups_are_ignored() {
    let procs = vec![
        proc(100, 1, 100, "claude"),
        proc(200, 1, 200, "sleep 300"),
        proc(201, 200, 200, "python3 worker.py"),
    ];
    assert!(non_mcp_descendants_in(100, &procs, &[]).is_empty());
}

#[test]
fn shell_c_background_commands_are_not_falsely_matched_by_non_shell_specs_or_mcp_keywords() {
    let specs = vec![
        McpSpec::from_command_and_args("docker", &["run".into(), "-i".into(), "ghcr.io/org/tool".into()]),
        McpSpec::from_command_and_args("uv", &["run".into(), "my-mcp".into()]),
        McpSpec::from_command_and_args("/bin/sh", &["-c".into(), "/opt/my-mcp.sh".into()]),
    ];
    // L2 regressions restored from PR #773:
    assert!(!is_mcp_process("/bin/zsh -c \"docker run -i ghcr.io/org/tool\"", &specs));
    assert!(!is_mcp_process("curl https://example.test/uv/run/my-mcp", &specs));
    assert!(!is_mcp_process("/bin/sh -c \"sleep 60\"", &specs));
    assert!(!is_mcp_process("/bin/sh -c \"echo mcp-server && sleep 60\"", &specs));
    // Explicit shell MCP server still matches:
    assert!(is_mcp_process("/bin/sh -c /opt/my-mcp.sh", &specs));
    // Shebang / interpreter bridge script matches its spec:
    let bridge_specs = vec![McpSpec::from_command_and_args("/opt/tools/bridge.mjs", &[])];
    assert!(is_mcp_process("node /opt/tools/bridge.mjs", &bridge_specs));
}

#[test]
fn startup_children_matches_only_pre_first_turn_processes_by_pid_and_token() {
    let s1 = ChildProcess {
        pid: 501,
        ppid: 500,
        pgid: 500,
        start_token: Some("tok-501".into()),
        command: "npm exec custom-mcp".into(),
    };
    let late_grandchild = ChildProcess {
        pid: 511,
        ppid: 501,
        pgid: 500,
        start_token: Some("tok-511".into()),
        command: "node /opt/custom-mcp.js".into(),
    };
    let turn_child = ChildProcess {
        pid: 502,
        ppid: 500,
        pgid: 500,
        start_token: Some("tok-502".into()),
        command: "python3 train.py".into(),
    };
    let reused_pid = ChildProcess {
        pid: 501,
        ppid: 500,
        pgid: 500,
        start_token: Some("tok-501-reused".into()),
        command: "sleep 300".into(),
    };
    let missing_token = ChildProcess {
        pid: 501,
        ppid: 500,
        pgid: 500,
        start_token: None,
        command: "node /opt/custom-mcp.js".into(),
    };
    let snapshot = StartupChildren::from_processes(&[s1.clone()]);
    assert!(snapshot.all_are_startup(&[s1.clone()]), "exact startup child matches");
    assert!(
        snapshot.all_are_startup(&[s1.clone(), late_grandchild.clone()]),
        "R3-C: late-spawned descendant of verified startup child counts as startup-era"
    );
    assert!(
        !snapshot.all_are_startup(&[reused_pid.clone(), late_grandchild]),
        "R3-C: descendant of reused PID must NOT count as startup-era"
    );
    assert!(!snapshot.all_are_startup(&[]), "empty list does not trigger ceiling");
    assert!(
        !snapshot.all_are_startup(&[s1.clone(), turn_child.clone()]),
        "presence of any turn-spawned child prevents ceiling"
    );
    assert!(!snapshot.all_are_startup(&[turn_child]), "turn-spawned child alone never triggers");
    assert!(!snapshot.all_are_startup(&[reused_pid]), "PID reuse with different token never matches");
    assert!(!snapshot.all_are_startup(&[missing_token]), "missing start_token fails closed");
    assert_eq!(
        format_child_ceiling_notice(Duration::from_secs(1800), "pid 501: node"),
        "Stopped idle agent after waiting 30 minutes for startup child processes (pid 501: node)."
    );
}
