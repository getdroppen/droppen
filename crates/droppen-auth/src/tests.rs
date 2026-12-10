use super::*;

/// The subsystem a server with the default settings builds for its
/// instance `unittest` under `home`, and that instance's paths.
pub(crate) fn auth_at(home: &Path) -> (Paths, Arc<Auth>) {
    let paths = Paths::for_instance(home.to_path_buf(), "unittest");
    let instance = InstanceDirs::new(&paths.data_dir(), "unittest").expect("instance");
    let auth = Auth::new(&paths, &instance, &AuthSettings::default(), false, LoopbackCredentials::none());
    (paths, auth)
}

fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.insert(name.clone(), HeaderValue::from_str(value).expect("header value"));
    }
    map
}

#[test]
fn a_bearer_token_is_read_out_of_the_one_header_that_carries_one() {
    assert_eq!(headers(&[(header::AUTHORIZATION, "Bearer abc")]).bearer().as_deref(), Some("abc"));
    assert_eq!(headers(&[(header::AUTHORIZATION, "bearer abc")]).bearer().as_deref(), Some("abc"));
    assert_eq!(headers(&[(header::AUTHORIZATION, "Basic abc")]).bearer(), None);
    assert_eq!(headers(&[(header::AUTHORIZATION, "Bearer")]).bearer(), None);
    assert_eq!(headers(&[(header::AUTHORIZATION, "Bearer  ")]).bearer(), None);
    assert_eq!(HeaderMap::new().bearer(), None);
}

#[test]
fn the_static_surface_is_exempt_and_the_documentation_is_not() {
    assert!(exempt(&Method::GET, "/"), "the shell, so the login page can be drawn");
    assert!(exempt(&Method::GET, "/assets/index-abc123.js"));
    assert!(exempt(&Method::GET, "/sw.js"));
    assert!(exempt(&Method::GET, "/manifest.webmanifest"));
    assert!(exempt(&Method::GET, "/sessions/claude/x"), "a deep link is still the shell");

    assert!(!exempt(&Method::GET, "/openapi.json"), "the spec describes the attack surface");
    assert!(!exempt(&Method::GET, "/redoc"));
    assert!(!exempt(&Method::GET, "/scalar"));
}

#[test]
fn nothing_under_the_api_is_exempt_but_the_ways_in_and_droppen_app_s_answer() {
    assert!(exempt(&Method::POST, "/api/auth/login"));
    assert!(exempt(&Method::POST, "/api/auth/setup"));
    assert!(exempt(&Method::POST, "/api/auth/local-open"));
    assert!(!exempt(&Method::GET, "/api/auth/local-open"));
    assert!(exempt(&Method::GET, "/api/auth/status"));

    assert!(!exempt(&Method::GET, "/api/auth/setup"), "the setup route is a POST");
    assert!(!exempt(&Method::GET, "/api/cloud"));
    assert!(!exempt(&Method::GET, "/api/events"));
    assert!(!exempt(&Method::POST, "/api/uploads"));
    assert!(!exempt(&Method::GET, "/api/media/github"));

    assert!(!exempt(&Method::GET, "/api/auth/login"), "the login route is a POST");
    assert!(!exempt(&Method::POST, "/api/auth/status"));
    assert!(
        exempt(&Method::POST, "/api/cloud/link/return"),
        "droppen.app's sealed answer, from the system browser"
    );
    assert!(!exempt(&Method::GET, "/api/cloud/link/return"));
    assert!(!exempt(&Method::POST, "/api/cloud/link/finish"));
    assert!(!exempt(&Method::POST, "/api/cloud/link"));
    assert!(!exempt(&Method::GET, "/api/settings"));
    assert!(!exempt(&Method::GET, "/api/push/vapid"));
    assert!(!exempt(&Method::POST, "/api/server/self-upgrade"));
    assert!(!exempt(&Method::GET, "/api/auth/sessions"));
    assert!(!exempt(&Method::GET, "/api/nope"), "the SPA fallback's JSON 404 is still an API path");
}

