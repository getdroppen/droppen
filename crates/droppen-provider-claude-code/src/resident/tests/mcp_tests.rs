//! Unit and driver tests for Claude Code extra MCP server mounting,
//! `renew_extra_mcp`, lease tracking, and restart lease rehydration.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;

struct TrackedLease {
    alive: Arc<AtomicBool>,
    expired: Arc<AtomicBool>,
}

impl Drop for TrackedLease {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
    }
}

impl droppen_provider::McpLease for TrackedLease {
    fn expired(&self) -> bool {
        self.expired.load(Ordering::SeqCst)
    }
}

struct ExtraMcpDecoration {
    extra_calls: AtomicUsize,
    leases: Mutex<Vec<Arc<AtomicBool>>>,
    rehydrated_tokens: Mutex<Vec<Vec<String>>>,
    refuse_rehydrate: AtomicBool,
}

impl ExtraMcpDecoration {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            extra_calls: AtomicUsize::new(0),
            leases: Mutex::new(Vec::new()),
            rehydrated_tokens: Mutex::new(Vec::new()),
            refuse_rehydrate: AtomicBool::new(false),
        })
    }

    fn live_leases(&self) -> usize {
        self.leases.lock().unwrap().iter().filter(|flag| flag.load(Ordering::SeqCst)).count()
    }
}

impl droppen_provider::SpawnDecoration for ExtraMcpDecoration {
    fn decorate<'a>(&'a self, _source: Source, _id: &'a str, _env: &'a mut droppen_base::process_env::Env) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn mcp_servers<'a>(&'a self, _source: Source, id: &'a str) -> BoxFuture<'a, Vec<droppen_provider::StdioMcpServer>> {
        let id = id.to_string();
        Box::pin(async move {
            vec![droppen_provider::StdioMcpServer {
                name: "droppen-agents".to_string(),
                command: PathBuf::from("/usr/local/bin/droppen"),
                args: vec!["mcp-agents".to_string()],
                env: vec![
                    (droppen_base::process_env::AGENTS_URL_ENV.to_string(), "http://127.0.0.1:4321".to_string()),
                    (droppen_base::process_env::AGENTS_TOKEN_ENV.to_string(), format!("rha1.claude-{id}")),
                ],
            }]
        })
    }

    fn extra_mcp_servers<'a>(&'a self, source: Source, id: &'a str, agent: &'a str) -> BoxFuture<'a, droppen_provider::ExtraMcp> {
        assert_eq!(source, Source::Claude);
        assert_eq!(agent, "claude");
        let n = self.extra_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let alive = Arc::new(AtomicBool::new(true));
        self.leases.lock().unwrap().push(alive.clone());
        let lease: Arc<dyn droppen_provider::McpLease> = Arc::new(TrackedLease {
            alive,
            expired: Arc::new(AtomicBool::new(false)),
        });
        let id = id.to_string();
        Box::pin(async move {
            droppen_provider::ExtraMcp {
                servers: vec![droppen_provider::StdioMcpServer {
                    name: "example-extra".to_string(),
                    command: PathBuf::from("/usr/local/bin/droppen"),
                    args: vec!["mcp-bridge".to_string()],
                    env: vec![
                        (
                            droppen_base::process_env::MCP_URL_ENV.to_string(),
                            "http://127.0.0.1:4321/api/mcp-proxy/example-extra".to_string(),
                        ),
                        (droppen_base::process_env::MCP_TOKEN_ENV.to_string(), format!("rhm1.claude-{id}-{n}")),
                    ],
                }],
                lease: Some(lease),
            }
        })
    }

    fn rehydrate_mcp_lease(&self, source: Source, _id: &str, agent: &str, tokens: &[String]) -> Option<Arc<dyn droppen_provider::McpLease>> {
        assert_eq!(source, Source::Claude);
        assert_eq!(agent, "claude");
        self.rehydrated_tokens.lock().unwrap().push(tokens.to_vec());
        if self.refuse_rehydrate.load(Ordering::SeqCst) {
            return None;
        }
        let alive = Arc::new(AtomicBool::new(true));
        self.leases.lock().unwrap().push(alive.clone());
        Some(Arc::new(TrackedLease {
            alive,
            expired: Arc::new(AtomicBool::new(false)),
        }))
    }
}

