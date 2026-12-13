//! Unit and fake-CLI tests for Codex same-name MCP server collision
//! avoidance across user (`$CODEX_HOME/config.toml`) and trusted project
//! (`.codex/config.toml`) config layers.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use droppen_base::process_env::{Env, MCP_CONFIG_ENV, MCP_TOKEN_ENV, MCP_URL_ENV};
use droppen_instance::paths::Paths;

use super::codex_config::{discover_existing_codex_mcp, is_mcp_config_error, resolve_codex_mounts, DisableScope, ExistingCodexMcp};
use super::fake_codex::{codex, fake_codex_registry_with_decoration, list_dir_names};
use super::*;

fn sample_server(id: &str, token: &str) -> StdioMcpServer {
    StdioMcpServer {
        name: id.to_string(),
        command: PathBuf::from("/usr/local/bin/droppen"),
        args: vec!["mcp-bridge".to_string()],
        env: vec![
            (MCP_URL_ENV.to_string(), format!("http://127.0.0.1:4321/api/mcp-proxy/{id}")),
            (MCP_TOKEN_ENV.to_string(), token.to_string()),
        ],
    }
}

#[test]
fn discover_existing_codex_mcp_reads_user_codex_home_and_trusted_project_layers_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path();
    let paths = Paths::new(home.to_path_buf());

    let repo = home.join("repo");
    let sub = repo.join("sub");
    let untrusted = home.join("untrusted");
    std::fs::create_dir_all(repo.join(".git")).expect("git dir");
    std::fs::create_dir_all(repo.join(".codex")).expect("repo codex");
    std::fs::create_dir_all(&sub).expect("sub dir");
    std::fs::create_dir_all(untrusted.join(".codex")).expect("untrusted codex");
    std::fs::create_dir_all(home.join(".codex")).expect("user codex");

    std::fs::write(
        home.join(".codex/config.toml"),
        format!(
            r#"
[projects."{}"]
trust_level = "trusted"

[mcp_servers.user-http]
url = "http://127.0.0.1:9999/mcp"

[mcp_servers.user-stdio]
command = "/bin/echo"
enabled_tools = ["only_a"]

[mcp_servers.user-disabled]
command = "/bin/echo"
enabled = false
"#,
            repo.display()
        ),
    )
    .expect("user config");
    std::fs::write(
        repo.join(".codex/config.toml"),
        r#"
[mcp_servers.proj-http]
url = "http://127.0.0.1:8888/mcp"

[mcp_servers.user-http]
url = "http://127.0.0.1:7777/override"
"#,
    )
    .expect("repo config");
    std::fs::write(
        untrusted.join(".codex/config.toml"),
        r#"
[mcp_servers.untrusted-http]
url = "http://127.0.0.1:6666/mcp"
"#,
    )
    .expect("untrusted config");

    // From a subdirectory of a trusted git repo: both user and repo-root layers apply.
    let found = discover_existing_codex_mcp(&paths, &Env::new(), &sub);
    assert!(found.global.contains("user-http"));
    assert!(found.global.contains("user-stdio"));
    assert!(found.global.contains("user-disabled"));
    assert!(found.project.contains("proj-http"));
    // Keys already in global stay in global (not duplicated in project).
    assert!(!found.project.contains("user-http"));

    // From an untrusted directory: project `.codex/config.toml` is ignored.
    let found_untrusted = discover_existing_codex_mcp(&paths, &Env::new(), &untrusted);
    assert!(found_untrusted.global.contains("user-http"));
    assert!(!found_untrusted.project.contains("untrusted-http"));

    // Explicit `CODEX_HOME` overrides `~/.codex`.
    let alt_home = home.join("alt-codex-home");
    std::fs::create_dir_all(&alt_home).expect("alt codex home");
    std::fs::write(
        alt_home.join("config.toml"),
        "[mcp_servers.custom-home-http]\nurl = \"http://127.0.0.1:5555/mcp\"\n",
    )
    .expect("alt config");
    let mut custom_env = Env::new();
    custom_env.insert("CODEX_HOME".to_string(), alt_home.to_string_lossy().into_owned());
    let found_alt = discover_existing_codex_mcp(&paths, &custom_env, &untrusted);
    assert!(found_alt.global.contains("custom-home-http"));
    assert!(!found_alt.global.contains("user-http"));
}