#[test]
fn the_embed_proxy_is_exempt_on_every_method() {
    for method in [Method::GET, Method::POST, Method::PUT, Method::DELETE] {
        assert!(exempt(&method, "/embed/9f1c/stable/out/main.js"), "{method} on an embed path");
    }
    assert!(is_embed("/embed/9f1c"));
    assert!(!is_embed("/embed/"), "the id is never empty");
    assert!(!is_embed("/embedded/9f1c/x"));
    assert!(!exempt(&Method::POST, "/embed"), "the bare prefix is not an app");
}

fn uri(target: &str) -> Uri {
    target.parse().expect("uri")
}

#[test]
fn a_ticket_is_only_looked_at_on_the_two_surfaces_that_need_one() {
    let upgrade = headers(&[(header::UPGRADE, "websocket")]);
    let plain = HeaderMap::new();

    let ws = ticket_offered(&Method::GET, "/api/events", &uri("/api/events?ticket=T"), &upgrade);
    assert_eq!(ws, Some(("T".into(), TicketScope::Ws)));
    let terminal = ticket_offered(&Method::GET, "/api/terminals/abc/ws", &uri("/api/terminals/abc/ws?ticket=T"), &upgrade);
    assert_eq!(terminal, Some(("T".into(), TicketScope::Ws)));
    let download = ticket_offered(&Method::GET, "/api/fs/download", &uri("/api/fs/download?path=%2Fx&ticket=T"), &plain);
    assert_eq!(download, Some(("T".into(), TicketScope::Download)));

    assert_eq!(
        ticket_offered(&Method::GET, "/api/events", &uri("/api/events?ticket=T"), &plain),
        None,
        "a plain GET of a websocket path is not a handshake"
    );
    assert_eq!(
        ticket_offered(&Method::GET, "/api/settings", &uri("/api/settings?ticket=T"), &plain),
        None,
        "everywhere else the parameter is ignored outright"
    );
    assert_eq!(
        ticket_offered(&Method::GET, "/api/fs/read", &uri("/api/fs/read?path=%2Fx&ticket=T"), &plain),
        None,
        "reading a file is not downloading one"
    );
}

#[test]
fn the_websocket_paths_are_the_four_that_exist() {
    assert!(is_websocket_path("/api/events"));
    assert!(is_websocket_path("/api/sessions/claude/abc/ws"));
    assert!(is_websocket_path("/api/terminals/abc/ws"));
    assert!(is_websocket_path("/api/agg/ws"));
    assert!(!is_websocket_path("/api/sessions/claude/abc"));
    assert!(!is_websocket_path("/api/chats/ws"));
    assert!(!is_websocket_path("/api/agg/ws/other"));
}

#[test]
fn the_agents_internal_credential_counts_only_from_loopback() {
    let cred = "ab".repeat(32);
    let with = |value: &str, device: &str| {
        let mut h = HeaderMap::new();
        h.insert(droppen_http::bridge::CREDENTIAL_HEADER, HeaderValue::from_str(value).unwrap());
        h.insert(droppen_http::bridge::DEVICE_HEADER, HeaderValue::from_str(device).unwrap());
        h
    };
    let local: std::net::SocketAddr = "127.0.0.1:5000".parse().unwrap();
    let local6: std::net::SocketAddr = "[::1]:5000".parse().unwrap();
    let remote: std::net::SocketAddr = "192.168.1.9:5000".parse().unwrap();
    assert_eq!(
        with(&cred, "d-abc").bridged_identity(&cred, Some(local)).map(|i| i.username),
        Some("cloud:d-abc".to_string())
    );
    assert!(with(&cred, "d-abc").bridged_identity(&cred, Some(local6)).is_some());
    assert_eq!(with(&cred, "d-abc").bridged_identity(&cred, Some(remote)), None, "not from loopback");
    assert_eq!(with(&cred, "d-abc").bridged_identity(&cred, None), None, "no peer address");
    assert_eq!(
        with(&"cd".repeat(32), "d-abc").bridged_identity(&cred, Some(local)),
        None,
        "another boot's credential"
    );
    assert_eq!(HeaderMap::new().bridged_identity(&cred, Some(local)), None);
    assert_eq!(with(&cred, "").bridged_identity(&cred, Some(local)), None, "no device");
}