#[tokio::test]
async fn claude_prepare_mcp_merges_extra_servers_at_0600_skips_chat_and_rehydrates() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), droppen_instance::instance::DEFAULT_INSTANCE).expect("instance");
    dirs.create().expect("dirs");
    let deco = ExtraMcpDecoration::new();
    let host = droppen_provider::testing::host(
        paths.clone(),
        &dirs,
        Arc::new(droppen_accounts::store::AccountsStore::new(paths.clone(), logins())),
        Arc::new(droppen_accounts::quota::QuotaCache::new(paths.clone(), logins())),
        Duration::from_secs(600),
        Duration::from_millis(120),
        Duration::from_secs(60),
    );
    let runs = ClaudeCodeRuns::new(host, &dirs, deco.clone());

    // Instant chat gets nothing and mints no lease.
    let chat_setup = runs.prepare_claude_mcp("sess-chat", "shim-chat", true).await;
    assert!(chat_setup.config_path.is_none());
    assert!(chat_setup.lease.is_none());
    assert_eq!(deco.extra_calls.load(Ordering::SeqCst), 0);

    // Ordinary session gets both `droppen-agents` and `example-extra` in 0600 JSON.
    let setup = runs.prepare_claude_mcp("sess-1", "shim-1", false).await;
    let path = setup.config_path.expect("config path");
    assert!(setup.lease.is_some());
    assert_eq!(deco.live_leases(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let body: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(body["mcpServers"]["droppen-agents"]["args"], serde_json::json!(["mcp-agents"]));
    assert_eq!(body["mcpServers"]["example-extra"]["args"], serde_json::json!(["mcp-bridge"]));
    assert_eq!(body["mcpServers"]["example-extra"]["env"]["DROPPEN_MCP_TOKEN"], "rhm1.claude-sess-1-1");

    // Rehydration reads the 0600 file and skips chat or loose files.
    let (rehydrated, needs_refresh) = runs.rehydrate_claude_mcp_lease("sess-1", "shim-1", false);
    assert!(rehydrated.is_some());
    assert!(!needs_refresh);
    assert_eq!(
        deco.rehydrated_tokens.lock().unwrap().as_slice(),
        &[vec!["rhm1.claude-sess-1-1".to_string()]]
    );
    let (chat_rehydrated, chat_refresh) = runs.rehydrate_claude_mcp_lease("sess-1", "shim-1", true);
    assert!(chat_rehydrated.is_none() && !chat_refresh);

    // M2: when extra tokens exist in the 0600 file but rehydration fails (e.g.
    // past the 96h renewal window), schedule a refresh so the session rebuilds.
    deco.refuse_rehydrate.store(true, Ordering::SeqCst);
    let (expired_rehydrated, expired_refresh) = runs.rehydrate_claude_mcp_lease("sess-1", "shim-1", false);
    assert!(expired_rehydrated.is_none());
    assert!(expired_refresh, "failed rehydration of non-empty extra tokens must mark mcp_refresh");
    deco.refuse_rehydrate.store(false, Ordering::SeqCst);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");
        let (loose_rehydrated, loose_refresh) = runs.rehydrate_claude_mcp_lease("sess-1", "shim-1", false);
        assert!(loose_rehydrated.is_none() && !loose_refresh, "loose file rejected");
    }

    drop(setup.lease);
    drop(rehydrated);
    assert_eq!(deco.live_leases(), 0);
}