#[test]
fn resolve_codex_mounts_disables_colliding_entries_and_picks_deterministic_non_colliding_aliases() {
    let existing = ExistingCodexMcp {
        global: HashSet::from([
            "same-http".to_string(),
            "chained".to_string(),
            "chained-droppen".to_string(),
            "avoid-peer".to_string(),
        ]),
        project: HashSet::from(["proj-only".to_string()]),
        has_unreadable_layer: false,
    };
    let reserved = HashSet::from(["droppen_agents".to_string(), "droppen-agents".to_string()]);
    let long64 = "a".repeat(64);
    let mut existing_with_long = existing.clone();
    existing_with_long.global.insert(long64.clone());

    let servers = vec![
        sample_server("clean-srv", "rhm1.1"),
        sample_server("same-http", "rhm1.2"),
        sample_server("chained", "rhm1.3"),
        sample_server("avoid-peer", "rhm1.4"),
        sample_server("avoid-peer-droppen", "rhm1.5"),
        sample_server("proj-only", "rhm1.6"),
        sample_server(&long64, "rhm1.7"),
    ];

    let resolved = resolve_codex_mounts(servers, &existing_with_long, &reserved, false);
    let by_id = |id: &str| resolved.iter().find(|r| r.server.name == id).expect(id);

    let clean = by_id("clean-srv");
    assert_eq!(clean.mount_key, "clean-srv");
    assert_eq!(clean.disable, DisableScope::None);

    let same = by_id("same-http");
    assert_eq!(same.mount_key, "same-http-droppen");
    assert_eq!(same.disable, DisableScope::Global);

    // User config already has `chained` and `chained-droppen`, so alias advances to `-droppen-2`.
    let chained = by_id("chained");
    assert_eq!(chained.mount_key, "chained-droppen-2");
    assert_eq!(chained.disable, DisableScope::Global);

    // Droppen itself also defines `avoid-peer-droppen`, so `avoid-peer` must skip it and pick `-droppen-2`.
    let peer = by_id("avoid-peer");
    assert_eq!(peer.mount_key, "avoid-peer-droppen-2");
    assert_eq!(peer.disable, DisableScope::Global);
    let peer_droppen = by_id("avoid-peer-droppen");
    assert_eq!(peer_droppen.mount_key, "avoid-peer-droppen");
    assert_eq!(peer_droppen.disable, DisableScope::None);

    // Project-only collision sets `DisableScope::Project`.
    let proj = by_id("proj-only");
    assert_eq!(proj.mount_key, "proj-only-droppen");
    assert_eq!(proj.disable, DisableScope::Project);

    // 64-byte canonical slug + `-droppen` produces a valid 72-byte mount key.
    let long_res = by_id(&long64);
    assert_eq!(long_res.mount_key, format!("{long64}-droppen"));
    assert_eq!(long_res.disable, DisableScope::Global);
}

struct MultiExtraDecoration {
    ids: Vec<String>,
    counter: AtomicUsize,
}

impl droppen_provider::SpawnDecoration for MultiExtraDecoration {
    fn decorate<'a>(&'a self, _source: Source, _id: &'a str, _env: &'a mut droppen_base::process_env::Env) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn extra_mcp_servers<'a>(&'a self, _source: Source, id: &'a str, _agent: &'a str) -> BoxFuture<'a, droppen_provider::ExtraMcp> {
        let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let id = id.to_string();
        let servers = self.ids.iter().map(|srv| sample_server(srv, &format!("rhm1.{srv}-{id}-{n}"))).collect();
        Box::pin(async move { droppen_provider::ExtraMcp { servers, lease: None } })
    }
}