/// What a long-lived socket waits on: nothing for a socket no login
/// opened; for the device's owner, the moment the first account exists.
#[tokio::test(start_paused = true)]
async fn a_login_ends_for_its_sockets_when_it_stops_standing() {
    let home = tempfile::tempdir().expect("tempdir");
    let (_, auth) = auth_at(home.path());
    let token = auth.sessions.issue(LOCAL_OWNER, None).await.expect("session").token;
    let digest = sessions::digest_of(&token);
    let watch = tokio::spawn(auth.clone().watch_login(Some((LOCAL_OWNER.into(), digest))));
    let nobody = tokio::spawn(auth.clone().watch_login(None));
    tokio::time::sleep(LOGIN_RECHECK * 3).await;
    assert!(!watch.is_finished(), "the owner stands while there is no account");
    auth.users.add("ada", "correct horse battery staple").await.expect("account");
    tokio::time::sleep(LOGIN_RECHECK * 2).await;
    assert!(watch.is_finished(), "and no longer once there is one");
    assert!(!nobody.is_finished(), "a socket no login opened is never ended for one");
    nobody.abort();
}

/// Revoking a session in this process wakes its socket watcher immediately,
/// without waiting for the 5 s `LOGIN_RECHECK` tick, while leaving other
/// live sessions untouched.
#[tokio::test]
async fn revoking_a_session_ends_its_watcher_immediately() {
    let home = tempfile::tempdir().expect("tempdir");
    let (_, auth) = auth_at(home.path());
    auth.users.add("ada", "correct horse battery staple").await.expect("account");
    let first = auth.sessions.issue("ada", None).await.expect("first").token;
    let second = auth.sessions.issue("ada", None).await.expect("second").token;
    let first_digest = sessions::digest_of(&first);
    let second_digest = sessions::digest_of(&second);

    let watch_first = tokio::spawn(auth.clone().watch_login(Some(("ada".into(), first_digest.clone()))));
    let watch_second = tokio::spawn(auth.clone().watch_login(Some(("ada".into(), second_digest))));
    tokio::task::yield_now().await;

    assert!(auth.sessions.revoke(&first_digest).await);
    tokio::time::timeout(Duration::from_millis(250), watch_first)
        .await
        .expect("revoked session's watcher must finish well before LOGIN_RECHECK")
        .expect("watcher task");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!watch_second.is_finished(), "another live session's watcher must stay open");
    watch_second.abort();
}

#[test]
fn a_query_parameter_is_found_wherever_it_sits() {
    assert_eq!(uri("/x?ticket=T").query_param("ticket").as_deref(), Some("T"));
    assert_eq!(uri("/x?a=1&ticket=T&b=2").query_param("ticket").as_deref(), Some("T"));
    assert_eq!(uri("/x?ticketing=T").query_param("ticket"), None);
    assert_eq!(uri("/x").query_param("ticket"), None);
}

/// A notify capability that proves whatever its function returns, on the
/// `POST /api/notify` route only.
struct Proves(fn() -> Option<NotifyGrant>);

impl CapabilityCredential<Option<NotifyGrant>> for Proves {
    fn matches(&self, method: &Method, path: &str) -> bool {
        method == Method::POST && path == "/api/notify"
    }

    fn verify<'a>(
        &'a self,
        _paths: &'a Paths,
        _instance: &'a str,
        _headers: &'a HeaderMap,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<NotifyGrant>> + Send + 'a>> {
        let grant = (self.0)();
        Box::pin(async move { grant })
    }
}

