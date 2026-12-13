//! Unit and fake-CLI tests for Codex extra MCP server mounting, whole-table
//! `-c` overrides, `thread/start` temporary-to-formal lease rebinding,
//! `renew_extra_mcp`, and restart lease rehydration.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use droppen_base::process_env::{AGENTS_TOKEN_ENV, AGENTS_URL_ENV, MCP_CONFIG_ENV, MCP_SERVER_ENV, MCP_TOKEN_ENV, MCP_URL_ENV};

use super::fake_codex::{codex, fake_codex_registry_with_decoration, list_dir_names};
use super::mcp::{codex_extra_mcp_args, read_codex_mcp_tokens, write_codex_mcp_file};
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

struct ExtraCodexDecoration {
    extra_calls: Mutex<Vec<String>>,
    leases: Mutex<Vec<(String, Arc<AtomicBool>)>>,
    counter: AtomicUsize,
}

impl ExtraCodexDecoration {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            extra_calls: Mutex::new(Vec::new()),
            leases: Mutex::new(Vec::new()),
            counter: AtomicUsize::new(0),
        })
    }

    fn live_lease_sessions(&self) -> Vec<String> {
        self.leases
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, alive)| alive.load(Ordering::SeqCst))
            .map(|(sid, _)| sid.clone())
            .collect()
    }
}

impl droppen_provider::SpawnDecoration for ExtraCodexDecoration {
    fn decorate<'a>(
        &'a self,
        _source: Source,
        _id: &'a str,
        _env: &'a mut droppen_base::process_env::Env,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn mcp_servers<'a>(&'a self, _source: Source, id: &'a str) -> BoxFuture<'a, Vec<StdioMcpServer>> {
        let id = id.to_string();
        Box::pin(async move {
            vec![StdioMcpServer {
                name: "droppen-agents".to_string(),
                command: PathBuf::from("/usr/local/bin/droppen"),
                args: vec!["mcp-agents".to_string()],
                env: vec![
                    (AGENTS_URL_ENV.to_string(), "http://127.0.0.1:4321".to_string()),
                    (AGENTS_TOKEN_ENV.to_string(), format!("rha1.codex-{id}")),
                ],
            }]
        })
    }

    fn pending_mcp_servers<'a>(&'a self, _source: Source) -> BoxFuture<'a, Vec<StdioMcpServer>> {
        Box::pin(async {
            vec![StdioMcpServer {
                name: "droppen-agents".to_string(),
                command: PathBuf::from("/usr/local/bin/droppen"),
                args: vec!["mcp-agents".to_string()],
                env: Vec::new(),
            }]
        })
    }

    fn extra_mcp_servers<'a>(
        &'a self,
        source: Source,
        id: &'a str,
        agent: &'a str,
    ) -> BoxFuture<'a, droppen_provider::ExtraMcp> {
        assert_eq!(source, Source::Codex);
        assert_eq!(agent, "codex");
        let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let id = id.to_string();
        self.extra_calls.lock().unwrap().push(id.clone());
        let alive = Arc::new(AtomicBool::new(true));
        self.leases.lock().unwrap().push((id.clone(), alive.clone()));
        let lease: Arc<dyn droppen_provider::McpLease> = Arc::new(TrackedLease {
            alive,
            expired: Arc::new(AtomicBool::new(false)),
        });
        Box::pin(async move {
            droppen_provider::ExtraMcp {
                servers: vec![StdioMcpServer {
                    name: "sample-memory".to_string(),
                    command: PathBuf::from("/usr/local/bin/droppen"),
                    args: vec!["mcp-bridge".to_string()],
                    env: vec![
                        (
                            MCP_URL_ENV.to_string(),
                            "http://127.0.0.1:4321/api/mcp-proxy/sample-memory".to_string(),
                        ),
                        (MCP_TOKEN_ENV.to_string(), format!("rhm1.codex-{id}-{n}")),
                    ],
                }],
                lease: Some(lease),
            }
        })
    }
}

