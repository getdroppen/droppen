use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;

use droppen_instance::paths::{ClaudeRoot, Paths};

use super::classify::{classify_entry, contains_env_template, encode_env_block, suggest_id, EntryDisposition};
use super::scan::ScannedSources;
use super::*;
use crate::mcp::routes::{import_mcp_servers, list_mcp_import_candidates, McpCaller, McpState};
use crate::mcp::store::{parse_env, McpServerStore, McpTransport};

fn write_json(path: &Path, value: &serde_json::Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    let encoded = serde_json::to_string_pretty(value).expect("encode json");
    std::fs::write(path, encoded).expect("write json");
}

#[tokio::test]
async fn dual_source_scan_local_first_dedupes_inodes_and_ignores_projects_and_mcp_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::for_instance(dir.path().to_path_buf(), "import-test"));

    let local_file = paths.home.join(".claude.json");
    let managed_file = paths.claude_root(ClaudeRoot::Managed).join(".claude.json");

    // Decoy files that MUST NEVER be read.
    write_json(
        &paths.home.join(".claude").join(".claude.json"),
        &json!({ "mcpServers": { "decoy-dot-claude": { "type": "http", "url": "https://decoy.example.test/mcp" } } }),
    );
    write_json(
        &paths.home.join(".mcp.json"),
        &json!({ "mcpServers": { "decoy-dot-mcp": { "type": "http", "url": "https://decoy.example.test/mcp" } } }),
    );

    write_json(
        &local_file,
        &json!({
            "oauthAccount": { "emailAddress": "synthetic@example.test", "accessToken": "oauth-secret-zzzzzzzz" },
            "projects": {
                "/tmp/repo": {
                    "mcpServers": {
                        "project-only": { "type": "http", "url": "https://project.example.test/mcp" }
                    }
                }
            },
            "mcpServers": {
                "Shared_Server": {
                    "type": "http",
                    "url": "https://mcp.example.test/v1?api_key=local-qry-aaaaaaaa",
                    "headers": { "Authorization": "Bearer local-hdr-bbbbbbbb" }
                },
                "local-only": {
                    "command": "/usr/local/bin/example-mcp",
                    "args": ["--token", "local-arg-cccccccc"],
                    "env": { "API_TOKEN": "local-env-dddddddd" }
                }
            }
        }),
    );

    write_json(
        &managed_file,
        &json!({
            "mcpServers": {
                "shared-server": {
                    "type": "http",
                    "url": "http://remote.example.test/mcp"
                },
                "managed-disabled": {
                    "type": "http",
                    "url": "https://managed.example.test/mcp",
                    "disabled": true
                }
            }
        }),
    );

    let resp = discover_candidates(paths.clone()).await;
    assert_eq!(resp.sources.len(), 2);
    assert_eq!(resp.sources[0].source, ClaudeRoot::Local);
    assert_eq!(resp.sources[0].status, McpImportSourceStatus::Ok);
    assert_eq!(resp.sources[0].server_count, 2);
    assert_eq!(resp.sources[1].source, ClaudeRoot::Managed);
    assert_eq!(resp.sources[1].status, McpImportSourceStatus::Ok);
    assert_eq!(resp.sources[1].server_count, 2);

    let ids: Vec<(ClaudeRoot, &str)> = resp.candidates.iter().map(|c| (c.source, c.suggested_id.as_str())).collect();
    assert_eq!(
        ids,
        vec![
            (ClaudeRoot::Local, "shared-server"),
            (ClaudeRoot::Local, "local-only"),
            (ClaudeRoot::Managed, "shared-server"),
            (ClaudeRoot::Managed, "managed-disabled"),
        ],
        "local must come first, and projects.*/.mcp.json/~/.claude/.claude.json must be ignored"
    );

    let local_shared = &resp.candidates[0];
    assert!(local_shared.duplicate_in_other_source);
    assert!(local_shared.warnings.contains(&McpImportWarning::DuplicateSource));
    assert_eq!(local_shared.url.as_deref(), Some("https://mcp.example.test/v1?api_key=[redacted]"));
    assert_eq!(local_shared.header_names, vec!["Authorization"]);
    assert!(local_shared.suggested_enabled);

    let local_stdio = &resp.candidates[1];
    assert_eq!(local_stdio.transport.0, Some(McpTransport::Stdio));
    assert_eq!(local_stdio.args_count.0, Some(2));
    assert_eq!(local_stdio.env_names, vec!["API_TOKEN"]);
    assert!(local_stdio.warnings.contains(&McpImportWarning::StdioExec));

    let managed_shared = &resp.candidates[2];
    assert!(managed_shared.duplicate_in_other_source);
    assert!(managed_shared.warnings.contains(&McpImportWarning::CleartextHttp));
    assert!(managed_shared.warnings.contains(&McpImportWarning::DuplicateSource));

    let managed_disabled = &resp.candidates[3];
    assert!(!managed_disabled.suggested_enabled);

    // Zero secrets and zero filesystem paths in serialized response.
    let wire = serde_json::to_string(&resp).expect("serialize");
    for forbidden in [
        "oauth-secret-zzzzzzzz",
        "local-qry-aaaaaaaa",
        "local-hdr-bbbbbbbb",
        "local-arg-cccccccc",
        "local-env-dddddddd",
        "--token",
        dir.path().to_str().expect("utf8 path"),
    ] {
        assert!(!wire.contains(forbidden), "discovery response leaked {forbidden:?}: {wire}");
    }

    // Same-inode deduplication: hard-link managed file to local file -> managed produces 0 duplicate candidates.
    #[cfg(unix)]
    {
        std::fs::remove_file(&managed_file).expect("remove managed");
        std::fs::hard_link(&local_file, &managed_file).expect("hardlink");
        let deduped = discover_candidates(paths).await;
        assert_eq!(deduped.sources[0].server_count, 2);
        assert_eq!(deduped.sources[1].status, McpImportSourceStatus::Ok);
        assert_eq!(deduped.sources[1].server_count, 0);
        assert!(deduped.candidates.iter().all(|c| !c.duplicate_in_other_source));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn hardened_file_io_refuses_symlinks_directories_oversized_and_malformed_json_without_leaks() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::for_instance(dir.path().to_path_buf(), "hardened"));
    let local_file = paths.home.join(".claude.json");
    let managed_file = paths.claude_root(ClaudeRoot::Managed).join(".claude.json");
    std::fs::create_dir_all(managed_file.parent().expect("parent")).expect("mkdir");

    // 1. Symlink at local `.claude.json` -> symlink_refused; missing managed -> missing.
    let target = dir.path().join("real-target.json");
    write_json(
        &target,
        &json!({ "mcpServers": { "a": { "type": "http", "url": "https://a.example.test/mcp" } } }),
    );
    symlink(&target, &local_file).expect("symlink");
    let resp = discover_candidates(paths.clone()).await;
    assert_eq!(resp.sources[0].status, McpImportSourceStatus::SymlinkRefused);
    assert_eq!(resp.sources[1].status, McpImportSourceStatus::Missing);
    assert!(resp.candidates.is_empty());

    // 2. Directory at local `.claude.json` -> unreadable; non-UTF-8 at managed -> invalid.
    std::fs::remove_file(&local_file).expect("rm symlink");
    std::fs::create_dir(&local_file).expect("mkdir .claude.json");
    std::fs::write(&managed_file, [0xff, 0xfe, 0x00, 0x80]).expect("write invalid utf8");
    let resp = discover_candidates(paths.clone()).await;
    assert_eq!(resp.sources[0].status, McpImportSourceStatus::Unreadable);
    assert_eq!(resp.sources[1].status, McpImportSourceStatus::Invalid);

    // 3. Oversized (> 8 MiB) at local -> too_large; malformed JSON with secret at managed -> invalid with zero leak.
    std::fs::remove_dir(&local_file).expect("rmdir");
    let big = std::fs::File::create(&local_file).expect("create sparse");
    big.set_len(MAX_IMPORT_FILE_BYTES + 1).expect("set_len");
    drop(big);
    let secret = "malformed-secret-99999999";
    std::fs::write(&managed_file, format!(r#"{{"mcpServers": {{"broken": "{secret}"#,)).expect("write malformed");

    let resp = discover_candidates(paths).await;
    assert_eq!(resp.sources[0].status, McpImportSourceStatus::TooLarge);
    assert_eq!(resp.sources[1].status, McpImportSourceStatus::Invalid);
    let wire = serde_json::to_string(&resp).expect("serialize");
    assert!(!wire.contains(secret), "malformed JSON error leaked secret: {wire}");
}

#[test]
fn loop_prevention_and_incompatibility_matrix() {
    // Hard-skipped built-ins & self-loops.
    let current_exe = std::env::current_exe().expect("current_exe").display().to_string();
    let hard_skipped = [
        ("droppen-agents", json!({ "type": "http", "url": "https://a.example.test/mcp" })),
        ("droppen_agents", json!({ "type": "http", "url": "https://a.example.test/mcp" })),
        ("Droppen Agents", json!({ "type": "http", "url": "https://a.example.test/mcp" })),
        (
            "bridge-self",
            json!({ "command": "/usr/local/bin/droppen", "args": ["mcp-bridge", "--id", "x"] }),
        ),
        ("agents-self", json!({ "command": "droppen-server", "args": ["mcp-agents"] })),
        ("legacy-self", json!({ "command": "remote-hand", "args": ["mcp-bridge"] })),
        ("exe-self", json!({ "command": current_exe, "args": ["mcp-bridge"] })),
        ("loop-v4", json!({ "type": "http", "url": "http://127.0.0.1:8700/api/mcp-proxy/example" })),
        (
            "loop-host",
            json!({ "type": "http", "url": "http://localhost:8700/api/mcp-proxy/example" }),
        ),
        ("loop-v6", json!({ "type": "http", "url": "http://[::1]:8700/api/mcp-proxy/example" })),
    ];
    for (name, val) in hard_skipped {
        assert!(
            matches!(classify_entry(name, &val), EntryDisposition::HardSkipped),
            "{name} must be hard-skipped"
        );
    }

    // Unsupported matrix.
    let long_name = "a".repeat(MAX_IMPORT_RAW_NAME + 1);
    let too_many_args: Vec<String> = (0..65).map(|i| format!("arg{i}")).collect();
    let mut too_many_headers = serde_json::Map::new();
    for i in 0..33 {
        too_many_headers.insert(format!("X-H-{i}"), json!("v"));
    }
    let mut too_many_env = serde_json::Map::new();
    for i in 0..65 {
        too_many_env.insert(format!("K_{i}"), json!("v"));
    }

    let cases: Vec<(&str, serde_json::Value, McpImportUnsupportedReason)> = vec![
        (
            "sse-srv",
            json!({ "type": "sse", "url": "https://a.example.test/sse" }),
            McpImportUnsupportedReason::UnsupportedTransport,
        ),
        ("sdk-srv", json!({ "type": "sdk" }), McpImportUnsupportedReason::UnsupportedTransport),
        (
            "proxy-srv",
            json!({ "type": "claudeai-proxy", "url": "https://a.example.test" }),
            McpImportUnsupportedReason::UnsupportedTransport,
        ),
        (
            "tpl-url",
            json!({ "type": "http", "url": "https://a.example.test/${TOKEN}" }),
            McpImportUnsupportedReason::EnvTemplateUnsupported,
        ),
        (
            "tpl-hdr",
            json!({ "type": "http", "url": "https://a.example.test/mcp", "headers": { "Authorization": "Bearer ${API_KEY:-fallback}" } }),
            McpImportUnsupportedReason::EnvTemplateUnsupported,
        ),
        (
            "tpl-env",
            json!({ "command": "node", "env": { "KEY": "${SECRET_KEY}" } }),
            McpImportUnsupportedReason::EnvTemplateUnsupported,
        ),
        (
            "oauth-srv",
            json!({ "type": "http", "url": "https://a.example.test/mcp", "oauth": { "clientId": "abc" } }),
            McpImportUnsupportedReason::OauthUnsupported,
        ),
        (
            "cwd-srv",
            json!({ "command": "node", "cwd": "/tmp" }),
            McpImportUnsupportedReason::UnsupportedField,
        ),
        (
            "denied-hdr",
            json!({ "type": "http", "url": "https://a.example.test/mcp", "headers": { "X-Rh-Agent": "secret" } }),
            McpImportUnsupportedReason::DeniedHeader,
        ),
        (
            "denied-env",
            json!({ "command": "node", "env": { "PATH": "/tmp" } }),
            McpImportUnsupportedReason::DeniedEnvKey,
        ),
        (
            "denied-mcp-env",
            json!({ "command": "node", "env": { "DROPPEN_MCP_TOKEN": "tok" } }),
            McpImportUnsupportedReason::DeniedEnvKey,
        ),
        (
            "userinfo-url",
            json!({ "type": "http", "url": "https://user:pass-secret-1234@a.example.test/mcp" }),
            McpImportUnsupportedReason::InvalidUrl,
        ),
        (
            "bad-scheme",
            json!({ "type": "http", "url": "file:///etc/passwd" }),
            McpImportUnsupportedReason::InvalidUrl,
        ),
        ("rel-cmd", json!({ "command": "./bin/mcp" }), McpImportUnsupportedReason::InvalidCommand),
        (
            "many-hdrs",
            json!({ "type": "http", "url": "https://a.example.test/mcp", "headers": too_many_headers }),
            McpImportUnsupportedReason::InvalidHeaders,
        ),
        (
            "many-args",
            json!({ "command": "node", "args": too_many_args }),
            McpImportUnsupportedReason::InvalidArgs,
        ),
        (
            "many-env",
            json!({ "command": "node", "env": too_many_env }),
            McpImportUnsupportedReason::InvalidEnv,
        ),
        (
            "multiline-env",
            json!({ "command": "node", "env": { "CERT": "line1\nline2" } }),
            McpImportUnsupportedReason::InvalidEnv,
        ),
        (
            "mixed-fields",
            json!({ "type": "http", "url": "https://a.example.test/mcp", "command": "node" }),
            McpImportUnsupportedReason::InvalidConfig,
        ),
        (
            long_name.as_str(),
            json!({ "type": "http", "url": "https://a.example.test/mcp" }),
            McpImportUnsupportedReason::InvalidName,
        ),
        (
            "bad\nname",
            json!({ "type": "http", "url": "https://a.example.test/mcp" }),
            McpImportUnsupportedReason::InvalidName,
        ),
    ];

    for (name, val, expected) in cases {
        match classify_entry(name, &val) {
            EntryDisposition::Candidate(cand) => {
                assert_eq!(cand.unsupported_reason, Some(expected), "entry {name}");
                assert!(cand.raw.is_none(), "unsupported entry {name} must not produce RawServer");
                if name == "userinfo-url" || name == "bad-scheme" {
                    assert!(cand.masked_url.is_none(), "{name} must omit url when validate_url fails");
                }
            }
            other => panic!("expected unsupported candidate for {name}, got {other:?}"),
        }
    }

    assert!(contains_env_template("${API_KEY}"));
    assert!(contains_env_template("Bearer ${API_KEY:-default}"));
    assert!(!contains_env_template("plain$password"));
    assert_eq!(suggest_id("My_MCP.Server v2"), "my-mcp-server-v2");
}

#[test]
fn env_block_encoding_round_trips_quoted_and_padded_values_losslessly() {
    let cases = vec![
        ("PLAIN".to_string(), "value123".to_string()),
        ("EMPTY".to_string(), String::new()),
        ("DOUBLE_QUOTED".to_string(), "\"quoted-secret\"".to_string()),
        ("SINGLE_QUOTED".to_string(), "'single-secret'".to_string()),
        ("ONLY_DOUBLE".to_string(), "\"\"".to_string()),
        ("ONLY_SINGLE".to_string(), "''".to_string()),
        ("PADDED".to_string(), "  leading and trailing  ".to_string()),
        ("PADDED_QUOTED".to_string(), " \"quoted with spaces\" ".to_string()),
        ("HASH_VAL".to_string(), "#not-a-comment".to_string()),
        ("EXPORT_VAL".to_string(), "export FOO=bar".to_string()),
        ("BACKSLASH".to_string(), "a\\nb\\tc".to_string()),
        ("EQUALS".to_string(), "a=b=c==".to_string()),
    ];
    let block = encode_env_block(&cases).expect("encode lossless env block");
    let parsed = parse_env(&block).expect("parse_env");
    let round_tripped: Vec<(String, String)> = parsed.into_iter().map(|v| (v.key, v.value)).collect();
    assert_eq!(round_tripped, cases);
}

#[tokio::test]
async fn raw_server_debug_never_exposes_secrets_or_args() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::for_instance(dir.path().to_path_buf(), "debug-test"));
    let http_secret = "debug-http-aaaaaaaa";
    let query_secret = "debug-qry-bbbbbbbb";
    let arg_secret = "debug-arg-cccccccc";
    let env_secret = "debug-env-dddddddd";
    write_json(
        &paths.home.join(".claude.json"),
        &json!({
            "mcpServers": {
                "http-srv": {
                    "type": "http",
                    "url": format!("https://mcp.example.test/mcp?token={query_secret}"),
                    "headers": { "Authorization": format!("Bearer {http_secret}") }
                },
                "stdio-srv": {
                    "command": "/usr/local/bin/example",
                    "args": ["--secret", arg_secret],
                    "env": { "SECRET": env_secret }
                }
            }
        }),
    );
    let scanned = ScannedSources::load(paths).await;
    let dbg_http = format!("{:?}", scanned.find_entry(ClaudeRoot::Local, "http-srv"));
    let dbg_stdio = format!("{:?}", scanned.find_entry(ClaudeRoot::Local, "stdio-srv"));
    let combined = format!("{scanned:?} {dbg_http} {dbg_stdio}");
    for secret in [http_secret, query_secret, arg_secret, env_secret] {
        assert!(!combined.contains(secret), "Debug leaked {secret}: {combined}");
    }
    let existing = HashSet::new();
    let resp = scanned.candidates_response(&existing);
    assert_eq!(resp.candidates.len(), 2);
}