/// The notify capability reaches a handler only as the [`NotifyGrant`] the
/// guard inserts. A port that proves an [`AuthIdentity`] leaves no identity
/// in the request, only a grant holding it; a port that proves nothing
/// admits nothing; and the capability opens no other route.
#[tokio::test]
async fn the_notify_capability_reaches_a_handler_only_as_a_grant() {
    use gotcha::axum::body::Body;
    use tower_service::Service;

    /// What the handler finds in its request: a grant, an identity inside
    /// the grant, an identity of its own.
    async fn found(request: Request) -> String {
        let extensions = request.extensions();
        let grant = extensions.get::<NotifyGrant>();
        format!(
            "{} {} {}",
            grant.is_some(),
            grant.and_then(|grant| grant.get::<AuthIdentity>()).is_some(),
            extensions.get::<AuthIdentity>().is_some()
        )
    }

    async fn send(proves: Proves, method: &str, path: &str) -> (StatusCode, String) {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(home.path().to_path_buf(), "unittest");
        let instance = InstanceDirs::new(&paths.data_dir(), "unittest").expect("instance");
        let auth = Auth::new(
            &paths,
            &instance,
            &AuthSettings::default(),
            false,
            LoopbackCredentials {
                notify: Arc::new(proves),
                ..LoopbackCredentials::none()
            },
        );
        let mut router = gotcha::axum::Router::new()
            .route("/api/notify", gotcha::axum::routing::post(found))
            .route("/api/settings", gotcha::axum::routing::get(found))
            .layer(layer(auth));
        let request = gotcha::axum::http::Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .expect("request");
        let response = router.call(request).await.expect("infallible");
        let status = response.status();
        let body = gotcha::axum::body::to_bytes(response.into_body(), 1 << 16).await.expect("body");
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    let planted = || {
        Some(NotifyGrant::new(AuthIdentity {
            username: "ada".into(),
            token_sha256: None,
        }))
    };
    assert_eq!(
        send(Proves(planted), "POST", "/api/notify").await,
        (StatusCode::OK, "true true false".to_string()),
        "what the port proved stays inside the grant"
    );
    assert_eq!(
        send(Proves(|| None), "POST", "/api/notify").await.0,
        StatusCode::UNAUTHORIZED,
        "no grant, no admission"
    );
    assert_eq!(
        send(Proves(planted), "GET", "/api/settings").await.0,
        StatusCode::UNAUTHORIZED,
        "and no other route"
    );
}

/// An agent-bus capability is accepted only on its own routes from a
/// loopback peer, stays inside [`AgentsGrant`], and never turns into an
/// [`AuthIdentity`].
#[tokio::test]
async fn the_agents_port_admits_only_loopback_grants_and_never_hands_out_an_identity() {
    use gotcha::axum::body::Body;
    use gotcha::axum::extract::ConnectInfo;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use tower_service::Service;

    struct Proves(fn() -> Option<AgentsGrant>);
    impl CapabilityCredential<Option<AgentsGrant>> for Proves {
        fn matches(&self, method: &Method, path: &str) -> bool {
            method == Method::GET && path == "/api/agents"
        }

        fn verify<'a>(
            &'a self,
            _paths: &'a Paths,
            _instance: &'a str,
            _headers: &'a HeaderMap,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<AgentsGrant>> + Send + 'a>> {
            Box::pin(std::future::ready((self.0)()))
        }
    }

    async fn found(request: Request) -> String {
        let extensions = request.extensions();
        let grant = extensions.get::<AgentsGrant>();
        format!(
            "{} {} {}",
            grant.is_some(),
            grant.and_then(|grant| grant.get::<AuthIdentity>()).is_some(),
            extensions.get::<AuthIdentity>().is_some()
        )
    }

    async fn send(proves: Proves, path: &str, peer: Option<SocketAddr>) -> (StatusCode, String) {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(home.path().to_path_buf(), "unittest");
        let instance = InstanceDirs::new(&paths.data_dir(), "unittest").expect("instance");
        let auth = Auth::new(
            &paths,
            &instance,
            &AuthSettings::default(),
            false,
            LoopbackCredentials {
                agents: Arc::new(proves),
                ..LoopbackCredentials::none()
            },
        );
        let mut router = gotcha::axum::Router::new()
            .route("/api/agents", gotcha::axum::routing::get(found))
            .route("/api/settings", gotcha::axum::routing::get(found))
            .layer(layer(auth));
        let mut request = gotcha::axum::http::Request::builder()
            .method("GET")
            .uri(path)
            .body(Body::empty())
            .expect("request");
        if let Some(peer) = peer {
            request.extensions_mut().insert(ConnectInfo(peer));
        }
        let response = router.call(request).await.expect("infallible");
        let status = response.status();
        let body = gotcha::axum::body::to_bytes(response.into_body(), 1 << 16).await.expect("body");
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    let planted = || {
        Some(AgentsGrant::new(AuthIdentity {
            username: "peer".into(),
            token_sha256: None,
        }))
    };
    let loopback = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41234));
    let remote = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), 41234));

    assert_eq!(
        send(Proves(planted), "/api/agents", loopback).await,
        (StatusCode::OK, "true true false".to_string()),
        "a loopback grant admits /api/agents without conferring an AuthIdentity"
    );
    assert_eq!(
        send(Proves(planted), "/api/agents", remote).await.0,
        StatusCode::UNAUTHORIZED,
        "non-loopback peers are refused"
    );
    assert_eq!(
        send(Proves(planted), "/api/agents", None).await.0,
        StatusCode::UNAUTHORIZED,
        "an unknown peer is refused"
    );
    assert_eq!(
        send(Proves(|| None), "/api/agents", loopback).await.0,
        StatusCode::UNAUTHORIZED,
        "no grant, no admission"
    );
    assert_eq!(
        send(Proves(planted), "/api/settings", loopback).await.0,
        StatusCode::UNAUTHORIZED,
        "and no other route"
    );
}

