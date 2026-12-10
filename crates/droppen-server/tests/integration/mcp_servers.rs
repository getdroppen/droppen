//! Integration tests for instance-scoped extra MCP servers (`/api/mcp-servers*`):
//! CRUD + patch semantics, credential non-echo, primary-credential enforcement
//! (403 for session/agent capability tokens), secret-free audit logging,
//! HTTP/stdio connectivity checks with exact-value redaction, and per-instance
//! isolation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gotcha::axum::http::{HeaderMap, StatusCode};
use gotcha::axum::response::IntoResponse;
use gotcha::axum::routing::post;
use gotcha::axum::{Json, Router};
use serde_json::{json, Value};

use droppen_instance::instance::DEFAULT_INSTANCE;
use droppen_sessions::Source;

use crate::common;

const PASSWORD: &str = "correct horse battery";

async fn seed_user(home: &std::path::Path, username: &str) {
    common::seed_user(home, username, PASSWORD).await;
}

async fn login(server: &common::TestServer, username: &str) -> String {
    common::login_token(server, username, PASSWORD).await
}

async fn req_with_token(
    server: &common::TestServer,
    method: &str,
    path: &str,
    token: &str,
    body: Option<&Value>,
) -> (u16, String) {
    let auth = format!("Bearer {token}");
    match body {
        Some(value) => {
            let encoded = serde_json::to_vec(value).expect("encode");
            server
                .request(
                    method,
                    path,
                    &[("Content-Type", "application/json"), ("Authorization", &auth)],
                    &encoded,
                )
                .await
        }
        None => server.request(method, path, &[("Authorization", &auth)], &[]).await,
    }
}