#[tokio::test]
async fn codex_thread_start_disables_user_and_project_collisions_and_rebinds_aliased_keys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).expect("git");
    std::fs::create_dir_all(repo.join(".codex")).expect("repo codex");
    std::fs::create_dir_all(dir.path().join(".codex")).expect("user codex");

    let user_toml_path = dir.path().join(".codex/config.toml");
    let user_toml = format!(
        r#"
[projects."{}"]
trust_level = "trusted"

[mcp_servers.user-http]
url = "http://127.0.0.1:9999/user"
"#,
        repo.display()
    );
    std::fs::write(&user_toml_path, &user_toml).expect("write user toml");
    std::fs::write(
        repo.join(".codex/config.toml"),
        "[mcp_servers.proj-http]\nurl = \"http://127.0.0.1:8888/proj\"\n",
    )
    .expect("write repo toml");

    let deco = Arc::new(MultiExtraDecoration {
        ids: vec!["user-http".into(), "proj-http".into(), "clean-srv".into()],
        counter: AtomicUsize::new(0),
    });
    let (_guard, registry) = fake_codex_registry_with_decoration(dir.path(), "default", deco);
    let mcp_dir = registry.instance.mcp_configs();
    let providers = codex_only(&registry);
    let runs = codex(&providers).clone();
    runs.set_retire_graces(Duration::from_millis(200), Duration::from_millis(200));

    let session_id = providers
        .provider::<Codex>()
        .expect("Codex")
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: repo.to_str().unwrap(),
                text: "hi",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start codex session");
    for _ in 0..200 {
        if runs.codex_handle(&session_id).is_some_and(|h| h.state().phase == Phase::Idle) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let argv_bytes = std::fs::read(repo.join("codex-argv.bin")).expect("argv");
    let argv: Vec<String> = argv_bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();

    // User-level collision is disabled via CLI `-c` and mounted under `-droppen`.
    assert!(
        argv.iter().any(|a| a == "mcp_servers.user-http.enabled=false"),
        "expected CLI disable for user-http: {argv:?}"
    );
    assert!(
        argv.iter()
            .any(|a| a.starts_with("mcp_servers.user-http-droppen={command=") && a.contains(MCP_CONFIG_ENV) && a.contains("user-http-droppen")),
        "expected aliased mount for user-http-droppen: {argv:?}"
    );
    // Project-only collision MUST NOT emit CLI `-c mcp_servers.proj-http.enabled=false`
    // (which breaks global bootstrap reload) — instead it goes in `thread/start.config`.
    assert!(
        !argv.iter().any(|a| a == "mcp_servers.proj-http.enabled=false"),
        "project-only collision must not use CLI disable: {argv:?}"
    );
    assert!(
        argv.iter()
            .any(|a| a.starts_with("mcp_servers.proj-http-droppen={command=") && a.contains("proj-http-droppen")),
        "expected aliased mount for proj-http-droppen: {argv:?}"
    );
    // Clean server keeps its original slug.
    assert!(
        argv.iter().any(|a| a.starts_with("mcp_servers.clean-srv={command=")),
        "expected unaliased mount for clean-srv: {argv:?}"
    );

    // Inspect `thread/start` JSON-RPC line sent on stdin: must carry `config: {"mcp_servers.proj-http.enabled": false}`.
    let stdin_lines = std::fs::read_to_string(repo.join("codex-stdin.jsonl")).expect("stdin");
    let thread_start: Value = stdin_lines
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["method"] == "thread/start")
        .expect("thread/start rpc");
    assert_eq!(
        thread_start["params"]["config"]["mcp_servers.proj-http.enabled"],
        Value::Bool(false),
        "thread/start must disable project-only collision via config: {thread_start}"
    );

    // `codex-<shim>.json` after `thread/start` rebind must hold formal tokens under the EXACT aliased keys!
    let cfg_name = list_dir_names(&mcp_dir)
        .into_iter()
        .find(|n| n.starts_with("codex-") && n.ends_with(".json"))
        .expect("codex-<shim>.json");
    let cfg_json: Value = serde_json::from_str(&std::fs::read_to_string(mcp_dir.join(cfg_name)).unwrap()).unwrap();
    assert!(
        cfg_json["servers"]["user-http-droppen"]["token"]
            .as_str()
            .is_some_and(|t| t.contains(&session_id)),
        "rebound user-http-droppen token missing formal session_id: {cfg_json}"
    );
    assert!(
        cfg_json["servers"]["proj-http-droppen"]["token"]
            .as_str()
            .is_some_and(|t| t.contains(&session_id)),
        "rebound proj-http-droppen token missing formal session_id: {cfg_json}"
    );
    assert!(
        cfg_json["servers"]["clean-srv"]["token"]
            .as_str()
            .is_some_and(|t| t.contains(&session_id)),
        "rebound clean-srv token missing formal session_id: {cfg_json}"
    );

    // User's `~/.codex/config.toml` was never modified.
    assert_eq!(std::fs::read_to_string(&user_toml_path).unwrap(), user_toml);

    let _ = runs.archive_codex(providers.gate(), &session_id).await;
}

