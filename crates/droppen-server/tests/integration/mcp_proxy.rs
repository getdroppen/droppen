//! Integration tests for PR2: loopback Streamable HTTP MCP proxy
//! (`/api/mcp-proxy/{id}`), stateless `rhm1` capability tokens, revocation,
//! redirect blocking, and the hidden `droppen mcp-bridge` stdio subcommand.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream;
use gotcha::axum::body::{Body, Bytes};
use gotcha::axum::http::{HeaderMap, Method, StatusCode};
use gotcha::axum::response::Response;
use gotcha::axum::routing::any;
use gotcha::axum::Router;
use serde_json::{json, Value};

use droppen_auth::users::UsersStore;
use droppen_base::process_env::{MCP_TOKEN_ENV, MCP_URL_ENV};
use droppen_base::time::now_ms;
use droppen_drive::mcp::{mint_proxy_token, mint_proxy_token_with_secret_at, McpServerStore, TokenScope};
use droppen_instance::instance::DEFAULT_INSTANCE;
use droppen_instance::paths::Paths;
use droppen_sessions::Source;

use crate::common;

const PASSWORD: &str = "correct horse battery";

async fn seed_user(home: &std::path::Path, username: &str) {
    let paths = Paths::for_instance(home.to_path_buf(), DEFAULT_INSTANCE);
    UsersStore::new(&paths).add(username, PASSWORD).await.expect("seed user");
}

async fn login(server: &common::TestServer, username: &str) -> String {
    let (status, body) = server
        .json("POST", "/api/auth/login", &json!({ "username": username, "password": PASSWORD }))
        .await;
    assert_eq!(status, 200, "login failed: {status} {body}");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    parsed["token"].as_str().expect("token").to_string()
}

async fn put_http_server(server: &common::TestServer, user_token: Option<&str>, id: &str, url: &str, headers: Value, enabled: bool) {
    let payload = json!({
        "transport": "http",
        "url": url,
        "enabled": enabled,
        "headers": headers,
        "timeoutSecs": 5,
    });
    let encoded = serde_json::to_vec(&payload).expect("encode");
    let (status, body) = match user_token {
        Some(tok) => {
            let auth = format!("Bearer {tok}");
            server
                .request(
                    "PUT",
                    &format!("/api/mcp-servers/{id}"),
                    &[("Content-Type", "application/json"), ("Authorization", &auth)],
                    &encoded,
                )
                .await
        }
        None => {
            server
                .request(
                    "PUT",
                    &format!("/api/mcp-servers/{id}"),
                    &[("Content-Type", "application/json")],
                    &encoded,
                )
                .await
        }
    };
    assert_eq!(status, 200, "put_http_server failed: {status} {body}");
}

/// The generation of server `id` as stored, which a token must carry.
fn generation(server: &common::TestServer, id: &str) -> String {
    McpServerStore::of(&server.paths).get(id).expect("server configured").generation
}

fn scope<'a>(session_id: &'a str, server_id: &'a str, generation: &'a str, nonce: &'a str) -> TokenScope<'a> {
    TokenScope {
        source: Source::Acp,
        session_id,
        agent_id: "example-agent",
        server_id,
        generation,
        nonce,
    }
}

/// The nonce of a process of `session_id` on `server`, as one the server
/// started holds: live for the rest of the test.
fn process(server: &common::TestServer, session_id: &str) -> String {
    static LEASES: std::sync::Mutex<Vec<droppen_drive::mcp::lease::Lease>> = std::sync::Mutex::new(Vec::new());
    let lease = droppen_drive::mcp::lease::Lease::new(&server.paths, Source::Acp, session_id);
    let nonce = lease.nonce().to_string();
    LEASES.lock().unwrap().push(lease);
    nonce
}

/// An `rhm1` token for `session_id` to reach server `id` as it is now.
async fn mint(server: &common::TestServer, session_id: &str, id: &str) -> String {
    let generation = generation(server, id);
    let nonce = process(server, session_id);
    mint_proxy_token(&server.paths, DEFAULT_INSTANCE, scope(session_id, id, &generation, &nonce))
        .await
        .expect("mint rhm1")
}

/// The stable `error` code of a JSON refusal body.
fn code(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_string))
        .unwrap_or_default()
}

async fn spawn_stub(router: Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, router).await;
    });
    addr
}

