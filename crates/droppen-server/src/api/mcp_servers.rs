//! The `/api/mcp-servers*` routes through the router as the server builds it:
//! bridge route classifications, `PluginCaller` refusal, and `RunHost::redact`
//! exact-value scrubbing of configured MCP secrets.

use droppen_agent::bridge::{classify, refusal, RouteClass, Standing, View};
use serde_json::json;
use tower_service::Service;

pub(super) async fn send(
    router: &mut gotcha::axum::Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let mut req = gotcha::axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1:8700");
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let body = match body {
        Some(v) => {
            req = req.header("content-type", "application/json");
            gotcha::axum::body::Body::from(serde_json::to_vec(&v).expect("encode"))
        }
        None => gotcha::axum::body::Body::empty(),
    };
    let mut req = req.body(body).expect("request");
    let peer: std::net::SocketAddr = "127.0.0.1:50000".parse().expect("peer");
    req.extensions_mut().insert(gotcha::axum::extract::ConnectInfo(peer));
    let response = router.call(req).await.expect("infallible");
    let status = response.status().as_u16();
    let bytes = gotcha::axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
    let parsed = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, parsed)
}

/// Bridge classification (`Use` for list, `Posture` for mutations and checks),
/// refusal of bridged plugin frames (`X-Rh-Plugin`), and end-to-end wiring from
/// `PUT /api/mcp-servers/{id}` into `RunHost::redact`.
#[tokio::test]
async fn mcp_routes_enforce_bridge_posture_plugin_refusal_and_host_redaction() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;

    let limited = Standing {
        admin: false,
        view: View::Fresh,
        controls: true,
    };
    let stale_admin = Standing {
        admin: true,
        view: View::Stale,
        controls: true,
    };
    let admin = Standing {
        admin: true,
        view: View::Fresh,
        controls: true,
    };

    assert_eq!(refusal("GET", "/api/mcp-servers", limited), None);
    for (method, path) in [
        ("GET", "/api/mcp-servers/import/candidates"),
        ("POST", "/api/mcp-servers/import/run"),
        ("PUT", "/api/mcp-servers/example-memory"),
        ("DELETE", "/api/mcp-servers/example-memory"),
        ("POST", "/api/mcp-servers/example-memory/check"),
        ("GET", "/api/mcp-servers/example-memory/check"),
    ] {
        assert_eq!(classify(method, path), Some(RouteClass::Posture), "{method} {path}");
        assert_eq!(refusal(method, path, limited).map(|r| r.answer().0), Some(403), "{method} {path}");
        assert_eq!(refusal(method, path, stale_admin).map(|r| r.answer().0), Some(412), "{method} {path}");
        assert_eq!(refusal(method, path, admin), None, "{method} {path}");
    }

    // A bridged request marked as a plugin (`X-Rh-Plugin`) is refused even if
    // it carries a valid cloud-bridge device credential.
    let cred = state.drive.auth.internal_credential().to_string();
    let plugin_headers = [
        (droppen_http::bridge::CREDENTIAL_HEADER, cred.as_str()),
        (droppen_http::bridge::DEVICE_HEADER, "d-1"),
        (droppen_http::bridge::PLUGIN_HEADER, "tasks"),
    ];
    let (status, _) = send(
        &mut router,
        "PUT",
        "/api/mcp-servers/from-plugin",
        &plugin_headers,
        Some(json!({ "transport": "stdio", "command": "/bin/echo" })),
    )
    .await;
    assert!(matches!(status, 403 | 404), "plugin frame must be refused: {status}");
    let (status, _) = send(&mut router, "GET", "/api/mcp-servers/import/candidates", &plugin_headers, None).await;
    assert!(matches!(status, 403 | 404), "plugin frame must be refused on import/candidates: {status}");
    let (status, _) = send(
        &mut router,
        "POST",
        "/api/mcp-servers/import/run",
        &plugin_headers,
        Some(json!({ "items": [{ "source": "local", "rawName": "example" }] })),
    )
    .await;
    assert!(matches!(status, 403 | 404), "plugin frame must be refused on import/run: {status}");

    // Saving HTTP and stdio MCP secrets wires them straight into `RunHost::redact`
    // (which backs ACP, Claude Code, and Codex stderr/error redaction).
    let http_secret = "example-hst-aaaaaaaa";
    let stdio_secret = "example-hst-bbbbbbbb";
    let (status, body) = send(
        &mut router,
        "PUT",
        "/api/mcp-servers/example-http",
        &[],
        Some(json!({
            "transport": "http",
            "url": "https://mcp.example.test/mcp",
            "headers": [{ "name": "Authorization", "value": format!("Bearer {http_secret}") }]
        })),
    )
    .await;
    assert_eq!(status, 200, "{body:#}");

    let (status, body) = send(
        &mut router,
        "PUT",
        "/api/mcp-servers/example-stdio",
        &[],
        Some(json!({
            "transport": "stdio",
            "command": "/usr/local/bin/example-mcp",
            "args": ["--api-key", "example-arg-cccccccc"],
            "env": format!("API_SECRET={stdio_secret}")
        })),
    )
    .await;
    assert_eq!(status, 200, "{body:#}");

    // L8: Use-class bridged device gets `argsCount` only, never `args`.
    let cloud_headers = [
        (droppen_http::bridge::CREDENTIAL_HEADER, cred.as_str()),
        (droppen_http::bridge::DEVICE_HEADER, "d-1"),
    ];
    let (status, cloud_list) = send(&mut router, "GET", "/api/mcp-servers", &cloud_headers, None).await;
    assert_eq!(status, 200, "{cloud_list:#}");
    let cloud_stdio = cloud_list["servers"]
        .as_array()
        .expect("servers")
        .iter()
        .find(|s| s["id"] == "example-stdio")
        .expect("example-stdio");
    assert!(cloud_stdio.get("args").is_none(), "cloud Use device must not receive args: {cloud_stdio:#}");
    assert_eq!(cloud_stdio["argsCount"], 2);

    let raw = format!(
        "stderr: failed auth Bearer {http_secret} (bare {http_secret}) and env {stdio_secret}"
    );
    let redacted = state.drive.injections.host.redact(&raw);
    assert!(!redacted.contains(http_secret), "RunHost::redact leaked http secret: {redacted}");
    assert!(!redacted.contains(stdio_secret), "RunHost::redact leaked stdio secret: {redacted}");
    assert_eq!(redacted, "stderr: failed auth [redacted] (bare [redacted]) and env [redacted]");
}