/// H1(a) & H1(b): match Codex CLI's exact project trust semantics:
/// - A git worktree (`.git` file -> `gitdir:` -> `commondir` -> main repo root)
///   inherits trust from the trusted main repo root and loads its own
///   `.codex/config.toml`.
/// - When only `<repo>/sub` is trusted (NOT `<repo>` root), `<repo>/.codex/config.toml`
///   is NOT loaded, while `<repo>/sub/.codex/config.toml` IS loaded.
/// - Custom `project_root_markers` controls where the upward project walk stops.
#[test]
fn discover_existing_codex_mcp_matches_worktree_sub_only_trust_and_root_markers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path();
    let paths = Paths::new(home.to_path_buf());
    std::fs::create_dir_all(home.join(".codex")).expect("user codex");

    // 1. Main repo trusted, linked git worktree has `.git` file pointing to
    //    `main/.git/worktrees/wt` with `commondir = ../..`.
    let main_repo = home.join("main-repo");
    let wt_admin = main_repo.join(".git/worktrees/wt");
    let wt_dir = home.join("wt");
    let wt_sub = wt_dir.join("nested");
    std::fs::create_dir_all(&wt_admin).expect("wt admin");
    std::fs::create_dir_all(wt_dir.join(".codex")).expect("wt codex");
    std::fs::create_dir_all(&wt_sub).expect("wt sub");
    std::fs::write(wt_admin.join("commondir"), "../..\n").expect("commondir");
    std::fs::write(wt_dir.join(".git"), format!("gitdir: {}\n", wt_admin.display())).expect("wt .git");
    std::fs::write(
        wt_dir.join(".codex/config.toml"),
        "[mcp_servers.wt-http]\nurl = \"http://127.0.0.1:9111/mcp\"\n",
    )
    .expect("wt config");

    // 2. Repo where ONLY `sub` is trusted, NOT `partial_repo` root.
    let partial_repo = home.join("partial-repo");
    let partial_sub = partial_repo.join("sub");
    let partial_deep = partial_sub.join("deep");
    std::fs::create_dir_all(partial_repo.join(".git")).expect("partial git");
    std::fs::create_dir_all(partial_repo.join(".codex")).expect("partial root codex");
    std::fs::create_dir_all(partial_sub.join(".codex")).expect("partial sub codex");
    std::fs::create_dir_all(&partial_deep).expect("partial deep");
    std::fs::write(
        partial_repo.join(".codex/config.toml"),
        "[mcp_servers.root-untrusted]\nurl = \"http://127.0.0.1:9222/mcp\"\n",
    )
    .expect("root config");
    std::fs::write(
        partial_sub.join(".codex/config.toml"),
        "[mcp_servers.sub-trusted]\nurl = \"http://127.0.0.1:9333/mcp\"\n",
    )
    .expect("sub config");

    // 3. Custom `project_root_markers` root (no `.git`, uses `.customroot`).
    let marked_root = home.join("marked");
    let marked_sub = marked_root.join("child");
    std::fs::create_dir_all(marked_root.join(".codex")).expect("marked codex");
    std::fs::create_dir_all(&marked_sub).expect("marked child");
    std::fs::write(marked_root.join(".customroot"), "").expect("marker");
    std::fs::write(
        marked_root.join(".codex/config.toml"),
        "[mcp_servers.marked-http]\nurl = \"http://127.0.0.1:9444/mcp\"\n",
    )
    .expect("marked config");

    std::fs::write(
        home.join(".codex/config.toml"),
        format!(
            r#"
project_root_markers = [".git", ".customroot"]

[projects."{}"]
trust_level = "trusted"

[projects."{}"]
trust_level = "trusted"

[projects."{}"]
trust_level = "trusted"
"#,
            main_repo.display(),
            partial_sub.display(),
            marked_root.display(),
        ),
    )
    .expect("user config");

    // H1(a): worktree root & nested dir inherit main repo trust and see `wt-http`.
    let wt_found = discover_existing_codex_mcp(&paths, &Env::new(), &wt_sub);
    assert!(
        wt_found.project.contains("wt-http"),
        "trusted main repo's worktree must detect wt/.codex/config.toml: {wt_found:?}"
    );

    // H1(b): when only `partial_repo/sub` is trusted, `root-untrusted` is NOT
    // loaded while `sub-trusted` IS loaded (both at `sub` and `sub/deep`).
    for dir_under_sub in [&partial_sub, &partial_deep] {
        let sub_found = discover_existing_codex_mcp(&paths, &Env::new(), dir_under_sub);
        assert!(
            !sub_found.project.contains("root-untrusted"),
            "untrusted repo root above trusted sub must NOT be reported: {sub_found:?}"
        );
        assert!(
            sub_found.project.contains("sub-trusted"),
            "trusted sub/.codex/config.toml must be reported: {sub_found:?}"
        );
    }

    // Custom `project_root_markers`: `marked/child` walks up to `marked/.customroot`.
    let marked_found = discover_existing_codex_mcp(&paths, &Env::new(), &marked_sub);
    assert!(
        marked_found.project.contains("marked-http"),
        "custom project_root_markers must load marked/.codex/config.toml: {marked_found:?}"
    );
}