/// Forged, expired, wrong-instance, wrong-capability (`rha1`/`rhn1`), user
/// login, and anonymous requests are rejected (`401`) on `/api/mcp-proxy/{id}`
/// in both guarded and open auth modes; a token for another server gets `403`;
/// and `rhm1` gets `403` on `/api/mcp-servers` and `401` on `/api/sessions`.
#[tokio::test]
async fn rhm1_proxy_rejects_forged_expired_wrong_scope_and_other_capabilities() {
    let stub = spawn_stub(Router::new().route(
        "/mcp",
        any(|| async {
            (
                StatusCode::OK,
                [("content-type", "application/json")],
                r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#,
            )
        }),
    ))
    .await;

    let home = tempfile::tempdir().expect("tempdir");
    seed_user(home.path(), "ada").await;
    let server = common::TestServer::start_guarded_at(home.path(), None).await;
    let user_token = login(&server, "ada").await;

    let upstream_url = format!("http://{stub}/mcp");
    put_http_server(&server, Some(&user_token), "example-memory", &upstream_url, json!([]), true).await;
    put_http_server(&server, Some(&user_token), "example-other", &upstream_url, json!([]), true).await;

    let secret = droppen_notify::notify::store::secret(&server.paths).await.expect("secret");
    let valid_rhm1 = mint(&server, "sess-1", "example-memory").await;
    let memory_generation = generation(&server, "example-memory");
    let nonce = process(&server, "sess-1");
    let expired_rhm1 = mint_proxy_token_with_secret_at(
        &secret,
        DEFAULT_INSTANCE,
        scope("sess-1", "example-memory", &memory_generation, &nonce),
        u64::try_from(now_ms()).unwrap_or(0).saturating_sub(120_000),
        Duration::from_secs(60),
    )
    .expect("expired rhm1");
    let wrong_instance_rhm1 = mint_proxy_token_with_secret_at(
        &secret,
        "other-instance",
        scope("sess-1", "example-memory", &memory_generation, &nonce),
        u64::try_from(now_ms()).unwrap_or(0),
        Duration::from_secs(60),
    )
    .expect("wrong instance rhm1");
    let rha1 = droppen_drive::agents::token::mint_token_with_secret(&secret, DEFAULT_INSTANCE, Source::Acp, "sess-1");
    let rhn1 = droppen_notify::notify::token::mint(&secret, DEFAULT_INSTANCE, "acp/sess-1");

    let rpc = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

    // Valid rhm1 succeeds on its own server.
    let (status, body) = server
        .request(
            "POST",
            "/api/mcp-proxy/example-memory",
            &[
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {valid_rhm1}")),
            ],
            rpc,
        )
        .await;
    assert_eq!(status, 200, "valid rhm1 should succeed: {status} {body}");

    // Mismatched target server -> 403.
    let (status, body) = server
        .request(
            "POST",
            "/api/mcp-proxy/example-other",
            &[
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {valid_rhm1}")),
            ],
            rpc,
        )
        .await;
    assert_eq!(status, 403, "wrong server_id must get 403: {status} {body}");

    // Forged, expired, wrong-instance, wrong-capability, user login, and
    // anonymous -> 401, each with a stable code; only an expired token says so.
    for (label, token, expected) in [
        ("forged", Some("rhm1.Zm9yZ2Vk.Zm9yZ2Vk"), "mcp_proxy_token_invalid"),
        ("expired", Some(expired_rhm1.as_str()), "mcp_proxy_token_expired"),
        ("wrong_instance", Some(wrong_instance_rhm1.as_str()), "mcp_proxy_token_invalid"),
        ("rha1", Some(rha1.as_str()), "mcp_proxy_token_invalid"),
        ("rhn1", Some(rhn1.as_str()), "mcp_proxy_token_invalid"),
        ("user_session", Some(user_token.as_str()), "mcp_proxy_token_invalid"),
        ("anonymous", None, "mcp_proxy_token_invalid"),
    ] {
        let mut hdrs: Vec<(&str, String)> = vec![("Content-Type", "application/json".to_string())];
        if let Some(tok) = token {
            hdrs.push(("Authorization", format!("Bearer {tok}")));
        }
        let refs: Vec<(&str, &str)> = hdrs.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (status, body) = server.request("POST", "/api/mcp-proxy/example-memory", &refs, rpc).await;
        assert_eq!(status, 401, "{label} must get 401 on /api/mcp-proxy: {status} {body}");
        assert_eq!(code(&body), expected, "{label}: {body}");
    }

    // Valid rhm1 cannot reach management or normal APIs.
    let (status, body) = server
        .request("GET", "/api/mcp-servers", &[("Authorization", &format!("Bearer {valid_rhm1}"))], &[])
        .await;
    assert_eq!(status, 403, "rhm1 on /api/mcp-servers must get 403: {status} {body}");

    let (status, body) = server
        .request("GET", "/api/sessions", &[("Authorization", &format!("Bearer {valid_rhm1}"))], &[])
        .await;
    assert_eq!(status, 401, "rhm1 on /api/sessions must get 401: {status} {body}");

    // Even on an open server (`auth.enabled = false`), /api/mcp-proxy/{id} still refuses anonymous & expired tokens!
    let open = common::TestServer::start().await;
    put_http_server(&open, None, "example-memory", &upstream_url, json!([]), true).await;
    let (status, body) = open
        .request("POST", "/api/mcp-proxy/example-memory", &[("Content-Type", "application/json")], rpc)
        .await;
    assert_eq!(status, 401, "open server must still refuse anonymous /api/mcp-proxy: {status} {body}");
    assert_eq!(code(&body), "mcp_proxy_token_invalid");
}