#[tokio::test]
async fn import_handles_conflicts_rename_overwrite_quoted_env_and_batch_validation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (paths, drive) = crate::fake::drive(dir.path());
    let state = McpState { drive: drive.clone() };
    let primary = McpCaller::primary();

    write_json(
        &paths.home.join(".claude.json"),
        &json!({
            "mcpServers": {
                "Quoted_Stdio": {
                    "command": "/bin/echo",
                    "args": ["--token", "import-arg-secret-1111"],
                    "env": {
                        "DQUOTED": "\"secret-in-double-quotes\"",
                        "SQUOTED": "'secret-in-single-quotes'",
                        "PADDED": "  padded-secret  "
                    }
                },
                "droppen-agents": {
                    "type": "http",
                    "url": "https://a.example.test/mcp"
                },
                "self-loop": {
                    "type": "http",
                    "url": "http://127.0.0.1:8700/api/mcp-proxy/other"
                },
                "sse-only": {
                    "type": "sse",
                    "url": "https://a.example.test/sse"
                }
            }
        }),
    );

    // 1. Direct POST for empty batch, duplicate target id, reserved name, or loopback proxy -> 400.
    for bad_req in [
        McpImportRequest {
            items: vec![],
            run_check: Some(false).into(),
        },
        McpImportRequest {
            items: vec![
                McpImportItemRequest {
                    source: ClaudeRoot::Local,
                    raw_name: "Quoted_Stdio".into(),
                    id: Some("same-id".into()).into(),
                    name: None.into(),
                    enabled: None.into(),
                    agents: None.into(),
                    overwrite: false,
                },
                McpImportItemRequest {
                    source: ClaudeRoot::Local,
                    raw_name: "sse-only".into(),
                    id: Some("same-id".into()).into(),
                    name: None.into(),
                    enabled: None.into(),
                    agents: None.into(),
                    overwrite: false,
                },
            ],
            run_check: Some(false).into(),
        },
        McpImportRequest {
            items: vec![McpImportItemRequest {
                source: ClaudeRoot::Local,
                raw_name: "droppen-agents".into(),
                id: None.into(),
                name: None.into(),
                enabled: None.into(),
                agents: None.into(),
                overwrite: false,
            }],
            run_check: Some(false).into(),
        },
        McpImportRequest {
            items: vec![McpImportItemRequest {
                source: ClaudeRoot::Local,
                raw_name: "self-loop".into(),
                id: None.into(),
                name: None.into(),
                enabled: None.into(),
                agents: None.into(),
                overwrite: false,
            }],
            run_check: Some(false).into(),
        },
    ] {
        let err = import_mcp_servers(gotcha::State(state.clone()), primary.clone(), droppen_http::extract::ApiJson(bad_req))
            .await
            .expect_err("invalid batch must return 400");
        assert_eq!(err.status(), gotcha::axum::http::StatusCode::BAD_REQUEST);
    }

    // 2. Import Quoted_Stdio + sse-only (partial success, runCheck=false).
    let res = import_mcp_servers(
        gotcha::State(state.clone()),
        primary.clone(),
        droppen_http::extract::ApiJson(McpImportRequest {
            items: vec![
                McpImportItemRequest {
                    source: ClaudeRoot::Local,
                    raw_name: "Quoted_Stdio".into(),
                    id: None.into(),
                    name: None.into(),
                    enabled: None.into(),
                    agents: Some(vec!["agy".into()]).into(),
                    overwrite: false,
                },
                McpImportItemRequest {
                    source: ClaudeRoot::Local,
                    raw_name: "sse-only".into(),
                    id: None.into(),
                    name: None.into(),
                    enabled: None.into(),
                    agents: None.into(),
                    overwrite: false,
                },
            ],
            run_check: Some(false).into(),
        }),
    )
    .await
    .expect("import ok")
    .0;

    assert_eq!(res.results.len(), 2);
    assert_eq!(res.results[0].status, McpImportItemStatus::Imported);
    assert_eq!(res.results[0].id, "quoted-stdio");
    assert_eq!(res.results[1].status, McpImportItemStatus::Failed);
    assert_eq!(res.results[1].reason.as_deref(), Some("unsupported_transport"));

    // Verify lossless quoted env values persisted in SQLite.
    let saved = McpServerStore::of(&paths).get("quoted-stdio").expect("persisted");
    let env_pairs: Vec<(&str, &str)> = saved.env.iter().map(|v| (v.key.as_str(), v.value.as_str())).collect();
    assert_eq!(
        env_pairs,
        vec![
            ("DQUOTED", "\"secret-in-double-quotes\""),
            ("SQUOTED", "'secret-in-single-quotes'"),
            ("PADDED", "  padded-secret  "),
        ]
    );
    assert_eq!(saved.agents, vec!["agy"]);

    // 3. Discovery now marks alreadyExists: true.
    let candidates = list_mcp_import_candidates(gotcha::State(state.clone()), primary.clone())
        .await
        .expect("list candidates")
        .0;
    let quoted_cand = candidates
        .candidates
        .iter()
        .find(|c| c.suggested_id == "quoted-stdio")
        .expect("quoted-stdio candidate");
    assert!(quoted_cand.already_exists);

    // 4. Re-import without overwrite -> skipped (already_exists); with custom id -> imported; with overwrite=true -> imported.
    let res2 = import_mcp_servers(
        gotcha::State(state.clone()),
        primary.clone(),
        droppen_http::extract::ApiJson(McpImportRequest {
            items: vec![
                McpImportItemRequest {
                    source: ClaudeRoot::Local,
                    raw_name: "Quoted_Stdio".into(),
                    id: None.into(),
                    name: None.into(),
                    enabled: None.into(),
                    agents: None.into(),
                    overwrite: false,
                },
                McpImportItemRequest {
                    source: ClaudeRoot::Local,
                    raw_name: "Quoted_Stdio".into(),
                    id: Some("quoted-renamed".into()).into(),
                    name: Some("Renamed Stdio".into()).into(),
                    enabled: Some(false).into(),
                    agents: None.into(),
                    overwrite: false,
                },
            ],
            run_check: Some(false).into(),
        }),
    )
    .await
    .expect("second import")
    .0;
    assert_eq!(res2.results[0].status, McpImportItemStatus::Skipped);
    assert_eq!(res2.results[0].reason.as_deref(), Some("already_exists"));
    assert_eq!(res2.results[1].status, McpImportItemStatus::Imported);
    assert_eq!(res2.results[1].id, "quoted-renamed");
    assert!(!McpServerStore::of(&paths).get("quoted-renamed").expect("renamed").enabled);

    let res3 = import_mcp_servers(
        gotcha::State(state),
        primary,
        droppen_http::extract::ApiJson(McpImportRequest {
            items: vec![McpImportItemRequest {
                source: ClaudeRoot::Local,
                raw_name: "Quoted_Stdio".into(),
                id: None.into(),
                name: Some("Overwritten".into()).into(),
                enabled: Some(false).into(),
                agents: None.into(),
                overwrite: true,
            }],
            run_check: Some(false).into(),
        }),
    )
    .await
    .expect("overwrite import")
    .0;
    assert_eq!(res3.results[0].status, McpImportItemStatus::Imported);
    let updated = McpServerStore::of(&paths).get("quoted-stdio").expect("updated");
    assert_eq!(updated.name, "Overwritten");
    assert!(!updated.enabled);
}