#[test]
fn is_mcp_config_error_recognizes_codex_mcp_error_formats() {
    assert!(is_mcp_config_error(
        "failed to load configuration: url is not supported for stdio\nin `mcp_servers.sample-srv`"
    ));
    assert!(is_mcp_config_error(
        "failed to load configuration: invalid transport in mcp_servers.example-srv-droppen"
    ));
    assert!(!is_mcp_config_error("unrelated network timeout"));
}

/// Unreadable active config layers (oversized >1 MiB, invalid TOML, or
/// permission denied) mark `has_unreadable_layer = true` so Droppen aliases
/// every extra server to `<id>-droppen` while emitting `enabled=false` ONLY
/// for positively detected collisions (never for unknown entries).
#[test]
fn discover_existing_codex_mcp_marks_unreadable_layers_and_aliases_without_disabling_unknowns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path();
    let paths = Paths::new(home.to_path_buf());
    std::fs::create_dir_all(home.join(".codex")).expect("user codex");

    // Oversized (>1 MiB) trusted project `.codex/config.toml` alongside three
    // readable global collisions (`syn-http`, `syn-stdio`, `flt-codex`).
    let proj_big = home.join("proj-big");
    std::fs::create_dir_all(proj_big.join(".git")).expect("git");
    std::fs::create_dir_all(proj_big.join(".codex")).expect("proj codex");
    let mut big_toml = String::from("[mcp_servers.flt-all]\nurl = \"http://127.0.0.1:9999/mcp\"\n");
    big_toml.push_str(&"# padding line for >1 MiB config\n".repeat(40_000));
    assert!(big_toml.len() > 1024 * 1024);
    std::fs::write(proj_big.join(".codex/config.toml"), big_toml).expect("big config");

    // Invalid TOML project config.
    let proj_bad = home.join("proj-bad");
    std::fs::create_dir_all(proj_bad.join(".git")).expect("git");
    std::fs::create_dir_all(proj_bad.join(".codex")).expect("proj bad codex");
    std::fs::write(proj_bad.join(".codex/config.toml"), "[[[broken toml").expect("broken toml");

    std::fs::write(
        home.join(".codex/config.toml"),
        format!(
            r#"
[projects."{}"]
trust_level = "trusted"

[projects."{}"]
trust_level = "trusted"

[mcp_servers.syn-http]
url = "http://127.0.0.1:1/a"

[mcp_servers.syn-stdio]
command = "/bin/echo"

[mcp_servers.flt-codex]
command = "/bin/echo"
"#,
            proj_big.display(),
            proj_bad.display(),
        ),
    )
    .expect("user config");

    let found_big = discover_existing_codex_mcp(&paths, &Env::new(), &proj_big);
    assert!(found_big.has_unreadable_layer, "oversized project layer must set has_unreadable_layer");
    assert!(found_big.global.contains("syn-http"));
    assert!(found_big.global.contains("syn-stdio"));
    assert!(found_big.global.contains("flt-codex"));
    assert!(!found_big.project.contains("flt-all"));

    let servers = vec![
        sample_server("syn-http", "rhm1.1"),
        sample_server("syn-stdio", "rhm1.2"),
        sample_server("flt-codex", "rhm1.3"),
        sample_server("flt-all", "rhm1.4"),
    ];
    let reserved = HashSet::from(["droppen_agents".to_string(), "droppen-agents".to_string()]);
    let resolved = resolve_codex_mounts(servers, &found_big, &reserved, false);
    let by_id = |id: &str| resolved.iter().find(|r| r.server.name == id).expect(id);

    for known in ["syn-http", "syn-stdio", "flt-codex"] {
        let r = by_id(known);
        assert_eq!(r.disable, DisableScope::Global, "{known} must stay disabled globally");
        assert_eq!(r.mount_key, format!("{known}-droppen"));
    }
    let unknown = by_id("flt-all");
    assert_eq!(unknown.disable, DisableScope::None, "unknown entry must NOT emit enabled=false");
    assert_eq!(
        unknown.mount_key, "flt-all-droppen",
        "unreadable layer must alias unmatched servers to <id>-droppen"
    );

    let found_bad = discover_existing_codex_mcp(&paths, &Env::new(), &proj_bad);
    assert!(found_bad.has_unreadable_layer, "invalid TOML layer must set has_unreadable_layer");

    // Clean directory with no unreadable layers leaves `has_unreadable_layer == false`.
    let clean_dir = home.join("clean-dir");
    std::fs::create_dir_all(&clean_dir).expect("clean dir");
    let found_clean = discover_existing_codex_mcp(&paths, &Env::new(), &clean_dir);
    assert!(!found_clean.has_unreadable_layer);
}