/// Renewal through the real guard: a live token gets a new one that the
/// proxy takes; an expired token, a revoked session and a token for another
/// server get none, each with its code; and a user login or another
/// capability cannot renew at all.
#[tokio::test]
async fn a_live_rhm1_is_renewed_and_an_expired_or_revoked_one_is_not() {
    let stub = spawn_stub(Router::new().route(
        "/mcp",
        any(|| async { (StatusCode::OK, [("content-type", "application/json")], r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#) }),
    ))
    .await;
    let home = tempfile::tempdir().expect("tempdir");
    seed_user(home.path(), "ada").await;
    let server = common::TestServer::start_guarded_at(home.path(), None).await;
    let user_token = login(&server, "ada").await;
    let upstream_url = format!("http://{stub}/mcp");
    put_http_server(&server, Some(&user_token), "example-memory", &upstream_url, json!([]), true).await;
    put_http_server(&server, Some(&user_token), "example-other", &upstream_url, json!([]), true).await;

    let renew = |path: &'static str, token: String| {
        let server = &server;
        async move {
            server
                .request("POST", path, &[("Authorization", &format!("Bearer {token}"))], &[])
                .await
        }
    };
    let rpc = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let call = |token: String| {
        let server = &server;
        async move {
            server
                .request(
                    "POST",
                    "/api/mcp-proxy/example-memory",
                    &[("Content-Type", "application/json"), ("Authorization", &format!("Bearer {token}"))],
                    rpc,
                )
                .await
        }
    };

    // Issued a minute ago: minting is deterministic, so a token renewed in the
    // millisecond it was issued would be the same token.
    let secret = droppen_notify::notify::store::secret(&server.paths).await.expect("secret");
    let generation = generation(&server, "example-memory");
    let now = u64::try_from(now_ms()).unwrap_or(0);
    let nonce = process(&server, "sess-1");
    let live = mint_proxy_token_with_secret_at(&secret, DEFAULT_INSTANCE, scope("sess-1", "example-memory", &generation, &nonce), now - 60_000, Duration::from_secs(3600))
        .expect("live rhm1");
    let (status, body) = renew("/api/mcp-proxy/example-memory/token", live.clone()).await;
    assert_eq!(status, 200, "{body}");
    let renewed = serde_json::from_str::<Value>(&body).expect("json")["token"].as_str().expect("token").to_string();
    assert!(renewed.starts_with("rhm1.") && renewed != live);
    assert_eq!(call(renewed.clone()).await.0, 200, "the proxy takes the renewed token");

    // Another server's renewal route: the token's scope is not that server.
    let (status, body) = renew("/api/mcp-proxy/example-other/token", live.clone()).await;
    assert_eq!((status, code(&body)), (403, "mcp_proxy_server_mismatch".to_string()), "{body}");

    // DD-751 grace: expired a minute ago, it renews, and proxies nothing.
    let expired = mint_proxy_token_with_secret_at(
        &secret,
        DEFAULT_INSTANCE,
        scope("sess-1", "example-memory", &generation, &nonce),
        u64::try_from(now_ms()).unwrap_or(0).saturating_sub(120_000),
        Duration::from_secs(60),
    )
    .expect("expired rhm1");
    let (status, body) = call(expired.clone()).await;
    assert_eq!((status, code(&body)), (401, "mcp_proxy_token_expired".to_string()), "{body}");
    let (status, body) = renew("/api/mcp-proxy/example-memory/token", expired).await;
    assert_eq!(status, 200, "{body}");
    // Past the grace, the guard refuses it before the handler: no renewal.
    let ttl_and_grace = u64::try_from((droppen_drive::mcp::DEFAULT_TOKEN_TTL + droppen_drive::mcp::lease::RENEWAL_GRACE).as_millis()).unwrap_or(0);
    let long_expired = mint_proxy_token_with_secret_at(
        &secret,
        DEFAULT_INSTANCE,
        scope("sess-1", "example-memory", &generation, &nonce),
        u64::try_from(now_ms()).unwrap_or(0).saturating_sub(ttl_and_grace + 60_000),
        droppen_drive::mcp::DEFAULT_TOKEN_TTL,
    )
    .expect("long expired rhm1");
    let (status, body) = renew("/api/mcp-proxy/example-memory/token", long_expired).await;
    assert_eq!((status, code(&body)), (401, "mcp_proxy_token_expired".to_string()), "{body}");

    // Neither a user login nor another capability renews anything.
    let rha1 = droppen_drive::agents::token::mint_token_with_secret(&secret, DEFAULT_INSTANCE, Source::Acp, "sess-1");
    for other in [user_token.clone(), rha1] {
        let (status, body) = renew("/api/mcp-proxy/example-memory/token", other).await;
        assert_eq!((status, code(&body)), (401, "mcp_proxy_token_invalid".to_string()), "{body}");
    }

    // Archived (revoked): the renewed token stops working, and renews nothing.
    droppen_drive::mcp::McpServers::new(std::sync::Arc::new(server.paths.clone())).revoke_session(Source::Acp, "sess-1");
    let (status, body) = renew("/api/mcp-proxy/example-memory/token", renewed.clone()).await;
    assert_eq!((status, code(&body)), (401, "mcp_proxy_token_revoked".to_string()), "{body}");
    assert_eq!(call(renewed).await.0, 401);
    server.stop().await;
}

/// DD-751 grace: a bridge whose token expired an hour ago, as if the machine
/// slept through its renewal, renews it on waking (the guard takes a token
/// that far past its expiry on the renewal route only) and goes on: its
/// requests reach the upstream again.
#[tokio::test]
async fn a_bridge_whose_token_expired_while_asleep_renews_it_and_goes_on() {
    let stub = spawn_stub(Router::new().route(
        "/mcp",
        any(|body: Bytes| async move {
            let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let answer = json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "2025-03-26", "serverInfo": {"name": "stub-mcp"}}});
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .body(Body::from(answer.to_string()))
                .unwrap()
        }),
    ))
    .await;
    let home = tempfile::tempdir().expect("tempdir");
    seed_user(home.path(), "ada").await;
    let server = common::TestServer::start_guarded_at(home.path(), None).await;
    let user_token = login(&server, "ada").await;
    put_http_server(&server, Some(&user_token), "example-memory", &format!("http://{stub}/mcp"), json!([]), true).await;
    let secret = droppen_notify::notify::store::secret(&server.paths).await.expect("secret");
    let generation = generation(&server, "example-memory");
    let nonce = process(&server, "sess-wake");
    let ttl = droppen_drive::mcp::DEFAULT_TOKEN_TTL;
    let issued = u64::try_from(now_ms()).unwrap_or(0) - u64::try_from(ttl.as_millis()).unwrap_or(0) - 3_600_000;
    let token = mint_proxy_token_with_secret_at(&secret, DEFAULT_INSTANCE, scope("sess-wake", "example-memory", &generation, &nonce), issued, ttl)
        .expect("an expired rhm1");
    let proxy_url = format!("http://{}/api/mcp-proxy/example-memory", server.addr);

    let said = tokio::task::spawn_blocking(move || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_droppen-server"))
            .arg("mcp-bridge")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env(MCP_URL_ENV, &proxy_url)
            .env(MCP_TOKEN_ENV, &token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mcp-bridge");
        let mut stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufRead::lines(std::io::BufReader::new(stdout)).map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut ask = |id: u64, method: &str| -> Option<Value> {
            writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {"protocolVersion": "2025-03-26"}})).ok()?;
            rx.recv_timeout(Duration::from_secs(10)).ok().and_then(|line| serde_json::from_str(&line).ok())
        };
        // Its first requests may go out before the renewal is in.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut said = Vec::new();
        let mut id = 0;
        while std::time::Instant::now() < deadline {
            id += 1;
            let Some(answer) = ask(id, "initialize") else { break };
            let done = answer.get("result").is_some();
            said.push(answer);
            if done {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if let Some(answer) = ask(id + 1, "ping") {
            said.push(answer);
        }
        let _ = child.kill();
        let _ = child.wait();
        said
    })
    .await
    .expect("join");
    let results = said.iter().filter(|answer| answer.get("result").is_some()).count();
    assert_eq!(results, 2, "renewed, then answered, and the next request too: {said:?}");
    for refused in said.iter().filter(|answer| answer.get("error").is_some()) {
        assert!(refused["error"]["message"].as_str().unwrap_or("").contains("mcp_proxy_token_expired"), "{said:?}");
    }
    server.stop().await;
}

