use super::*;
use droppen_auth::{Auth, LoopbackCredentials};
use droppen_http::config::AuthSettings;
use droppen_http::identity::AuthIdentity;
use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;

fn auth(disabled: bool) -> (tempfile::TempDir, Arc<Auth>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "unittest");
    let instance = InstanceDirs::new(&paths.data_dir(), "unittest").expect("instance");
    let auth = Auth::new(&paths, &instance, &AuthSettings::default(), disabled, LoopbackCredentials::none());
    (dir, auth)
}

#[test]
fn require_primary_refuses_scoped_grants_plugins_agent_sync_and_missing_identity() {
    let (_dir, guarded) = auth(false);
    let (_dir2, open) = auth(true);

    let user = McpCaller {
        identity: Some(AuthIdentity {
            username: "ada".into(),
            token_sha256: Some("abc".into()),
        }),
        has_scoped_grant: false,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };
    assert!(user.require_primary(&guarded).is_ok());
    assert_eq!(user.audit_ref(), "user:ada");

    let owner = McpCaller {
        identity: Some(AuthIdentity {
            username: droppen_auth::LOCAL_OWNER.into(),
            token_sha256: Some("def".into()),
        }),
        has_scoped_grant: false,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };
    assert!(owner.require_primary(&guarded).is_ok());
    assert_eq!(owner.audit_ref(), "local:owner");

    let scoped_grant = McpCaller {
        identity: None,
        has_scoped_grant: true,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };
    assert_eq!(scoped_grant.require_primary(&guarded).unwrap_err().status(), StatusCode::FORBIDDEN);
    assert_eq!(scoped_grant.require_primary(&open).unwrap_err().status(), StatusCode::FORBIDDEN);

    let scoped_bearer = McpCaller {
        identity: None,
        has_scoped_grant: false,
        has_plugin_caller: false,
        has_scoped_bearer: true,
    };
    assert_eq!(scoped_bearer.require_primary(&guarded).unwrap_err().status(), StatusCode::FORBIDDEN);
    assert_eq!(scoped_bearer.require_primary(&open).unwrap_err().status(), StatusCode::FORBIDDEN);

    let plugin = McpCaller {
        identity: Some(AuthIdentity {
            username: "cloud:d-1".into(),
            token_sha256: None,
        }),
        has_scoped_grant: false,
        has_plugin_caller: true,
        has_scoped_bearer: false,
    };
    assert_eq!(plugin.require_primary(&guarded).unwrap_err().status(), StatusCode::FORBIDDEN);
    assert_eq!(plugin.require_primary(&open).unwrap_err().status(), StatusCode::FORBIDDEN);

    let agent_sync = McpCaller {
        identity: Some(AuthIdentity {
            username: "cloud:agent-sync".into(),
            token_sha256: None,
        }),
        has_scoped_grant: false,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };
    assert_eq!(agent_sync.require_primary(&guarded).unwrap_err().status(), StatusCode::FORBIDDEN);

    let anon = McpCaller {
        identity: None,
        has_scoped_grant: false,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };
    assert_eq!(anon.require_primary(&guarded).unwrap_err().status(), StatusCode::FORBIDDEN);
    assert!(anon.require_primary(&open).is_ok());
}