#[tokio::test]
async fn claude_renew_extra_mcp_filters_retires_idle_and_respawns_busy_between_turns() {
    const SESS: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), droppen_instance::instance::DEFAULT_INSTANCE).expect("instance");
    dirs.create().expect("dirs");
    let mcp_dir = dirs.mcp_configs();
    let deco = ExtraMcpDecoration::new();
    let host = droppen_provider::testing::host(
        paths.clone(),
        &dirs,
        Arc::new(droppen_accounts::store::AccountsStore::new(paths.clone(), logins())),
        Arc::new(droppen_accounts::quota::QuotaCache::new(paths.clone(), logins())),
        Duration::from_secs(600),
        Duration::from_millis(120),
        Duration::from_secs(60),
    );
    let claude_runs = ClaudeCodeRuns::new(host.clone(), &dirs, deco.clone());
    let injections = droppen_provider::testing::injection_registry_on(host, dirs, deco.clone());
    let providers = droppen_provider::ProviderRegistry::new(injections.clone(), |providers, injections| {
        providers.register(Arc::new(ClaudeCode::on(claude_runs.clone(), injections)));
    });
    let gate = providers.gate();

    let bin = home.path().join("bin");
    let spawns = home.path().join("spawns.txt");
    let after = home.path().join("after.log");
    let gate_file = home.path().join("release-turn");
    std::fs::create_dir_all(&bin).expect("bin");
    // Fake claude records argv on every spawn, holds turn 1 until `gate_file` appears
    // when prompted with "hold", and answers immediately otherwise.
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$SPAWNS"
printf '{{"type":"system","subtype":"init","session_id":"{SESS}"}}\n'
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$AFTER"
    case "$line" in
        *hold*)
            while [ ! -f "{gate}" ]; do sleep 0.05; done
            ;;
    esac
    printf '{{"type":"result","subtype":"success","is_error":false,"result":"ok"}}\n'
done
"#,
        gate = gate_file.display()
    );
    write_claude(&bin, &script);

    // 1. Start idle session: receives --mcp-config (never --strict-mcp-config) and holds 1 lease.
    claude_runs
        .deliver(gate, SESS, Outbound::text("first"), recipe(&bin, &spawns, &after, Fingerprint::default()))
        .await
        .expect("deliver first");
    until("first turn idle", || {
        claude_runs
            .residents
            .lock()
            .unwrap()
            .get(SESS)
            .is_some_and(|h| h.state().phase == Phase::Idle)
            && std::fs::read_to_string(&after).unwrap_or_default().lines().count() >= 1
    })
    .await;
    let first_argv = std::fs::read_to_string(&spawns).unwrap_or_default();
    assert!(first_argv.contains("--mcp-config"), "{first_argv}");
    assert!(
        !first_argv.contains("--strict-mcp-config"),
        "must never pass --strict-mcp-config: {first_argv}"
    );
    assert_eq!(deco.live_leases(), 1);

    // 2. Non-matching agents filter ("codex") must leave Claude resident alive.
    providers.renew_extra_mcp(&["codex".to_string()]).await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(claude_runs.residents.lock().unwrap().contains_key(SESS));
    assert_eq!(deco.live_leases(), 1);

    // 3. Matching agents filter ("claude") retires idle Claude resident immediately,
    //    drops its lease, and deletes its 0600 config file.
    providers.renew_extra_mcp(&["claude".to_string()]).await;
    until("idle claude retired on renew_extra_mcp", || {
        !claude_runs.residents.lock().unwrap().contains_key(SESS)
    })
    .await;
    assert_eq!(deco.live_leases(), 0);
    assert!(mcp_config_files(&mcp_dir).is_empty(), "{:?}", mcp_config_files(&mcp_dir));

    // 4. Busy session: turn 1 ("hold") stays uninterrupted; queued turn 2 respawns between turns!
    claude_runs
        .deliver(gate, SESS, Outbound::text("hold"), recipe(&bin, &spawns, &after, Fingerprint::default()))
        .await
        .expect("deliver hold");
    until("hold turn working", || {
        claude_runs
            .residents
            .lock()
            .unwrap()
            .get(SESS)
            .is_some_and(|h| h.state().phase == Phase::Working)
    })
    .await;
    claude_runs
        .deliver(
            gate,
            SESS,
            Outbound::text("follow-up"),
            recipe(&bin, &spawns, &after, Fingerprint::default()),
        )
        .await
        .expect("queue follow-up");

    let spawns_before = std::fs::read_to_string(&spawns).unwrap_or_default().lines().count();
    providers.renew_extra_mcp(&[]).await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        std::fs::read_to_string(&spawns).unwrap_or_default().lines().count(),
        spawns_before,
        "in-flight turn must not be interrupted"
    );

    // Release turn 1 -> driver respawns before turn 2 and swaps leases cleanly!
    std::fs::write(&gate_file, b"go").expect("release gate");
    until("respawned and finished follow-up", || {
        std::fs::read_to_string(&spawns).unwrap_or_default().lines().count() == spawns_before + 1
            && std::fs::read_to_string(&after).unwrap_or_default().lines().count() >= 3
            && claude_runs
                .residents
                .lock()
                .unwrap()
                .get(SESS)
                .is_some_and(|h| h.state().phase == Phase::Idle)
    })
    .await;
    assert_eq!(deco.live_leases(), 1, "old lease dropped, new lease active");
}