#[test]
fn codex_extra_mcp_args_uses_whole_table_override_preserves_hyphens_and_hides_tokens() {
    let cfg = PathBuf::from("/tmp/private/codex-shim.json");
    let server = StdioMcpServer {
        name: "sample-memory".to_string(),
        command: PathBuf::from("/usr/local/bin/droppen"),
        args: vec!["mcp-bridge".to_string()],
        env: vec![
            (MCP_URL_ENV.to_string(), "http://127.0.0.1:4321/api/mcp-proxy/sample-memory".to_string()),
            (MCP_TOKEN_ENV.to_string(), "rhm1.secret-must-not-appear".to_string()),
        ],
    };
    let args = codex_extra_mcp_args(&server, &cfg);
    assert_eq!(args.len(), 2, "must emit single whole-table -c override: {args:?}");
    assert_eq!(args[0], "-c");
    assert_eq!(
        args[1],
        format!(
            "mcp_servers.sample-memory={{command=\"/usr/local/bin/droppen\",args=[\"mcp-bridge\"],env={{{MCP_CONFIG_ENV}=\"/tmp/private/codex-shim.json\", {MCP_SERVER_ENV}=\"sample-memory\"}}}}"
        )
    );
    assert!(
        args.iter().all(|a| !a.contains("rhm1.secret-must-not-appear")),
        "token must stay out of argv: {args:?}"
    );

    // Invalid keys emit no overrides.
    for bad in ["", "UpperCase", "bad_underscore", "bad.dot", "-leading-dash"] {
        let mut s = server.clone();
        s.name = bad.to_string();
        assert!(codex_extra_mcp_args(&s, &cfg).is_empty(), "{bad:?} must be rejected");
    }
}

#[test]
fn codex_mcp_file_round_trip_0600_and_rejects_loose_mode_on_rehydrate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = dir.path().join("mcp-configs").join("codex-shim.json");
    let agents = StdioMcpServer {
        name: "droppen-agents".to_string(),
        command: PathBuf::from("/usr/local/bin/droppen"),
        args: vec!["mcp-agents".to_string()],
        env: vec![
            (AGENTS_URL_ENV.to_string(), "http://127.0.0.1:4321".to_string()),
            (AGENTS_TOKEN_ENV.to_string(), "rha1.agents-tok".to_string()),
        ],
    };
    let extra = StdioMcpServer {
        name: "sample-memory".to_string(),
        command: PathBuf::from("/usr/local/bin/droppen"),
        args: vec!["mcp-bridge".to_string()],
        env: vec![
            (MCP_URL_ENV.to_string(), "http://127.0.0.1:4321/api/mcp-proxy/sample-memory".to_string()),
            (MCP_TOKEN_ENV.to_string(), "rhm1.extra-tok".to_string()),
        ],
    };
    write_codex_mcp_file(&cfg, Some(&agents), &[extra]).expect("write 0600");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let body: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
    assert_eq!(body["url"], "http://127.0.0.1:4321");
    assert_eq!(body["token"], "rha1.agents-tok");
    assert_eq!(body["servers"]["sample-memory"]["token"], "rhm1.extra-tok");
    assert_eq!(read_codex_mcp_tokens(&cfg), vec!["rhm1.extra-tok".to_string()]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");
        assert!(read_codex_mcp_tokens(&cfg).is_empty(), "loose 0644 file must be ignored");
    }
}