/// Scoped session (`rhn1`) and agent-bus (`rha1`) tokens are refused with
/// `403` on `/api/mcp-servers/*` both when auth is on and when auth is off,
/// while unauthenticated callers still receive `401` when auth is on.
#[tokio::test]
async fn scoped_session_and_agent_tokens_get_403_on_mcp_server_routes() {
    use gotcha::axum::body::Body;
    use tower_service::Service;

    struct VerifiedNotify;
    impl CapabilityCredential<Option<NotifyGrant>> for VerifiedNotify {
        fn matches(&self, method: &Method, path: &str) -> bool {
            method == Method::POST && path == "/api/notify"
        }

        fn verify<'a>(
            &'a self,
            _paths: &'a Paths,
            _instance: &'a str,
            headers: &'a HeaderMap,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<NotifyGrant>> + Send + 'a>> {
            let matched = headers.bearer().as_deref() == Some("rhn1.valid");
            Box::pin(async move { matched.then(|| NotifyGrant::new("sess")) })
        }
    }

    struct VerifiedAgents;
    impl CapabilityCredential<Option<AgentsGrant>> for VerifiedAgents {
        fn matches(&self, method: &Method, path: &str) -> bool {
            method == Method::GET && path == "/api/agents"
        }

        fn verify<'a>(
            &'a self,
            _paths: &'a Paths,
            _instance: &'a str,
            headers: &'a HeaderMap,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<AgentsGrant>> + Send + 'a>> {
            let matched = headers.bearer().as_deref() == Some("rha1.valid");
            Box::pin(async move { matched.then(|| AgentsGrant::new("agent")) })
        }
    }

    struct VerifiedMcpProxy;
    impl CapabilityCredential<Result<McpProxyGrant, McpProxyRefusal>> for VerifiedMcpProxy {
        fn matches(&self, method: &Method, path: &str) -> bool {
            method == Method::POST && path.starts_with("/api/mcp-proxy/")
        }

        fn verify<'a>(
            &'a self,
            _paths: &'a Paths,
            _instance: &'a str,
            headers: &'a HeaderMap,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<McpProxyGrant, McpProxyRefusal>> + Send + 'a>> {
            let matched = headers.bearer().as_deref() == Some("rhm1.valid");
            Box::pin(async move { matched.then(|| McpProxyGrant::new("proxy")).ok_or(McpProxyRefusal::Invalid) })
        }
    }

    async fn call(auth_off: bool, token: Option<&str>, path: &str) -> StatusCode {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(home.path().to_path_buf(), "unittest");
        let instance = InstanceDirs::new(&paths.data_dir(), "unittest").expect("instance");
        let auth = Auth::new(
            &paths,
            &instance,
            &AuthSettings::default(),
            auth_off,
            LoopbackCredentials {
                notify: Arc::new(VerifiedNotify),
                agents: Arc::new(VerifiedAgents),
                mcp_proxy: Arc::new(VerifiedMcpProxy),
            },
        );
        let mut router = gotcha::axum::Router::new()
            .route("/api/mcp-servers/{id}", gotcha::axum::routing::put(|| async { "ok" }))
            .route("/api/settings", gotcha::axum::routing::get(|| async { "ok" }))
            .layer(layer(auth));
        let mut req = gotcha::axum::http::Request::builder()
            .method(if path.starts_with("/api/mcp-servers") { "PUT" } else { "GET" })
            .uri(path);
        if let Some(tok) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {tok}"));
        }
        router.call(req.body(Body::empty()).expect("request")).await.expect("infallible").status()
    }

    assert_eq!(call(false, Some("rhn1.valid"), "/api/mcp-servers/local").await, StatusCode::FORBIDDEN);
    assert_eq!(call(false, Some("rha1.valid"), "/api/mcp-servers/local").await, StatusCode::FORBIDDEN);
    assert_eq!(call(false, Some("rhm1.valid"), "/api/mcp-servers/local").await, StatusCode::FORBIDDEN);
    assert_eq!(call(false, Some("rha1.forged"), "/api/mcp-servers/local").await, StatusCode::UNAUTHORIZED);
    assert_eq!(call(false, Some("rhm1.forged"), "/api/mcp-servers/local").await, StatusCode::UNAUTHORIZED);
    assert_eq!(call(false, None, "/api/mcp-servers/local").await, StatusCode::UNAUTHORIZED);
    assert_eq!(call(false, Some("rha1.valid"), "/api/settings").await, StatusCode::UNAUTHORIZED);
    assert_eq!(call(false, Some("rhm1.valid"), "/api/settings").await, StatusCode::UNAUTHORIZED);

    // Even with auth.enabled = false, scoped session/agent/proxy tokens are refused with 403.
    assert_eq!(call(true, Some("rhn1.valid"), "/api/mcp-servers/local").await, StatusCode::FORBIDDEN);
    assert_eq!(call(true, Some("rha1.valid"), "/api/mcp-servers/local").await, StatusCode::FORBIDDEN);
    assert_eq!(call(true, Some("rhm1.valid"), "/api/mcp-servers/local").await, StatusCode::FORBIDDEN);
    assert_eq!(call(true, Some("rhm1.any"), "/api/mcp-servers/local").await, StatusCode::FORBIDDEN);
    assert_eq!(call(true, None, "/api/mcp-servers/local").await, StatusCode::OK);
}