/// Disabling or deleting a server revokes proxy access immediately, recreating
/// the same slug never resurrects pre-deletion `rhm1` tokens, and upstream 3xx
/// redirects are never followed.
#[tokio::test]
async fn rhm1_proxy_enforces_disable_delete_recreate_revocation_and_blocks_redirects() {
    let redirect_hits = Arc::new(AtomicUsize::new(0));
    let hits = Arc::clone(&redirect_hits);
    let redirect_target = spawn_stub(Router::new().route(
        "/trap",
        any(move || {
            let hits = Arc::clone(&hits);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, "trap")
            }
        }),
    ))
    .await;

    let trap_url = format!("http://{redirect_target}/trap");
    let stub = spawn_stub(
        Router::new()
            .route(
                "/mcp",
                any(|| async {
                    (
                        StatusCode::OK,
                        [("content-type", "application/json")],
                        r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#,
                    )
                }),
            )
            .route(
                "/redir",
                any(move || {
                    let loc = trap_url.clone();
                    async move { (StatusCode::FOUND, [("location", loc)], "go elsewhere") }
                }),
            ),
    )
    .await;

    let server = common::TestServer::start().await;
    let ok_url = format!("http://{stub}/mcp");
    let redir_url = format!("http://{stub}/redir");
    put_http_server(
        &server,
        None,
        "example-memory",
        &ok_url,
        json!([{ "name": "Authorization", "value": "Bearer example-revoke-aaaaaaaa" }]),
        true,
    )
    .await;

    let old_token = mint(&server, "sess-1", "example-memory").await;
    let rpc = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

    // 1. Works while enabled.
    let (status, _) = server
        .request(
            "POST",
            "/api/mcp-proxy/example-memory",
            &[
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {old_token}")),
            ],
            rpc,
        )
        .await;
    assert_eq!(status, 200);

    // 2. Disable -> 403 immediately.
    put_http_server(&server, None, "example-memory", &ok_url, json!([]), false).await;
    let (status, body) = server
        .request(
            "POST",
            "/api/mcp-proxy/example-memory",
            &[
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {old_token}")),
            ],
            rpc,
        )
        .await;
    assert_eq!(status, 403, "disabled server must return 403: {status} {body}");

    // 3. Delete -> 404 immediately, and recreating the same slug keeps old_token
    //    refused (401): the new row has a new generation.
    let (status, body) = server.request("DELETE", "/api/mcp-servers/example-memory", &[], &[]).await;
    assert_eq!(status, 200, "delete failed: {status} {body}");
    let (status, body) = server
        .request(
            "POST",
            "/api/mcp-proxy/example-memory",
            &[
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {old_token}")),
            ],
            rpc,
        )
        .await;
    assert_eq!(status, 404, "a deleted server is not found: {status} {body}");
    assert_eq!(code(&body), "mcp_server_not_found");

    put_http_server(&server, None, "example-memory", &ok_url, json!([]), true).await;
    let (status, body) = server
        .request(
            "POST",
            "/api/mcp-proxy/example-memory",
            &[
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {old_token}")),
            ],
            rpc,
        )
        .await;
    assert_eq!(status, 401, "pre-deletion token must stay revoked after recreate: {status} {body}");
    assert_eq!(code(&body), "mcp_proxy_token_revoked");

    let fresh_token = mint(&server, "sess-1", "example-memory").await;
    let (status, body) = server
        .request(
            "POST",
            "/api/mcp-proxy/example-memory",
            &[
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {fresh_token}")),
            ],
            rpc,
        )
        .await;
    assert_eq!(status, 200, "fresh token after recreate must succeed: {status} {body}");

    // 4. Upstream 302 redirect -> 502, target never contacted.
    put_http_server(
        &server,
        None,
        "example-redir",
        &redir_url,
        json!([{ "name": "Authorization", "value": "Bearer example-redir-aaaaaaaa" }]),
        true,
    )
    .await;
    let redir_token = mint(&server, "sess-1", "example-redir").await;
    let (status, body) = server
        .request(
            "POST",
            "/api/mcp-proxy/example-redir",
            &[
                ("Content-Type", "application/json"),
                ("Authorization", &format!("Bearer {redir_token}")),
            ],
            rpc,
        )
        .await;
    assert_eq!(status, 502, "upstream redirect must return 502: {status} {body}");
    assert_eq!(redirect_hits.load(Ordering::SeqCst), 0, "redirect target must never be hit");
    assert!(!body.contains("example-redir-aaaaaaaa"));
    assert!(!body.contains("/trap"));
}