/// Primary user credentials can create, patch, list, and delete both `http` and
/// `stdio` MCP servers; responses echo only `headerNames`/`envNames`; and every
/// mutation writes an `agent_audit_log` row containing zero credential values.
#[tokio::test]
async fn crud_patch_never_echoes_credentials_and_writes_secret_free_audit_log() {
    let home = tempfile::tempdir().expect("tempdir");
    seed_user(home.path(), "ada").await;
    let server = common::TestServer::start_guarded_at(home.path(), None).await;
    let token = login(&server, "ada").await;

    let http_secret = "example-mcp-aaaaaaaa";
    let http_api_key = "example-key-bbbbbbbb";
    let url_query_secret = "example-qry-cccccccc";
    // A percent-encoded query value: neither its encoded nor decoded form may echo.
    let encoded_query_secret = "example%2Fsig%2Fhhhhhhhh";
    let decoded_query_secret = "example/sig/hhhhhhhh";
    let stdio_secret = "example-env-dddddddd";

    // Create HTTP MCP server.
    let (status, body) = req_with_token(
        &server,
        "PUT",
        "/api/mcp-servers/example-memory",
        &token,
        Some(&json!({
            "name": "Example Memory",
            "transport": "http",
            "url": format!("https://mcp.example.test/v1/mcp?api_key={url_query_secret}&sig={encoded_query_secret}"),
            "headers": [
                { "name": "Authorization", "value": format!("Bearer {http_secret}") },
                { "name": "X-Api-Key", "value": http_api_key }
            ],
            "agents": ["agy"],
            "timeoutSecs": 45
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(http_secret), "PUT response leaked Authorization value: {body}");
    assert!(!body.contains(http_api_key), "PUT response leaked X-Api-Key value: {body}");
    assert!(!body.contains(url_query_secret), "PUT response leaked URL query secret: {body}");
    assert!(!body.contains(encoded_query_secret), "PUT response leaked encoded query secret: {body}");
    assert!(!body.contains(decoded_query_secret), "PUT response leaked decoded query secret: {body}");
    let created_http: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(created_http["id"], "example-memory");
    assert_eq!(created_http["enabled"], true);
    assert_eq!(created_http["transport"], "http");
    assert_eq!(
        created_http["url"],
        "https://mcp.example.test/v1/mcp?api_key=[redacted]&sig=[redacted]",
        "PUT response must mask URL query values while keeping param names"
    );
    assert_eq!(created_http["headerNames"], json!(["Authorization", "X-Api-Key"]));
    assert_eq!(created_http["envNames"], json!([]));
    assert_eq!(created_http["timeoutSecs"], 45);

    // Explicit `null` on credential patch fields (`headers`, `url`, `env`) returns 400 (never silently keeps old value).
    for null_patch in [json!({ "headers": null }), json!({ "url": null }), json!({ "env": null })] {
        let (status, err_body) =
            req_with_token(&server, "PUT", "/api/mcp-servers/example-memory", &token, Some(&null_patch)).await;
        assert_eq!(status, 400, "explicit null {null_patch} must return 400: {err_body}");
    }

    // N3: saving back the masked URL the API showed keeps the saved query
    // credentials; a mask with no saved value behind it is a 400.
    let shown = created_http["url"].as_str().expect("url").to_string();
    let (status, body) =
        req_with_token(&server, "PUT", "/api/mcp-servers/example-memory", &token, Some(&json!({ "url": shown }))).await;
    assert_eq!(status, 200, "{body}");
    let saved_url = || droppen_drive::mcp::store::McpServerStore::of(&server.paths).get("example-memory").expect("server").url;
    assert_eq!(
        saved_url(),
        format!("https://mcp.example.test/v1/mcp?api_key={url_query_secret}&sig={encoded_query_secret}"),
        "the masked values stand for the saved ones"
    );
    let (status, err_body) = req_with_token(
        &server,
        "PUT",
        "/api/mcp-servers/example-memory",
        &token,
        Some(&json!({ "url": "https://mcp.example.test/v1/mcp?api_key=[redacted]&token=[redacted]" })),
    )
    .await;
    assert_eq!(status, 400, "{err_body}");
    assert!(!err_body.contains(url_query_secret), "{err_body}");
    assert!(saved_url().contains(encoded_query_secret), "a refused PUT saves nothing");

    // Patch semantics: toggle enabled without resending headers -> headers survive.
    let (status, body) = req_with_token(
        &server,
        "PUT",
        "/api/mcp-servers/example-memory",
        &token,
        Some(&json!({ "enabled": false, "name": "Example Memory Paused" })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let patched_http: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(patched_http["enabled"], false);
    assert_eq!(patched_http["name"], "Example Memory Paused");
    assert_eq!(patched_http["headerNames"], json!(["Authorization", "X-Api-Key"]));
    assert!(!body.contains(http_secret));

    // Create stdio MCP server.
    let (status, body) = req_with_token(
        &server,
        "PUT",
        "/api/mcp-servers/example-local",
        &token,
        Some(&json!({
            "transport": "stdio",
            "command": "/usr/local/bin/example-mcp",
            "args": ["--stdio"],
            "env": format!("EXAMPLE_TOKEN={stdio_secret}\nMODE=readonly")
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(stdio_secret), "PUT response leaked stdio env value: {body}");
    let created_stdio: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(created_stdio["transport"], "stdio");
    assert_eq!(created_stdio["args"], json!(["--stdio"]));
    assert_eq!(created_stdio["argsCount"], 1);
    assert_eq!(created_stdio["envNames"], json!(["EXAMPLE_TOKEN", "MODE"]));
    assert_eq!(created_stdio["headerNames"], json!([]));

    // Reserved name is rejected with 400.
    let (status, _) = req_with_token(
        &server,
        "PUT",
        "/api/mcp-servers/droppen-agents",
        &token,
        Some(&json!({ "transport": "http", "url": "https://mcp.example.test/mcp" })),
    )
    .await;
    assert_eq!(status, 400);

    // List never echoes header, env, or URL query values.
    let (status, body) = req_with_token(&server, "GET", "/api/mcp-servers", &token, None).await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(http_secret), "GET list leaked http secret: {body}");
    assert!(!body.contains(http_api_key), "GET list leaked api key: {body}");
    assert!(!body.contains(url_query_secret), "GET list leaked URL query secret: {body}");
    assert!(!body.contains(encoded_query_secret), "GET list leaked encoded query secret: {body}");
    assert!(!body.contains(decoded_query_secret), "GET list leaked decoded query secret: {body}");
    assert!(!body.contains(stdio_secret), "GET list leaked stdio secret: {body}");
    let list: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(list["servers"].as_array().expect("servers").len(), 2);

    // Unparseable future row returns 409 Conflict instead of being overwritten.
    let db = droppen_instance::db::at(server.paths.instance_db());
    db.put_mcp_server_row("future-mcp", r#"{"transport":"future","url":"https://mcp.example.test"}"#)
        .expect("seed future row");
    let (status, body) = req_with_token(
        &server,
        "PUT",
        "/api/mcp-servers/future-mcp",
        &token,
        Some(&json!({ "transport": "http", "url": "https://mcp.example.test/mcp" })),
    )
    .await;
    assert_eq!(status, 409, "unparseable row must return 409 Conflict: {body}");
    db.delete_mcp_server_row("future-mcp").expect("cleanup future row");

    // Delete both servers; deleting twice returns 404.
    let (status, _) = req_with_token(&server, "DELETE", "/api/mcp-servers/example-memory", &token, None).await;
    assert_eq!(status, 200);
    let (status, _) = req_with_token(&server, "DELETE", "/api/mcp-servers/example-memory", &token, None).await;
    assert_eq!(status, 404);
    let (status, _) = req_with_token(&server, "DELETE", "/api/mcp-servers/example-local", &token, None).await;
    assert_eq!(status, 200);

    // Audit log recorded create, update (the masked URL saved back), update,
    // create, delete, delete — with zero secrets.
    let db = droppen_instance::db::at(server.paths.instance_db());
    let audits = db.list_agent_audit(None, 50);
    let mcp_audits: Vec<_> = audits
        .iter()
        .filter(|entry| entry.action.starts_with("mcp_server_"))
        .collect();
    assert_eq!(mcp_audits.len(), 6, "expected 6 MCP audit entries: {mcp_audits:?}");
    let actions: Vec<&str> = mcp_audits.iter().map(|e| e.action.as_str()).collect();
    assert!(actions.contains(&"mcp_server_create"), "{actions:?}");
    assert!(actions.contains(&"mcp_server_update"), "{actions:?}");
    assert!(actions.contains(&"mcp_server_delete"), "{actions:?}");
    for entry in &mcp_audits {
        assert_eq!(entry.caller_ref, "user:ada");
        let combined = format!(
            "{} {} {:?} {} {:?} {}",
            entry.caller_ref, entry.action, entry.target_ref, entry.summary, entry.reason, entry.content_sha256
        );
        for secret in [http_secret, http_api_key, url_query_secret, encoded_query_secret, decoded_query_secret, stdio_secret] {
            assert!(!combined.contains(secret), "audit row leaked secret: {combined}");
        }
    }

    server.stop().await;
}

/// Session notify tokens (`rhn1`) and agent-bus tokens (`rha1`) always receive
/// `403` when attempting to configure, delete, check, or list MCP servers —
/// both on a guarded server (`auth.enabled = true`) and on an open server
/// (`auth.enabled = false`).
#[tokio::test]
async fn session_and_agent_tokens_receive_403_for_stdio_and_http_mcp_config() {
    let home = tempfile::tempdir().expect("tempdir");
    seed_user(home.path(), "ada").await;
    let guarded = common::TestServer::start_guarded_at(home.path(), None).await;
    let primary_token = login(&guarded, "ada").await;

    let secret = droppen_notify::notify::store::secret(&guarded.paths)
        .await
        .expect("mint token secret");
    let session_token = droppen_notify::notify::token::mint(&secret, DEFAULT_INSTANCE, "acp/sess-1");
    let agent_token = droppen_drive::agents::token::mint_token_with_secret(&secret, DEFAULT_INSTANCE, Source::Acp, "sess-1");
    let mcp_proxy_token = droppen_drive::mcp::mint_proxy_token_with_secret(
        &secret,
        DEFAULT_INSTANCE,
        droppen_drive::mcp::TokenScope {
            source: Source::Acp,
            session_id: "sess-1",
            agent_id: "agy",
            server_id: "existing-stdio",
            generation: "gen-1",
            nonce: "nonce-1",
        },
    )
    .expect("mint rhm1");

    let stdio_body = json!({
        "transport": "stdio",
        "command": "/bin/echo",
        "args": ["hi"],
        "env": "EXAMPLE_KEY=example-env-eeeeeeee"
    });
    let http_body = json!({
        "transport": "http",
        "url": "https://mcp.example.test/mcp"
    });

    // Unauthenticated and invalid credentials get 401 on a guarded server.
    let (status, _) = guarded.json("PUT", "/api/mcp-servers/example-stdio", &stdio_body).await;
    assert_eq!(status, 401);
    let (status, _) = req_with_token(&guarded, "PUT", "/api/mcp-servers/example-stdio", "not-a-valid-token", Some(&stdio_body)).await;
    assert_eq!(status, 401);

    // Seed one stdio server using the primary user credential so DELETE / check
    // target an existing server as well.
    let (status, body) = req_with_token(&guarded, "PUT", "/api/mcp-servers/existing-stdio", &primary_token, Some(&stdio_body)).await;
    assert_eq!(status, 200, "{body}");

    // Session (`rhn1`), agent (`rha1`), and MCP proxy (`rhm1`) tokens get 403 on
    // every MCP route (create/update stdio & http, delete, check, list, import).
    let import_body = json!({ "items": [{ "source": "local", "rawName": "example" }], "runCheck": false });
    for (label, tok) in [
        ("session rhn1", session_token.as_str()),
        ("agent rha1", agent_token.as_str()),
        ("mcp proxy rhm1", mcp_proxy_token.as_str()),
    ] {
        let (s, b) = req_with_token(&guarded, "PUT", "/api/mcp-servers/new-stdio", tok, Some(&stdio_body)).await;
        assert_eq!(s, 403, "{label} PUT stdio: {b}");
        let (s, b) = req_with_token(&guarded, "PUT", "/api/mcp-servers/new-http", tok, Some(&http_body)).await;
        assert_eq!(s, 403, "{label} PUT http: {b}");
        let (s, b) = req_with_token(&guarded, "DELETE", "/api/mcp-servers/existing-stdio", tok, None).await;
        assert_eq!(s, 403, "{label} DELETE stdio: {b}");
        let (s, b) = req_with_token(&guarded, "POST", "/api/mcp-servers/existing-stdio/check", tok, None).await;
        assert_eq!(s, 403, "{label} POST check stdio: {b}");
        let (s, b) = req_with_token(&guarded, "GET", "/api/mcp-servers/existing-stdio/check", tok, None).await;
        assert_eq!(s, 403, "{label} GET check stdio: {b}");
        let (s, b) = req_with_token(&guarded, "GET", "/api/mcp-servers", tok, None).await;
        assert_eq!(s, 403, "{label} GET list: {b}");
        let (s, b) = req_with_token(&guarded, "GET", "/api/mcp-servers/import/candidates", tok, None).await;
        assert_eq!(s, 403, "{label} GET import/candidates: {b}");
        let (s, b) = req_with_token(&guarded, "POST", "/api/mcp-servers/import/run", tok, Some(&import_body)).await;
        assert_eq!(s, 403, "{label} POST import/run: {b}");
    }

    // Existing server is still untouched.
    let (status, body) = req_with_token(&guarded, "GET", "/api/mcp-servers", &primary_token, None).await;
    assert_eq!(status, 200);
    let list: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(list["servers"].as_array().expect("servers").len(), 1);
    assert_eq!(list["servers"][0]["id"], "existing-stdio");

    guarded.stop().await;

    // Even when auth is switched off (`auth.enabled = false`), session and agent
    // capability tokens still receive 403 on stdio MCP configuration routes.
    let open = common::TestServer::start_at(home.path(), None).await;
    for (label, tok) in [
        ("session rhn1", session_token.as_str()),
        ("agent rha1", agent_token.as_str()),
        ("mcp proxy rhm1", "rhm1.session.token"),
    ] {
        let (s, b) = req_with_token(&open, "PUT", "/api/mcp-servers/open-stdio", tok, Some(&stdio_body)).await;
        assert_eq!(s, 403, "open server {label} PUT stdio: {b}");
        let (s, b) = req_with_token(&open, "DELETE", "/api/mcp-servers/existing-stdio", tok, None).await;
        assert_eq!(s, 403, "open server {label} DELETE stdio: {b}");
        let (s, b) = req_with_token(&open, "POST", "/api/mcp-servers/existing-stdio/check", tok, None).await;
        assert_eq!(s, 403, "open server {label} POST check stdio: {b}");
        let (s, b) = req_with_token(&open, "GET", "/api/mcp-servers/import/candidates", tok, None).await;
        assert_eq!(s, 403, "open server {label} GET import/candidates: {b}");
        let (s, b) = req_with_token(&open, "POST", "/api/mcp-servers/import/run", tok, Some(&import_body)).await;
        assert_eq!(s, 403, "open server {label} POST import/run: {b}");
    }
    open.stop().await;
}

/// Active connectivity checks for both HTTP (JSON/SSE + 401 echo) and stdio
/// (failing stderr echo) scrub exact credential values, and `GET /api/mcp-servers`
/// strips `lastCheck.error` while `GET /api/mcp-servers/{id}/check` exposes it.
#[tokio::test]
async fn check_routes_classify_outcomes_and_redact_reflected_credentials() {
    let fail_auth = Arc::new(AtomicBool::new(false));
    let fail_flag = fail_auth.clone();

    let fake_mcp = Router::new().route(
        "/mcp",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let fail_flag = fail_flag.clone();
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if fail_flag.load(Ordering::Relaxed) {
                    let bare = auth.strip_prefix("Bearer ").unwrap_or(auth);
                    return (
                        StatusCode::UNAUTHORIZED,
                        format!("denied token={bare} full={auth}"),
                    )
                        .into_response();
                }
                match body["method"].as_str().unwrap_or("") {
                    "initialize" => (
                        StatusCode::OK,
                        [("mcp-session-id", "sid-1")],
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "serverInfo": { "name": "example-memory", "version": "1.2.0" },
                                "capabilities": { "tools": {} }
                            }
                        })),
                    )
                        .into_response(),
                    "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                    "tools/list" => {
                        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"recall\"},{\"name\":\"record\"}]}}\n\n";
                        (StatusCode::OK, [("content-type", "text/event-stream")], sse).into_response()
                    }
                    _ => StatusCode::BAD_REQUEST.into_response(),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let mcp_addr = listener.local_addr().expect("addr");
    let mcp_task = tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, fake_mcp).await;
    });

    let server = common::TestServer::start().await;
    let http_secret = "example-mcp-ffffffff";

    let (status, body) = server
        .json(
            "PUT",
            "/api/mcp-servers/example-memory",
            &json!({
                "transport": "http",
                "url": format!("http://{mcp_addr}/mcp"),
                "headers": [{ "name": "Authorization", "value": format!("Bearer {http_secret}") }]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    // Never checked yet -> 404.
    let (status, _) = server.get("/api/mcp-servers/example-memory/check").await;
    assert_eq!(status, 404);

    // Ready check.
    let (status, body) = server.request("POST", "/api/mcp-servers/example-memory/check", &[], &[]).await;
    assert_eq!(status, 200, "{body}");
    let ready: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(ready["state"], "ready");
    assert_eq!(ready["serverName"], "example-memory");
    assert_eq!(ready["toolCount"], 2);
    assert_eq!(ready["toolNames"], json!(["recall", "record"]));

    // Flip upstream to 401 reflecting the Bearer secret -> auth_error + redacted.
    fail_auth.store(true, Ordering::Relaxed);
    let (status, body) = server.request("POST", "/api/mcp-servers/example-memory/check", &[], &[]).await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(http_secret), "POST check leaked reflected secret: {body}");
    let auth_err: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(auth_err["state"], "auth_error");
    assert!(auth_err["error"].as_str().expect("error").contains("[redacted]"), "{body}");

    // List omits lastCheck.error; GET /check includes the redacted error.
    let list: Value = server.get_json("/api/mcp-servers").await;
    assert_eq!(list["servers"][0]["lastCheck"]["state"], "auth_error");
    assert!(list["servers"][0]["lastCheck"].get("error").is_none(), "{list:#}");

    let (status, check_body) = server.get("/api/mcp-servers/example-memory/check").await;
    assert_eq!(status, 200);
    assert!(!check_body.contains(http_secret), "GET check leaked reflected secret: {check_body}");
    let check_json: Value = serde_json::from_str(&check_body).expect("json");
    assert!(check_json["error"].as_str().expect("error").contains("[redacted]"));

    // An unreachable endpoint whose URL carries a percent-encoded query
    // credential: the connection error names neither form of it.
    let encoded = "example%2Fdead%2Fiiiiiiii";
    let (status, body) = server
        .json(
            "PUT",
            "/api/mcp-servers/example-dead",
            &json!({ "transport": "http", "url": format!("http://127.0.0.1:1/mcp?api_key={encoded}") }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = server.request("POST", "/api/mcp-servers/example-dead/check", &[], &[]).await;
    assert_eq!(status, 200, "{body}");
    let dead: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(dead["state"], "unreachable", "{body}");
    assert!(!body.contains(encoded) && !body.contains("example/dead/iiiiiiii"), "check leaked the query credential: {body}");

    // Stdio check redacts env secret echoed on stderr.
    #[cfg(unix)]
    {
        // Read by the shell rather than executed, so no ETXTBSY race.
        let script = server.home.join("fail-mcp.sh");
        std::fs::write(&script, "#!/bin/sh\necho \"fatal: bad token $EXAMPLE_STDIO_KEY\" >&2\nexit 1\n")
            .expect("write script");
        let stdio_secret = "example-env-gggggggg";
        let (status, body) = server
            .json(
                "PUT",
                "/api/mcp-servers/example-stdio",
                &json!({
                    "transport": "stdio",
                    "command": "/bin/sh",
                    "args": [script.to_string_lossy()],
                    "env": format!("EXAMPLE_STDIO_KEY={stdio_secret}")
                }),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        let (status, body) = server.request("POST", "/api/mcp-servers/example-stdio/check", &[], &[]).await;
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains(stdio_secret), "stdio check leaked stderr secret: {body}");
        let stdio_res: Value = serde_json::from_str(&body).expect("json");
        assert_eq!(stdio_res["state"], "failed");
        assert!(stdio_res["error"].as_str().expect("error").contains("[redacted]"), "{body}");

        // L4: check calls write `mcp_server_check` audit entries with id/transport/state only (zero secrets).
        let db = droppen_instance::db::at(server.paths.instance_db());
        let check_audits: Vec<_> = db
            .list_agent_audit(None, 50)
            .into_iter()
            .filter(|e| e.action == "mcp_server_check")
            .collect();
        assert!(check_audits.len() >= 3, "expected >=3 check audit entries: {check_audits:?}");
        for entry in &check_audits {
            assert!(!entry.summary.contains(http_secret), "check audit leaked http secret: {}", entry.summary);
            assert!(!entry.summary.contains(stdio_secret), "check audit leaked stdio secret: {}", entry.summary);
        }
    }

    mcp_task.abort();
    server.stop().await;
}

/// Two instances sharing a home directory keep their `mcp_servers` tables
/// strictly isolated.
#[tokio::test]
async fn mcp_servers_are_isolated_per_instance() {
    let home = tempfile::tempdir().expect("tempdir");
    let first = common::TestServer::start_at(home.path(), None).await;
    let second = common::TestServer::start_at(home.path(), Some("staging")).await;

    let (status, body) = first
        .json(
            "PUT",
            "/api/mcp-servers/example-memory",
            &json!({
                "transport": "http",
                "url": "https://mcp.example.test/mcp"
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let first_list: Value = first.get_json("/api/mcp-servers").await;
    let second_list: Value = second.get_json("/api/mcp-servers").await;
    assert_eq!(first_list["servers"].as_array().expect("servers").len(), 1);
    assert_eq!(second_list["servers"].as_array().expect("servers").len(), 0);

    let (status, _) = second.request("DELETE", "/api/mcp-servers/example-memory", &[], &[]).await;
    assert_eq!(status, 404);

    second.stop().await;
    first.stop().await;
}

/// End-to-end Claude Code MCP import: discovers secret-free candidates from
/// synthetic `.claude.json` files, imports valid HTTP & stdio servers (including
/// quoted env fidelity), refreshes redaction secrets before running checks,
/// keeps persisted rows when `/check` fails, handles conflicts/overwrite/409,
/// and records secret-free audit entries.
#[tokio::test]
async fn claude_code_import_discovers_redacted_candidates_imports_audits_and_checks() {
    let http_secret = "example-imp-aaaaaaaa";
    let query_secret = "example-qry-bbbbbbbb";
    let stdio_arg_secret = "example-arg-cccccccc";
    let stdio_env_secret = "\"example-env-dddddddd\"";
    let userinfo_secret = "example-usr-eeeeeeee";

    let expected_auth = format!("Bearer {http_secret}");
    let echo_sibling_secret = http_secret.to_string();
    let fake_mcp = Router::new()
        .route(
            "/mcp",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let expected_auth = expected_auth.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default();
                    if auth != expected_auth {
                        return (StatusCode::UNAUTHORIZED, format!("bad auth: {auth}")).into_response();
                    }
                    match body["method"].as_str().unwrap_or("") {
                        "initialize" => Json(json!({
                            "jsonrpc": "2.0",
                            "id": body["id"],
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "serverInfo": { "name": "example-import-mcp", "version": "1.0.0" },
                                "capabilities": { "tools": {} }
                            }
                        }))
                        .into_response(),
                        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                        "tools/list" => Json(json!({
                            "jsonrpc": "2.0",
                            "id": body["id"],
                            "result": { "tools": [{ "name": "ping" }] }
                        }))
                        .into_response(),
                        _ => StatusCode::BAD_REQUEST.into_response(),
                    }
                }
            }),
        )
        .route(
            "/fail-echo",
            post(move || {
                let echo_sibling_secret = echo_sibling_secret.clone();
                async move {
                    (
                        StatusCode::UNAUTHORIZED,
                        format!("sibling secret reflected: Bearer {echo_sibling_secret}"),
                    )
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind fake mcp");
    let mcp_addr = listener.local_addr().expect("addr");
    let mcp_task = tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, fake_mcp).await;
    });

    let home = tempfile::tempdir().expect("tempdir");
    seed_user(home.path(), "ada").await;
    let server = common::TestServer::start_guarded_at(home.path(), None).await;
    let token = login(&server, "ada").await;

    let live_url = format!("http://{mcp_addr}/mcp?api_key={query_secret}");
    let fail_echo_url = format!("http://{mcp_addr}/fail-echo");
    std::fs::write(
        home.path().join(".claude.json"),
        serde_json::to_string_pretty(&json!({
            "projects": {
                "/tmp/other": {
                    "mcpServers": {
                        "project-hidden": { "type": "http", "url": "https://hidden.example.test/mcp" }
                    }
                }
            },
            "mcpServers": {
                "Example_Live": {
                    "type": "http",
                    "url": live_url,
                    "headers": { "Authorization": format!("Bearer {http_secret}") }
                },
                "Example_FailEcho": {
                    "type": "http",
                    "url": fail_echo_url
                },
                "Example_Dead": {
                    "type": "http",
                    "url": "http://127.0.0.1:1/mcp?token=example-dead-ffffffff"
                },
                "Example_Stdio": {
                    "command": "/bin/echo",
                    "args": ["--api-key", stdio_arg_secret],
                    "env": { "QUOTED_SECRET": stdio_env_secret }
                },
                "droppen-agents": {
                    "type": "http",
                    "url": "https://ignored.example.test/mcp"
                },
                "loopback-proxy": {
                    "type": "http",
                    "url": "http://127.0.0.1:8700/api/mcp-proxy/example-live"
                },
                "legacy-sse": {
                    "type": "sse",
                    "url": "https://sse.example.test/events"
                },
                "bad-userinfo": {
                    "type": "http",
                    "url": format!("https://user:{userinfo_secret}@userinfo.example.test/mcp")
                }
            }
        }))
        .expect("encode claude json"),
    )
    .expect("write .claude.json");

    // 1. GET /api/mcp-servers/import/candidates returns zero secrets and omits hard-skipped entries.
    let (status, body) = req_with_token(&server, "GET", "/api/mcp-servers/import/candidates", &token, None).await;
    assert_eq!(status, 200, "{body}");
    for secret in [
        http_secret,
        query_secret,
        stdio_arg_secret,
        "example-env-dddddddd",
        userinfo_secret,
        "example-dead-ffffffff",
        home.path().to_str().expect("utf8 path"),
    ] {
        assert!(!body.contains(secret), "import-candidates leaked {secret}: {body}");
    }
    let discovered: Value = serde_json::from_str(&body).expect("json");
    let cands = discovered["candidates"].as_array().expect("candidates");
    let raw_names: Vec<&str> = cands.iter().filter_map(|c| c["rawName"].as_str()).collect();
    assert_eq!(
        raw_names,
        vec![
            "Example_Live",
            "Example_FailEcho",
            "Example_Dead",
            "Example_Stdio",
            "legacy-sse",
            "bad-userinfo"
        ]
    );
    assert!(cands[5].get("url").is_none(), "invalid userinfo URL must omit url: {}", cands[5]);

    // 2. Direct POST for hard-skipped loopback proxy returns 400.
    let (status, _) = req_with_token(
        &server,
        "POST",
        "/api/mcp-servers/import/run",
        &token,
        Some(&json!({ "items": [{ "source": "local", "rawName": "loopback-proxy" }] })),
    )
    .await;
    assert_eq!(status, 400);

    // 3. Batch import: live HTTP (ready) + fail-echo (proves cross-server redaction scrubs sibling
    //    credentials during batch checks) + dead HTTP (unreachable, still persisted!) + stdio
    //    (quoted env) + unsupported sse.
    let (status, body) = req_with_token(
        &server,
        "POST",
        "/api/mcp-servers/import/run",
        &token,
        Some(&json!({
            "items": [
                { "source": "local", "rawName": "Example_Live" },
                { "source": "local", "rawName": "Example_FailEcho" },
                { "source": "local", "rawName": "Example_Dead" },
                { "source": "local", "rawName": "Example_Stdio" },
                { "source": "local", "rawName": "legacy-sse" }
            ],
            "runCheck": true
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    for secret in [http_secret, query_secret, "example-env-dddddddd", "example-dead-ffffffff"] {
        assert!(!body.contains(secret), "POST import response leaked {secret}: {body}");
    }
    let imported: Value = serde_json::from_str(&body).expect("json");
    let results = imported["results"].as_array().expect("results");
    assert_eq!(results.len(), 5);
    assert_eq!(results[0]["status"], "imported");
    assert_eq!(results[0]["check"]["state"], "ready");
    assert_eq!(results[0]["check"]["toolNames"], json!(["ping"]));
    assert_eq!(results[1]["status"], "imported");
    assert_eq!(results[1]["check"]["state"], "auth_error");
    assert!(
        results[1]["check"]["error"].as_str().expect("error").contains("[redacted]"),
        "cross-server redaction must scrub sibling secret after refresh_secrets: {}",
        results[1]
    );
    assert_eq!(results[2]["status"], "imported", "unreachable check must not roll back import");
    assert_eq!(results[2]["check"]["state"], "unreachable");
    assert_eq!(results[3]["status"], "imported");
    assert_eq!(results[4]["status"], "failed");
    assert_eq!(results[4]["reason"], "unsupported_transport");

    // Verify SQLite persistence including unreachable row and lossless quoted env.
    let store = droppen_drive::mcp::store::McpServerStore::of(&server.paths);
    assert!(store.get("example-live").is_some());
    assert!(store.get("example-dead").is_some());
    let saved_stdio = store.get("example-stdio").expect("example-stdio persisted");
    assert_eq!(saved_stdio.env[0].key, "QUOTED_SECRET");
    assert_eq!(saved_stdio.env[0].value, stdio_env_secret);

    // 4. Re-import without overwrite -> skipped; unparseable future row with overwrite=true -> failed/conflict.
    let db = droppen_instance::db::at(server.paths.instance_db());
    db.put_mcp_server_row("future-conflict", r#"{"transport":"future","url":"https://x.example.test"}"#)
        .expect("seed future row");
    let (status, body) = req_with_token(
        &server,
        "POST",
        "/api/mcp-servers/import/run",
        &token,
        Some(&json!({
            "items": [
                { "source": "local", "rawName": "Example_Live", "overwrite": false },
                { "source": "local", "rawName": "Example_Live", "id": "future-conflict", "overwrite": true }
            ],
            "runCheck": false
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let conflict_res: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(conflict_res["results"][0]["status"], "skipped");
    assert_eq!(conflict_res["results"][0]["reason"], "already_exists");
    assert_eq!(conflict_res["results"][1]["status"], "failed");
    assert_eq!(conflict_res["results"][1]["reason"], "conflict");
    db.delete_mcp_server_row("future-conflict").expect("cleanup");

    // 5. Audit log recorded secret-free create & check entries.
    let audits = db.list_agent_audit(None, 50);
    let mcp_audits: Vec<_> = audits.iter().filter(|e| e.action.starts_with("mcp_server_")).collect();
    assert!(mcp_audits.iter().any(|e| e.action == "mcp_server_create"));
    assert!(mcp_audits.iter().any(|e| e.action == "mcp_server_check"));
    for entry in &mcp_audits {
        let combined = format!(
            "{} {} {:?} {} {:?} {}",
            entry.caller_ref, entry.action, entry.target_ref, entry.summary, entry.reason, entry.content_sha256
        );
        for secret in [
            http_secret,
            query_secret,
            stdio_arg_secret,
            "example-env-dddddddd",
            "example-dead-ffffffff",
        ] {
            assert!(!combined.contains(secret), "audit row leaked {secret}: {combined}");
        }
    }

    mcp_task.abort();
    server.stop().await;
}

/// Regression: static MCP import routes must not shadow valid server ids named
/// `import` or `import-candidates` on `/api/mcp-servers/{id}`.
#[tokio::test]
async fn import_routes_do_not_shadow_import_or_import_candidates_server_ids() {
    let home = tempfile::tempdir().expect("tempdir");
    seed_user(home.path(), "ada").await;
    let server = common::TestServer::start_guarded_at(home.path(), None).await;
    let token = login(&server, "ada").await;

    for id in ["import", "import-candidates"] {
        let path = format!("/api/mcp-servers/{id}");
        let check_path = format!("/api/mcp-servers/{id}/check");

        let (status, body) = req_with_token(
            &server,
            "PUT",
            &path,
            &token,
            Some(&json!({ "transport": "http", "url": "http://127.0.0.1:1/mcp" })),
        )
        .await;
        assert_eq!(status, 200, "PUT create {id} must hit {{id}} handler: {body}");

        let (status, body) = req_with_token(&server, "PUT", &path, &token, Some(&json!({ "enabled": false }))).await;
        assert_eq!(status, 200, "PUT patch {id} must hit {{id}} handler: {body}");

        let (status, body) = req_with_token(&server, "POST", &check_path, &token, None).await;
        assert_eq!(status, 200, "POST check {id} must hit {{id}}/check handler: {body}");

        let (status, body) = req_with_token(&server, "DELETE", &path, &token, None).await;
        assert_eq!(status, 200, "DELETE {id} must hit {{id}} handler: {body}");

        let (status, body) = req_with_token(&server, "DELETE", &path, &token, None).await;
        assert_eq!(status, 404, "second DELETE {id} must return 404: {body}");
    }

    // Importing a Claude Code server whose rawName normalizes to `import` can still
    // be edited and deleted through `/api/mcp-servers/import`.
    std::fs::write(
        home.path().join(".claude.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "import": { "type": "http", "url": "http://127.0.0.1:1/mcp" }
            }
        }))
        .expect("encode claude json"),
    )
    .expect("write .claude.json");

    let (status, body) = req_with_token(
        &server,
        "POST",
        "/api/mcp-servers/import/run",
        &token,
        Some(&json!({
            "items": [{ "source": "local", "rawName": "import" }],
            "runCheck": false
        })),
    )
    .await;
    assert_eq!(status, 200, "import rawName=import failed: {body}");
    let imported: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(imported["results"][0]["status"], "imported");
    assert_eq!(imported["results"][0]["id"], "import");

    let (status, body) = req_with_token(
        &server,
        "PUT",
        "/api/mcp-servers/import",
        &token,
        Some(&json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, 200, "PUT imported server id=import must succeed: {body}");

    let (status, body) = req_with_token(&server, "DELETE", "/api/mcp-servers/import", &token, None).await;
    assert_eq!(status, 200, "DELETE imported server id=import must succeed: {body}");

    let (status, body) = req_with_token(&server, "DELETE", "/api/mcp-servers/import", &token, None).await;
    assert_eq!(status, 404, "second DELETE imported server id=import must return 404: {body}");

    server.stop().await;
}