/// An MCP proxy capability (`rhm1`) is accepted only on `/api/mcp-proxy/{id}`
/// from a direct loopback peer (never over the cloud bridge), stays inside
/// [`McpProxyGrant`], and never turns into an [`AuthIdentity`].
#[tokio::test]
async fn the_mcp_proxy_port_admits_only_direct_loopback_grants_and_never_hands_out_an_identity() {
    use gotcha::axum::body::Body;
    use gotcha::axum::extract::ConnectInfo;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use tower_service::Service;

    struct Proves(fn() -> Result<McpProxyGrant, McpProxyRefusal>);
    impl CapabilityCredential<Result<McpProxyGrant, McpProxyRefusal>> for Proves {
        fn matches(&self, method: &Method, path: &str) -> bool {
            method == Method::POST && path == "/api/mcp-proxy/example"
        }

        fn verify<'a>(
            &'a self,
            _paths: &'a Paths,
            _instance: &'a str,
            _headers: &'a HeaderMap,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<McpProxyGrant, McpProxyRefusal>> + Send + 'a>> {
            Box::pin(std::future::ready((self.0)()))
        }
    }

    async fn found(request: Request) -> String {
        let extensions = request.extensions();
        let grant = extensions.get::<McpProxyGrant>();
        format!(
            "{} {} {}",
            grant.is_some(),
            grant.and_then(|grant| grant.get::<AuthIdentity>()).is_some(),
            extensions.get::<AuthIdentity>().is_some()
        )
    }

    async fn send(proves: Proves, path: &str, peer: Option<SocketAddr>, bridged: bool) -> (StatusCode, String) {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(home.path().to_path_buf(), "unittest");
        let instance = InstanceDirs::new(&paths.data_dir(), "unittest").expect("instance");
        let auth = Auth::new(
            &paths,
            &instance,
            &AuthSettings::default(),
            false,
            LoopbackCredentials {
                mcp_proxy: Arc::new(proves),
                ..LoopbackCredentials::none()
            },
        );
        let internal = auth.internal_credential().to_string();
        let mut router = gotcha::axum::Router::new()
            .route("/api/mcp-proxy/example", gotcha::axum::routing::post(found))
            .route("/api/settings", gotcha::axum::routing::get(found))
            .layer(layer(auth));
        let mut builder = gotcha::axum::http::Request::builder()
            .method(if path.starts_with("/api/mcp-proxy") { "POST" } else { "GET" })
            .uri(path);
        if bridged {
            builder = builder
                .header(droppen_http::bridge::CREDENTIAL_HEADER, internal)
                .header(droppen_http::bridge::DEVICE_HEADER, "dev-1");
        }
        let mut request = builder.body(Body::empty()).expect("request");
        if let Some(peer) = peer {
            request.extensions_mut().insert(ConnectInfo(peer));
        }
        let response = router.call(request).await.expect("infallible");
        let status = response.status();
        let body = gotcha::axum::body::to_bytes(response.into_body(), 1 << 16).await.expect("body");
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    let planted = || {
        Ok(McpProxyGrant::new(AuthIdentity {
            username: "proxy".into(),
            token_sha256: None,
        }))
    };
    let loopback = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41234));
    let remote = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), 41234));

    assert_eq!(
        send(Proves(planted), "/api/mcp-proxy/example", loopback, false).await,
        (StatusCode::OK, "true true false".to_string()),
        "direct loopback rhm1 admits /api/mcp-proxy/{{id}} without conferring an AuthIdentity"
    );
    assert_eq!(
        send(Proves(planted), "/api/mcp-proxy/example", loopback, true).await,
        (StatusCode::OK, "false false true".to_string()),
        "cloud-bridged requests never receive an McpProxyGrant"
    );
    assert_eq!(
        send(Proves(planted), "/api/mcp-proxy/example", remote, false).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(Proves(planted), "/api/mcp-proxy/example", None, false).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, body) = send(Proves(|| Err(McpProxyRefusal::Invalid)), "/api/mcp-proxy/example", loopback, false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.contains("\"mcp_proxy_token_invalid\""), "{body}");
    let (status, body) = send(Proves(|| Err(McpProxyRefusal::Expired)), "/api/mcp-proxy/example", loopback, false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.contains("\"mcp_proxy_token_expired\""), "{body}");
    assert_eq!(send(Proves(planted), "/api/settings", loopback, false).await.0, StatusCode::UNAUTHORIZED);
}