/// Stage 1 fallback (`Normal` -> `AliasAll`): when Codex rejects canonical
/// `mcp_servers.flt-all={...}` and misleadingly names an innocent disabled
/// global key (`mcp_servers.syn-http`) in its stderr/error, Droppen ignores
/// Codex's reported key, keeps `syn-http` disabled + aliased, aliases `flt-all`
/// to `flt-all-droppen`, and starts cleanly on BOTH `thread/start` and
/// `thread/resume` without dropping any server.
#[tokio::test]
async fn codex_fallback_stage1_aliases_unmatched_servers_without_dropping_innocent_global_collisions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::create_dir_all(dir.path().join(".codex")).expect("user codex");
    std::fs::write(
        dir.path().join(".codex/config.toml"),
        "[mcp_servers.syn-http]\nurl = \"http://127.0.0.1:9/user\"\n",
    )
    .expect("user config");

    let deco = Arc::new(MultiExtraDecoration {
        ids: vec!["syn-http".into(), "flt-all".into()],
        counter: AtomicUsize::new(0),
    });
    let (_guard, registry) = fake_codex_registry_with_decoration(dir.path(), "default", deco);
    let fake_py = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fake_codex.py");
    let wrapper = dir.path().join("bin/codex");
    // Reproduce Codex 0.177.4's exact failure mode: when unaliased `mcp_servers.flt-all={`
    // is passed alongside `-c mcp_servers.syn-http.enabled=false`, exit 1 naming the
    // INNOCENT `mcp_servers.syn-http` on stderr!
    std::fs::write(
        &wrapper,
        format!(
            r#"#!/usr/bin/env python3
import os, sys
if any(a.startswith("mcp_servers.flt-all={{") for a in sys.argv):
    sys.stderr.write("Error: invalid transport in mcp_servers.syn-http\n")
    sys.stderr.flush()
    sys.exit(1)
os.execv(sys.executable, [sys.executable, "{fake_py}"] + sys.argv[1:])
"#
        ),
    )
    .expect("write stage1 fallback wrapper");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    let providers = codex_only(&registry);
    let runs = codex(&providers).clone();
    runs.set_retire_graces(Duration::from_millis(200), Duration::from_millis(200));

    // 1. thread/start hits Stage 1 fallback -> both syn-http-droppen and flt-all-droppen mounted!
    let session_id = providers
        .provider::<Codex>()
        .expect("Codex")
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: work.to_str().unwrap(),
                text: "stage1 start",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("session must start via Stage 1 alias-all fallback");

    for _ in 0..200 {
        if runs.codex_handle(&session_id).is_some_and(|h| h.state().phase == Phase::Idle) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let read_argv = || -> Vec<String> {
        std::fs::read(work.join("codex-argv.bin"))
            .expect("argv")
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect()
    };
    let argv = read_argv();
    assert!(
        argv.iter().any(|a| a == "mcp_servers.syn-http.enabled=false"),
        "known global collision must remain disabled: {argv:?}"
    );
    assert!(
        argv.iter().any(|a| a.starts_with("mcp_servers.syn-http-droppen={command=")),
        "innocent server must NOT be dropped: {argv:?}"
    );
    assert!(
        argv.iter().any(|a| a.starts_with("mcp_servers.flt-all-droppen={command=")),
        "unmatched server must be aliased in Stage 1: {argv:?}"
    );
    assert!(
        !argv.iter().any(|a| a == "mcp_servers.flt-all.enabled=false"),
        "unknown server must NOT emit enabled=false: {argv:?}"
    );

    // 2. Retire idle app-server and verify `thread/resume` applies the exact same Stage 1 fallback!
    runs.set_idle_override(Some(Some(Duration::from_millis(40))));
    for _ in 0..200 {
        if runs.codex_handle(&session_id).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    runs.set_idle_override(Some(None));
    let _ = std::fs::remove_file(work.join("codex-argv.bin"));

    providers
        .provider::<Codex>()
        .expect("Codex")
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                cwd: Some(work.to_str().unwrap()),
                text: "stage1 resume",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("thread/resume must also succeed via Stage 1 alias-all fallback");

    for _ in 0..200 {
        if runs.codex_handle(&session_id).is_some_and(|h| h.state().phase == Phase::Idle) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let resume_argv = read_argv();
    assert!(resume_argv.iter().any(|a| a == "mcp_servers.syn-http.enabled=false"));
    assert!(resume_argv.iter().any(|a| a.starts_with("mcp_servers.syn-http-droppen={command=")));
    assert!(resume_argv.iter().any(|a| a.starts_with("mcp_servers.flt-all-droppen={command=")));

    let _ = runs.archive_codex(providers.gate(), &session_id).await;
}

/// Stage 2 fallback (`Normal` -> `AliasAll` -> `SkipAllExtra`): when even
/// `AliasAll` fails with an `mcp_servers.*` config error, Droppen drops ALL
/// extra MCP servers and ALL `enabled=false` overrides so the session starts.
#[tokio::test]
async fn codex_fallback_stage2_drops_all_extra_and_disables_when_alias_all_still_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::create_dir_all(dir.path().join(".codex")).expect("user codex");
    std::fs::write(
        dir.path().join(".codex/config.toml"),
        "[mcp_servers.syn-http]\nurl = \"http://127.0.0.1:9/user\"\n",
    )
    .expect("user config");

    let deco = Arc::new(MultiExtraDecoration {
        ids: vec!["syn-http".into(), "other-srv".into()],
        counter: AtomicUsize::new(0),
    });
    let (_guard, registry) = fake_codex_registry_with_decoration(dir.path(), "default", deco);
    let fake_py = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fake_codex.py");
    let wrapper = dir.path().join("bin/codex");
    // Reject ANY invocation carrying `mcp_servers.` (forces Normal -> AliasAll -> SkipAllExtra).
    std::fs::write(
        &wrapper,
        format!(
            r#"#!/usr/bin/env python3
import json, os, sys
if any("mcp_servers." in a for a in sys.argv):
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        msg = json.loads(line)
        m = msg.get("method")
        rid = msg.get("id")
        if m == "initialize":
            sys.stdout.write(json.dumps({{"id": rid, "result": {{}}}}) + "\n")
            sys.stdout.flush()
        elif m in ("thread/start", "thread/resume"):
            sys.stdout.write(json.dumps({{"id": rid, "error": {{"code": -32602, "message": "failed to load configuration: invalid transport in mcp_servers.syn-http"}}}}) + "\n")
            sys.stdout.flush()
            sys.exit(0)
    sys.exit(0)
os.execv(sys.executable, [sys.executable, "{fake_py}"] + sys.argv[1:])
"#
        ),
    )
    .expect("write stage2 fallback wrapper");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    let providers = codex_only(&registry);
    let runs = codex(&providers).clone();
    runs.set_retire_graces(Duration::from_millis(200), Duration::from_millis(200));

    let session_id = providers
        .provider::<Codex>()
        .expect("Codex")
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: work.to_str().unwrap(),
                text: "stage2 start",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("session must start cleanly via Stage 2 drop-all fallback");

    for _ in 0..200 {
        if runs.codex_handle(&session_id).is_some_and(|h| h.state().phase == Phase::Idle) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let argv: Vec<String> = std::fs::read(work.join("codex-argv.bin"))
        .expect("argv")
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    assert!(
        argv.iter().all(|a| !a.contains("mcp_servers.")),
        "Stage 2 must omit all extra MCP servers and all enabled=false overrides: {argv:?}"
    );

    let _ = runs.archive_codex(providers.gate(), &session_id).await;
}