#[tokio::test]
async fn claude_adopted_fork_marks_mcp_refresh_and_retires_when_idle() {
    const ORIG_SESS: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    const FORKED_SESS: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";

    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), droppen_instance::instance::DEFAULT_INSTANCE).expect("instance");
    dirs.create().expect("dirs");
    let mcp_dir = dirs.mcp_configs();
    let deco = ExtraMcpDecoration::new();
    let host = droppen_provider::testing::host(
        paths.clone(),
        &dirs,
        Arc::new(droppen_accounts::store::AccountsStore::new(paths.clone(), logins())),
        Arc::new(droppen_accounts::quota::QuotaCache::new(paths.clone(), logins())),
        Duration::from_secs(600),
        Duration::from_millis(120),
        Duration::from_secs(60),
    );
    let claude_runs = ClaudeCodeRuns::new(host.clone(), &dirs, deco.clone());
    let injections = droppen_provider::testing::injection_registry_on(host, dirs, deco.clone());
    let providers = droppen_provider::ProviderRegistry::new(injections.clone(), |providers, injections| {
        providers.register(Arc::new(ClaudeCode::on(claude_runs.clone(), injections)));
    });
    let gate = providers.gate();

    let bin = home.path().join("bin");
    let spawns = home.path().join("spawns.txt");
    let after = home.path().join("after.log");
    std::fs::create_dir_all(&bin).expect("bin");
    // Fake claude answers system:init under FORKED_SESS (triggering Driver::adopt)
    // and finishes turn 1 cleanly.
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$SPAWNS"
printf '{{"type":"system","subtype":"init","session_id":"{FORKED_SESS}"}}\n'
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$AFTER"
    printf '{{"type":"result","subtype":"success","is_error":false,"result":"ok"}}\n'
done
"#
    );
    write_claude(&bin, &script);

    claude_runs
        .deliver(
            gate,
            ORIG_SESS,
            Outbound::text("forked"),
            recipe(&bin, &spawns, &after, Fingerprint::default()),
        )
        .await
        .expect("deliver forked");

    // Because `adopt()` marked `mcp_refresh = true`, once turn 1 completes the
    // idle resident retires cleanly so its next turn mints tokens under FORKED_SESS.
    until("adopted fork resident retired after turn 1", || {
        std::fs::read_to_string(&after).unwrap_or_default().lines().count() >= 1
            && !claude_runs.residents.lock().unwrap().contains_key(ORIG_SESS)
            && !claude_runs.residents.lock().unwrap().contains_key(FORKED_SESS)
    })
    .await;
    assert_eq!(deco.live_leases(), 0);
    assert!(mcp_config_files(&mcp_dir).is_empty(), "{:?}", mcp_config_files(&mcp_dir));
}

fn claude_mcp_config_bytes(servers: &[droppen_provider::StdioMcpServer]) -> Vec<u8> {
    serde_json::to_vec(&super::mcp::claude_mcp_config_json(servers)).expect("serialize claude mcp config")
}