/// Direct handler-level defense-in-depth test (bypassing `droppen_auth::guard`):
/// every mutation/check handler refuses scoped grants, scoped bearers,
/// plugins, `cloud:agent-sync`, and missing identity with `403`, and
/// `list_mcp_servers` strips `args` (keeping `argsCount`) for `cloud:` callers.
#[tokio::test]
async fn handlers_enforce_primary_credentials_directly_without_guard_and_filter_use_args() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_paths, drive) = crate::fake::drive(dir.path());
    let state = McpState { drive: drive.clone() };

    let primary = McpCaller {
        identity: Some(AuthIdentity {
            username: "ada".into(),
            token_sha256: Some("tok".into()),
        }),
        has_scoped_grant: false,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };
    let scoped = McpCaller {
        identity: None,
        has_scoped_grant: true,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };
    let cloud_use = McpCaller {
        identity: Some(AuthIdentity {
            username: "cloud:dev-1".into(),
            token_sha256: None,
        }),
        has_scoped_grant: false,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };
    let agent_sync = McpCaller {
        identity: Some(AuthIdentity {
            username: "cloud:agent-sync".into(),
            token_sha256: None,
        }),
        has_scoped_grant: false,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };

    // Primary creates a stdio server with args.
    let body = McpServerUpdate {
        transport: Some(McpTransport::Stdio).into(),
        command: Some("example-bin".into()).into(),
        args: Some(vec!["--token".into(), "example-arg-aaaaaaaa".into()]).into(),
        ..Default::default()
    };
    let created = put_mcp_server(
        State(state.clone()),
        primary.clone(),
        ApiPath("example-stdio".into()),
        ApiJson(body.clone()),
    )
    .await
    .expect("primary put ok")
    .0;
    assert_eq!(created.args.0.as_ref().map(Vec::len), Some(2));
    assert_eq!(created.args_count.0, Some(2));

    // Scoped caller directly invoking EVERY handler gets 403 even without guard.
    assert_eq!(
        list_mcp_servers(State(state.clone()), scoped.clone()).await.unwrap_err().status(),
        StatusCode::FORBIDDEN
    );
    for bad in [scoped.clone(), agent_sync.clone()] {
        assert_eq!(
            put_mcp_server(State(state.clone()), bad.clone(), ApiPath("example-stdio".into()), ApiJson(body.clone()))
                .await
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            delete_mcp_server(State(state.clone()), bad.clone(), ApiPath("example-stdio".into()))
                .await
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            check_mcp_server(State(state.clone()), bad.clone(), ApiPath("example-stdio".into()))
                .await
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            last_mcp_server_check(State(state.clone()), bad.clone(), ApiPath("example-stdio".into()))
                .await
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            list_mcp_import_candidates(State(state.clone()), bad.clone())
                .await
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );
        let import_req = McpImportRequest {
            items: vec![crate::mcp::import::McpImportItemRequest {
                source: droppen_instance::paths::ClaudeRoot::Local,
                raw_name: "example".into(),
                id: None.into(),
                name: None.into(),
                enabled: None.into(),
                agents: None.into(),
                overwrite: false,
            }],
            run_check: Some(false).into(),
        };
        assert_eq!(
            import_mcp_servers(State(state.clone()), bad, ApiJson(import_req))
                .await
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );
    }

    // Primary list keeps args + argsCount; Use-class cloud caller gets argsCount only (args omitted).
    let primary_list = list_mcp_servers(State(state.clone()), primary).await.expect("primary list").0;
    assert_eq!(primary_list.servers[0].args.0.as_ref().map(Vec::len), Some(2));
    assert_eq!(primary_list.servers[0].args_count.0, Some(2));

    let cloud_list = list_mcp_servers(State(state.clone()), cloud_use.clone()).await.expect("cloud list").0;
    assert_eq!(cloud_list.servers[0].args.0, None, "cloud Use device must not receive raw args");
    assert_eq!(cloud_list.servers[0].args_count.0, Some(2));

    // L-c: nor does a cloud device's own PUT echo them.
    let cloud_put = put_mcp_server(State(state.clone()), cloud_use.clone(), ApiPath("example-stdio".into()), ApiJson(body))
        .await
        .expect("cloud put ok")
        .0;
    assert_eq!(cloud_put.args.0, None, "a PUT over the cloud bridge must not echo raw args");
    assert_eq!(cloud_put.args_count.0, Some(2));

    // Cloud import also returns `info_for_use()` (argsCount without raw args).
    std::fs::write(
        dir.path().join(".claude.json"),
        serde_json::to_string(&serde_json::json!({
            "mcpServers": {
                "cloud-stdio": {
                    "command": "example-bin",
                    "args": ["--secret", "cloud-arg-dddddddd"]
                }
            }
        }))
        .expect("encode"),
    )
    .expect("write .claude.json");
    let cloud_import = import_mcp_servers(
        State(state),
        cloud_use,
        ApiJson(McpImportRequest {
            items: vec![crate::mcp::import::McpImportItemRequest {
                source: droppen_instance::paths::ClaudeRoot::Local,
                raw_name: "cloud-stdio".into(),
                id: None.into(),
                name: None.into(),
                enabled: None.into(),
                agents: None.into(),
                overwrite: false,
            }],
            run_check: Some(false).into(),
        }),
    )
    .await
    .expect("cloud import ok")
    .0;
    let imported_srv = cloud_import.results[0].server.as_ref().expect("imported server");
    assert_eq!(imported_srv.args.0, None, "cloud import must not echo raw args");
    assert_eq!(imported_srv.args_count.0, Some(2));
}