/// Real `droppen-server mcp-bridge` binary end-to-end against `/api/mcp-proxy/{id}`
/// and a stub Streamable HTTP MCP server: verifies stateful `Mcp-Session-Id`,
/// `202 Accepted`, streaming SSE (`notifications/progress` + result), `DELETE`
/// on `stdin` EOF, upstream header injection, and zero leakage of real upstream
/// credentials in stdout/stderr even when upstream reflects them in JSON, SSE,
/// and 401 errors.
#[tokio::test]
async fn mcp_bridge_binary_end_to_end_via_loopback_proxy_keeps_upstream_secrets_out_of_all_outputs() {
    let bearer_secret = "example-bridge-aaaaaaaa";
    let api_key_secret = "example-apikey-bbbbbbbb";
    let saw_delete = Arc::new(AtomicBool::new(false));
    let saw_delete_clone = Arc::clone(&saw_delete);

    let stub = spawn_stub(Router::new().route(
        "/mcp",
        any(move |method: Method, headers: HeaderMap, body: Bytes| {
            let saw_delete = Arc::clone(&saw_delete_clone);
            async move {
                // Real upstream credentials must arrive accurately; rhm1 must NEVER reach upstream.
                let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
                let api_key = headers.get("x-api-key").and_then(|v| v.to_str().ok()).unwrap_or("");
                assert_eq!(auth, format!("Bearer {bearer_secret}"), "upstream must receive stored Bearer header");
                assert_eq!(api_key, api_key_secret, "upstream must receive stored X-Api-Key header");
                assert!(!auth.contains("rhm1."), "rhm1 token must never be forwarded upstream");

                if method == Method::DELETE {
                    assert_eq!(headers.get("mcp-session-id").and_then(|v| v.to_str().ok()), Some("sid-e2e"));
                    saw_delete.store(true, Ordering::SeqCst);
                    return Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap();
                }

                let req: Value = serde_json::from_slice(&body).expect("json body");
                match req.get("method").and_then(Value::as_str).unwrap_or("") {
                    "initialize" => Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .header("mcp-session-id", "sid-e2e")
                        .body(Body::from(
                            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"stub-mcp"}}}"#,
                        ))
                        .unwrap(),
                    "notifications/initialized" => {
                        assert_eq!(headers.get("mcp-session-id").and_then(|v| v.to_str().ok()), Some("sid-e2e"));
                        Response::builder().status(StatusCode::ACCEPTED).body(Body::empty()).unwrap()
                    }
                    "tools/call" => {
                        assert_eq!(headers.get("mcp-session-id").and_then(|v| v.to_str().ok()), Some("sid-e2e"));
                        let id = req.get("id").cloned().unwrap_or(Value::Null);
                        match req["params"]["name"].as_str().unwrap_or("") {
                            "sse_echo_secret" => {
                                // Intentionally echo upstream secrets across SSE chunks to prove server redacts them!
                                let events = vec![
                                    Ok::<Bytes, std::io::Error>(Bytes::from(
                                        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progress\":1}}\n\n",
                                    )),
                                    Ok::<Bytes, std::io::Error>(Bytes::from(format!(
                                        "data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"reflected {bearer_secret} and {api_key_secret}\"}}]}}}}\n\n"
                                    ))),
                                ];
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "text/event-stream")
                                    .body(Body::from_stream(stream::iter(events)))
                                    .unwrap()
                            }
                            "auth_fail_echo_secret" => Response::builder()
                                .status(StatusCode::UNAUTHORIZED)
                                .header("content-type", "text/plain")
                                .body(Body::from(format!("invalid key {bearer_secret} / {api_key_secret}")))
                                .unwrap(),
                            _ => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
                        }
                    }
                    _ => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
                }
            }
        }),
    ))
    .await;

    let home = tempfile::tempdir().expect("tempdir");
    seed_user(home.path(), "ada").await;
    let server = common::TestServer::start_guarded_at(home.path(), None).await;
    let user_token = login(&server, "ada").await;

    put_http_server(
        &server,
        Some(&user_token),
        "example-memory",
        &format!("http://{stub}/mcp"),
        json!([
            { "name": "Authorization", "value": format!("Bearer {bearer_secret}") },
            { "name": "X-Api-Key", "value": api_key_secret },
        ]),
        true,
    )
    .await;

    let rhm1 = mint(&server, "sess-bridge", "example-memory").await;
    let proxy_url = format!("http://{}/api/mcp-proxy/example-memory", server.addr);

    // M3: an HTTP proxy in the bridge's environment must never see a request,
    // let alone the rhm1 token. It counts what reaches it.
    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let proxy_addr = proxy_listener.local_addr().expect("proxy addr");
    let proxied = Arc::new(AtomicUsize::new(0));
    let proxied_count = Arc::clone(&proxied);
    let proxy_task = tokio::spawn(async move {
        while let Ok((socket, _)) = proxy_listener.accept().await {
            proxied_count.fetch_add(1, Ordering::SeqCst);
            drop(socket);
        }
    });
    let http_proxy = format!("http://{proxy_addr}");

    // Spawn the real `droppen-server mcp-bridge` binary in a blocking task with
    // NO upstream secrets in argv or env, and a bound on how long it may run.
    let output = tokio::task::spawn_blocking(move || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_droppen-server"))
            .arg("mcp-bridge")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env(MCP_URL_ENV, &proxy_url)
            .env(MCP_TOKEN_ENV, &rhm1)
            .env("HTTP_PROXY", &http_proxy)
            .env("http_proxy", &http_proxy)
            .env("ALL_PROXY", &http_proxy)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mcp-bridge");

        {
            let mut stdin = child.stdin.take().expect("stdin");
            for line in [
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"sse_echo_secret"}}"#,
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"auth_fail_echo_secret"}}"#,
            ] {
                writeln!(stdin, "{line}").expect("write stdin");
            }
        } // drop stdin -> EOF

        // A hung bridge is killed rather than left to the runner's timeout.
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while child.try_wait().expect("poll mcp-bridge").is_none() {
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        child.wait_with_output().expect("wait mcp-bridge")
    })
    .await
    .expect("join blocking");
    proxy_task.abort();
    assert_eq!(proxied.load(Ordering::SeqCst), 0, "the bridge must ignore HTTP_PROXY and talk to loopback directly");

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "mcp-bridge exited {}: stdout={stdout} stderr={stderr}", output.status);
    assert!(saw_delete.load(Ordering::SeqCst), "mcp-bridge must send DELETE on stdin EOF");

    // Zero leakage of either upstream secret in stdout or stderr!
    for secret in [bearer_secret, api_key_secret] {
        assert!(!stdout.contains(secret), "upstream secret leaked to bridge stdout: {stdout}");
        assert!(!stderr.contains(secret), "upstream secret leaked to bridge stderr: {stderr}");
    }

    let lines: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid json line"))
        .collect();
    assert_eq!(lines.len(), 4, "expected init + progress + sse result + 401 error: {lines:?}");
    assert_eq!(lines[0]["id"], 1);
    assert!(lines.iter().any(|v| v["method"] == "notifications/progress"));

    let sse_resp = lines.iter().find(|v| v["id"] == 2).expect("sse response");
    let text = sse_resp["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(text.contains("[redacted]"), "redacted marker expected in SSE result: {text}");

    let err_resp = lines.iter().find(|v| v["id"] == 3).expect("401 error response");
    assert_eq!(err_resp["error"]["code"], -32001);
    let err_msg = err_resp["error"]["message"].as_str().unwrap_or("");
    assert!(err_msg.contains("HTTP 401"), "401 status expected: {err_msg}");
    assert!(err_msg.contains("[redacted]"), "redacted marker expected in 401 error: {err_msg}");
}