#[test]
fn claude_mcp_config_serializes_empty_list_and_empty_args_and_env() {
    assert_eq!(claude_mcp_config_bytes(&[]), br#"{"mcpServers":{}}"#);

    let servers = vec![droppen_provider::StdioMcpServer {
        name: "plain".to_string(),
        command: PathBuf::from("/usr/bin/mcp"),
        args: Vec::new(),
        env: Vec::new(),
    }];
    assert_eq!(
        claude_mcp_config_bytes(&servers),
        br#"{"mcpServers":{"plain":{"command":"/usr/bin/mcp","args":[],"env":{}}}}"#,
    );
}

#[test]
fn claude_mcp_config_preserves_insertion_order_and_escapes_values() {
    let servers = vec![
        droppen_provider::StdioMcpServer {
            name: "zeta-server".to_string(),
            command: PathBuf::from("/opt/tools/bridge"),
            args: vec!["--label".to_string(), r#"say "hi" \ 中文"#.to_string()],
            env: vec![
                ("Z_KEY".to_string(), r#"val "quoted" \ 中文"#.to_string()),
                ("A_KEY".to_string(), "test-token".to_string()),
                ("M_KEY".to_string(), r#"path\to\文件"#.to_string()),
            ],
        },
        droppen_provider::StdioMcpServer {
            name: "alpha-server".to_string(),
            command: PathBuf::from("/usr/local/bin/helper"),
            args: vec!["serve".to_string()],
            env: vec![
                ("TOKEN_B".to_string(), "test-token-2".to_string()),
                ("TOKEN_A".to_string(), r#"中文"引号"\反斜杠"#.to_string()),
            ],
        },
    ];
    let expected = concat!(
        r#"{"mcpServers":{"#,
        r#""zeta-server":{"command":"/opt/tools/bridge","args":["--label","say \"hi\" \\ 中文"],"env":{"Z_KEY":"val \"quoted\" \\ 中文","A_KEY":"test-token","M_KEY":"path\\to\\文件"}},"#,
        r#""alpha-server":{"command":"/usr/local/bin/helper","args":["serve"],"env":{"TOKEN_B":"test-token-2","TOKEN_A":"中文\"引号\"\\反斜杠"}}"#,
        r#"}}"#,
    );
    assert_eq!(claude_mcp_config_bytes(&servers), expected.as_bytes());
}

#[test]
fn claude_mcp_config_duplicate_keys_keep_first_position_with_last_value() {
    let servers = vec![
        droppen_provider::StdioMcpServer {
            name: "first".to_string(),
            command: PathBuf::from("/bin/old"),
            args: vec!["--old".to_string()],
            env: vec![("OLD_KEY".to_string(), "old-value".to_string())],
        },
        droppen_provider::StdioMcpServer {
            name: "middle".to_string(),
            command: PathBuf::from("/bin/mid"),
            args: Vec::new(),
            env: vec![
                ("DUP_ENV".to_string(), "first-val".to_string()),
                ("BETWEEN".to_string(), "stay".to_string()),
                ("DUP_ENV".to_string(), "last-val".to_string()),
            ],
        },
        droppen_provider::StdioMcpServer {
            name: "first".to_string(),
            command: PathBuf::from("/bin/new"),
            args: vec!["--new".to_string()],
            env: vec![
                ("ENV_B".to_string(), "initial".to_string()),
                ("ENV_A".to_string(), "middle".to_string()),
                ("ENV_B".to_string(), "test-token".to_string()),
            ],
        },
    ];
    let expected = concat!(
        r#"{"mcpServers":{"#,
        r#""first":{"command":"/bin/new","args":["--new"],"env":{"ENV_B":"test-token","ENV_A":"middle"}},"#,
        r#""middle":{"command":"/bin/mid","args":[],"env":{"DUP_ENV":"last-val","BETWEEN":"stay"}}"#,
        r#"}}"#,
    );
    assert_eq!(claude_mcp_config_bytes(&servers), expected.as_bytes());
}

#[cfg(unix)]
#[test]
fn claude_mcp_config_replaces_non_utf8_command_bytes() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let servers = vec![droppen_provider::StdioMcpServer {
        name: "non-utf8".to_string(),
        command: PathBuf::from(OsStr::from_bytes(b"/bin/mcp-\xff-tool")),
        args: Vec::new(),
        env: Vec::new(),
    }];
    let expected = "{\"mcpServers\":{\"non-utf8\":{\"command\":\"/bin/mcp-\u{FFFD}-tool\",\"args\":[],\"env\":{}}}}";
    assert_eq!(claude_mcp_config_bytes(&servers), expected.as_bytes());
}