/// #785 r6: the check route checks a server on this computer by the
/// client with no proxy, though the environment names one, as its client
/// would not reach it and would hand the proxy its credentials.
#[tokio::test]
async fn the_check_route_reaches_a_server_on_this_computer_without_the_proxy() {
    use crate::mcp::behind_a_proxy;
    use crate::mcp::store::McpHeaderInput;
    if let Some(seen) = behind_a_proxy::rerun("mcp::routes::tests::the_check_route_reaches_a_server_on_this_computer_without_the_proxy") {
        assert!(
            seen.iter().all(|request| !request.contains("127.0.0.1") && !request.contains("eeeeeeee")),
            "nothing for this computer reached the proxy: {seen:?}"
        );
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (_paths, drive) = crate::fake::drive(dir.path());
    let state = McpState { drive: drive.clone() };
    let primary = McpCaller {
        identity: Some(AuthIdentity {
            username: "ada".into(),
            token_sha256: Some("tok".into()),
        }),
        has_scoped_grant: false,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };
    let body = McpServerUpdate {
        transport: Some(McpTransport::Http).into(),
        url: Some(behind_a_proxy::example_server().await).into(),
        headers: Some(vec![McpHeaderInput {
            name: "Authorization".into(),
            value: "Bearer example-route-eeeeeeee".into(),
        }])
        .into(),
        ..Default::default()
    };
    put_mcp_server(State(state.clone()), primary.clone(), ApiPath("example-memory".into()), ApiJson(body))
        .await
        .expect("stored");
    let checked = check_mcp_server(State(state), primary, ApiPath("example-memory".into()))
        .await
        .expect("checked")
        .0;
    assert_eq!(checked.state, McpServerCheckState::Ready, "{checked:?}");
    behind_a_proxy::done();
}

#[test]
fn only_a_change_of_what_sessions_are_given_renews_them() {
    let server = |enabled: bool, transport: McpTransport, agents: &[&str]| McpServer {
        id: "example-memory".into(),
        name: "example-memory".into(),
        enabled,
        transport,
        agents: agents.iter().map(|agent| (*agent).to_string()).collect(),
        url: "https://mcp.example.test/mcp".into(),
        headers: Vec::new(),
        command: String::new(),
        args: Vec::new(),
        env: Vec::new(),
        timeout_secs: None,
        last_check: None,
        generation: "gen-1".into(),
        created_at: String::new(),
        updated_at: String::new(),
    };
    let on = server(true, McpTransport::Http, &[]);
    let off = server(false, McpTransport::Http, &[]);
    let only_a = server(true, McpTransport::Http, &["agent-a"]);
    let only_b = server(true, McpTransport::Http, &["agent-b"]);
    let local = server(true, McpTransport::Stdio, &[]);

    assert_eq!(attachment_change(None, Some(&on)), Some(vec![]), "created: every agent");
    assert_eq!(attachment_change(Some(&on), None), Some(vec![]), "deleted: every agent");
    assert_eq!(attachment_change(Some(&on), Some(&off)), Some(vec![]), "disabled");
    assert_eq!(attachment_change(Some(&off), Some(&off)), None);
    assert_eq!(attachment_change(None, Some(&only_a)), Some(vec!["agent-a".to_string()]));
    assert_eq!(
        attachment_change(Some(&only_a), Some(&only_b)),
        Some(vec!["agent-a".to_string(), "agent-b".to_string()]),
        "both the agent that loses it and the one that gains it"
    );
    assert_eq!(attachment_change(Some(&only_a), Some(&on)), Some(vec![]));
    let mut moved = on.clone();
    moved.url = "https://other.example.test/mcp".into();
    assert_eq!(attachment_change(Some(&on), Some(&moved)), None, "a new URL is picked up by the proxy");
    assert_eq!(attachment_change(None, Some(&local)), Some(vec![]), "a stdio server is attached too");
    assert_eq!(
        attachment_change(Some(&local), Some(&on)),
        None,
        "the same bridge reaches it over either transport: the proxy follows"
    );
}

/// r1 M4: a change or a removal of a server waits while a process of it
/// starts (which holds the server, as here), so the start reads the
/// server either before the change or after it, never in between.
#[cfg(unix)]
#[tokio::test]
async fn a_change_waits_for_a_start_in_progress() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_paths, drive) = crate::fake::drive(dir.path());
    let state = McpState { drive: drive.clone() };
    let script = crate::mcp::host::test_support::write(dir.path());
    let create = McpServerUpdate {
        transport: Some(McpTransport::Stdio).into(),
        command: Some(script.to_string_lossy().into_owned()).into(),
        ..Default::default()
    };
    put_mcp_server(
        State(state.clone()),
        McpCaller::primary(),
        ApiPath("example-local".into()),
        ApiJson(create),
    )
    .await
    .expect("created");
    let name = drive.mcp.store().get("example-local").expect("server").name;

    let starting = drive.mcp.stdio().changing("example-local").await;
    let rename = McpServerUpdate {
        name: Some("Renamed".into()).into(),
        ..Default::default()
    };
    let change = tokio::spawn(put_mcp_server(
        State(state.clone()),
        McpCaller::primary(),
        ApiPath("example-local".into()),
        ApiJson(rename),
    ));
    let removal = tokio::spawn(delete_mcp_server(
        State(state.clone()),
        McpCaller::primary(),
        ApiPath("example-local".into()),
    ));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!change.is_finished() && !removal.is_finished(), "both wait");
    assert_eq!(drive.mcp.store().get("example-local").expect("server").name, name, "nothing changed yet");
    drop(starting);
    change.await.expect("joined").expect("changed");
    removal.await.expect("joined").expect("removed");
    assert!(drive.mcp.store().get("example-local").is_none());
}