#[tokio::test]
async fn codex_thread_start_rebinds_startup_lease_and_renew_extra_mcp_retires_idle() {
    let home = tempfile::tempdir().expect("tempdir");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    let deco = ExtraCodexDecoration::new();
    let (_guard, registry) = fake_codex_registry_with_decoration(home.path(), "default", deco.clone());
    let mcp_dir = registry.instance.mcp_configs();
    let providers = codex_only(&registry);
    let runs = codex(&providers).clone();
    runs.set_retire_graces(Duration::from_millis(200), Duration::from_millis(200));

    // 1. Brand-new session (`thread/start`): temporary `starting-<shim>` lease is
    //    minted pre-spawn and replaced with formal `(Source::Codex, thread_id)`
    //    lease before `turn/start`.
    let id = providers
        .provider::<Codex>()
        .expect("Codex")
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: work.to_str().unwrap(),
                text: "hello codex",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start codex");
    for _ in 0..200 {
        if runs.codex_handle(&id).is_some_and(|h| h.state().phase == Phase::Idle) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(runs.codex_handle(&id).expect("live").state().phase, Phase::Idle);

    // Startup lease was minted then dropped; only the canonical thread lease is live.
    let calls = deco.extra_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2, "startup + formal rebind: {calls:?}");
    assert!(calls[0].starts_with("starting-"), "{calls:?}");
    assert_eq!(calls[1], id);
    assert_eq!(deco.live_lease_sessions(), vec![id.clone()]);

    // Verify argv contains whole-table `-c mcp_servers.sample-memory={...}` and ZERO tokens.
    let argv_raw = std::fs::read(work.join("codex-argv.bin")).expect("argv recorded");
    let argv: Vec<String> = argv_raw
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    assert!(
        argv.iter().any(|a| a.starts_with("mcp_servers.sample-memory={command=") && a.contains(MCP_CONFIG_ENV)),
        "expected whole-table -c override: {argv:?}"
    );
    assert!(
        argv.iter().all(|a| !a.contains("rhm1.") && !a.contains("rha1.")),
        "tokens must never appear in codex argv: {argv:?}"
    );

    // 2. Non-matching agents filter ("claude") keeps idle Codex app-server alive.
    providers.renew_extra_mcp(&["claude".to_string()]).await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(runs.codex_handle(&id).is_some_and(|h| h.alive()));
    assert_eq!(deco.live_lease_sessions(), vec![id.clone()]);

    // 3. Matching agents filter ("codex") retires idle Codex app-server immediately,
    //    drops its lease, and removes `codex-<shim>.json`.
    providers.renew_extra_mcp(&["codex".to_string()]).await;
    for _ in 0..200 {
        if runs.codex_handle(&id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(runs.codex_handle(&id).is_none(), "idle codex app-server must retire on renew_extra_mcp");
    assert!(deco.live_lease_sessions().is_empty(), "lease must drop on retire");
    assert!(list_dir_names(&mcp_dir).is_empty(), "codex-<shim>.json must be deleted");
}

#[tokio::test]
async fn codex_renew_extra_mcp_does_not_interrupt_busy_turn_and_respawns_between_turns() {
    let home = tempfile::tempdir().expect("tempdir");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::write(work.join("sleep.txt"), "0.6").expect("sleep");
    let deco = ExtraCodexDecoration::new();
    let (_guard, registry) = fake_codex_registry_with_decoration(home.path(), "default", deco.clone());
    let providers = codex_only(&registry);
    let runs = codex(&providers).clone();
    runs.set_retire_graces(Duration::from_millis(200), Duration::from_millis(200));

    let codex_provider = providers.provider::<Codex>().expect("Codex");
    let id = codex_provider
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: work.to_str().unwrap(),
                text: "turn 1",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start codex");
    for _ in 0..200 {
        if runs.codex_handle(&id).is_some_and(|h| h.state().phase == Phase::Working) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(runs.codex_handle(&id).expect("live").state().phase, Phase::Working);

    // Queue turn 2 while turn 1 is in flight, then trigger renew_extra_mcp.
    codex_provider
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &id,
                cwd: Some(work.to_str().unwrap()),
                text: "turn 2",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("queue turn 2");
    let spawns_before = std::fs::read_to_string(work.join("codex-calls.txt"))
        .unwrap_or_default()
        .lines()
        .filter(|l| *l == "spawn")
        .count();
    providers.renew_extra_mcp(&[]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let spawns_mid = std::fs::read_to_string(work.join("codex-calls.txt"))
        .unwrap_or_default()
        .lines()
        .filter(|l| *l == "spawn")
        .count();
    assert_eq!(spawns_mid, spawns_before, "in-flight turn 1 must not be interrupted");

    // Once turn 1 finishes, driver respawns a new app-server before turn 2 and swaps leases cleanly!
    std::fs::remove_file(work.join("sleep.txt")).expect("remove sleep");
    for _ in 0..300 {
        let spawns_now = std::fs::read_to_string(work.join("codex-calls.txt"))
            .unwrap_or_default()
            .lines()
            .filter(|l| *l == "spawn")
            .count();
        if spawns_now == spawns_before + 1
            && runs
                .codex_handle(&id)
                .is_some_and(|h| h.state().phase == Phase::Idle && h.state().queued == 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let spawns_after = std::fs::read_to_string(work.join("codex-calls.txt"))
        .unwrap_or_default()
        .lines()
        .filter(|l| *l == "spawn")
        .count();
    assert_eq!(spawns_after, spawns_before + 1, "codex must respawn between turns");
    assert_eq!(deco.live_lease_sessions(), vec![id], "only the new process's lease stays live");
}