/// A hosted process runs the server as it was started: a change of what
/// it runs (command, arguments, environment), disabling it or removing it
/// ends its processes; a new name does not.
#[cfg(unix)]
#[tokio::test]
async fn changing_what_a_stdio_server_runs_ends_its_processes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_paths, drive) = crate::fake::drive(dir.path());
    let state = McpState { drive: drive.clone() };
    let primary = McpCaller {
        identity: Some(AuthIdentity {
            username: "ada".into(),
            token_sha256: Some("tok".into()),
        }),
        has_scoped_grant: false,
        has_plugin_caller: false,
        has_scoped_bearer: false,
    };
    let script = crate::mcp::host::test_support::write(dir.path());
    let put = |body: McpServerUpdate| put_mcp_server(State(state.clone()), primary.clone(), ApiPath("example-local".into()), ApiJson(body));
    put(McpServerUpdate {
        transport: Some(McpTransport::Stdio).into(),
        command: Some(script.to_string_lossy().into_owned()).into(),
        env: Some("EXAMPLE_TOKEN=example-route-aaaaaaaa".into()).into(),
        ..Default::default()
    })
    .await
    .expect("created");
    let lease = crate::mcp::lease::Lease::new(&drive.paths, droppen_sessions::Source::Acp, "sess-1");
    let hosts = drive.mcp.stdio();
    let start = || async {
        let server = drive.mcp.store().get("example-local").expect("server");
        hosts
            .start(&server, || drive.mcp.store().get("example-local"), "acp/sess-1", lease.nonce())
            .await
            .expect("started")
    };
    // Stopped at once for its clients; gone once its group is.
    let ended = |one: std::sync::Arc<crate::mcp::host::Hosted>| async move {
        assert!(hosts.get(one.sid()).is_none(), "stopped");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while hosts.len() > 0 {
            assert!(std::time::Instant::now() < deadline, "its group to go");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };

    let one = start().await;
    put(McpServerUpdate {
        name: Some("Renamed".into()).into(),
        ..Default::default()
    })
    .await
    .expect("renamed");
    assert!(hosts.get(one.sid()).is_some(), "a new name runs the same");
    put(McpServerUpdate {
        env: Some("EXAMPLE_TOKEN=example-route-bbbbbbbb".into()).into(),
        ..Default::default()
    })
    .await
    .expect("new environment");
    ended(one).await;

    let one = start().await;
    put(McpServerUpdate {
        enabled: Some(false).into(),
        ..Default::default()
    })
    .await
    .expect("disabled");
    ended(one).await;

    put(McpServerUpdate {
        enabled: Some(true).into(),
        ..Default::default()
    })
    .await
    .expect("enabled");
    let one = start().await;
    delete_mcp_server(State(state.clone()), primary.clone(), ApiPath("example-local".into()))
        .await
        .expect("removed");
    ended(one).await;
}
