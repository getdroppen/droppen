//! The `/api/voice/*` routes through the router as the server builds it:
//! bridge route classifications, refusal of plugin frames and scoped tokens,
//! no key in any response or refusal, and `RunHost::redact` exact-value
//! scrubbing of stored keys.

use droppen_agent::bridge::{RouteClass, Standing, View, classify, refusal};
use serde_json::json;
use tower_service::Service;

/// An obviously fake key, shaped like no pattern the redaction knows.
const KEY: &str = "fake-voice-server-key-aaaaaaaa";

async fn send(
    router: &mut gotcha::axum::Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<serde_json::Value>,
) -> (u16, String) {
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
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The list is `Use`; every change is `Posture`, refused to a limited device
/// and to an admin whose view is stale.
#[test]
fn voice_routes_are_classified_use_to_read_and_posture_to_change() {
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
    assert_eq!(classify("GET", "/api/voice/providers"), Some(RouteClass::Use));
    assert_eq!(refusal("GET", "/api/voice/providers", limited), None);
    for (method, path) in [
        ("PUT", "/api/voice/providers/openai"),
        ("PUT", "/api/voice/providers/openai?create=true"),
        ("DELETE", "/api/voice/providers/openai"),
        ("PUT", "/api/voice/default"),
    ] {
        assert_eq!(classify(method, path), Some(RouteClass::Posture), "{method} {path}");
        assert_eq!(refusal(method, path, limited).map(|r| r.answer().0), Some(403), "{method} {path}");
        assert_eq!(refusal(method, path, stale_admin).map(|r| r.answer().0), Some(412), "{method} {path}");
        assert_eq!(refusal(method, path, admin), None, "{method} {path}");
    }
}

/// Through the router as served with sign-in off (the case where the guard
/// lets a loopback caller through): scoped tokens and plugin frames are
/// refused by the routes themselves, the key never comes back, and a stored
/// key is scrubbed by `RunHost::redact`.
#[tokio::test]
async fn voice_routes_refuse_scoped_callers_and_never_return_a_key() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;

    let put = json!({ "kind": "openai", "apiKey": KEY });
    for token in ["rhn1.example", "rha1.example", "rhm1.example"] {
        let bearer = format!("Bearer {token}");
        let headers = [("authorization", bearer.as_str())];
        for (method, path, body) in [
            ("GET", "/api/voice/providers", None),
            ("PUT", "/api/voice/providers/openai?create=true", Some(put.clone())),
            ("DELETE", "/api/voice/providers/openai", None),
            ("PUT", "/api/voice/default", Some(json!({ "id": "openai" }))),
        ] {
            let (status, text) = send(&mut router, method, path, &headers, body).await;
            assert_eq!(status, 403, "{token} {method} {path}: {text}");
        }
    }

    let cred = state.drive.auth.internal_credential().to_string();
    let plugin_headers = [
        (droppen_http::bridge::CREDENTIAL_HEADER, cred.as_str()),
        (droppen_http::bridge::DEVICE_HEADER, "d-1"),
        (droppen_http::bridge::PLUGIN_HEADER, "tasks"),
    ];
    for (method, path, body) in [
        ("GET", "/api/voice/providers", None),
        ("PUT", "/api/voice/providers/openai?create=true", Some(put.clone())),
    ] {
        let (status, text) = send(&mut router, method, path, &plugin_headers, body).await;
        assert!(matches!(status, 403 | 404), "a plugin frame must be refused: {status} {text}");
    }

    let (status, text) = send(&mut router, "PUT", "/api/voice/providers/openai?create=true", &[], Some(put.clone())).await;
    assert_eq!(status, 200, "{text}");
    assert!(!text.contains(KEY), "{text}");
    assert!(text.contains(r#""hasKey":true"#), "{text}");

    // A device on the cloud bridge reads the list without the key.
    let cloud_headers = [
        (droppen_http::bridge::CREDENTIAL_HEADER, cred.as_str()),
        (droppen_http::bridge::DEVICE_HEADER, "d-1"),
    ];
    let (status, text) = send(&mut router, "GET", "/api/voice/providers", &cloud_headers, None).await;
    assert_eq!(status, 200, "{text}");
    assert!(!text.contains(KEY), "{text}");
    assert!(text.contains(r#""defaultId":"openai""#), "{text}");

    // Adding it again is a conflict, not an overwrite.
    let (status, text) = send(&mut router, "PUT", "/api/voice/providers/openai?create=true", &[], Some(put)).await;
    assert_eq!(status, 409, "{text}");
    assert!(text.contains(r#""error":"voice_provider_exists""#), "{text}");

    // Refusals do not quote the key they were sent, and carry a code.
    for (body, code) in [
        (
            json!({ "kind": "openai", "baseUrl": "https://192.168.1.5/v1", "apiKey": KEY }),
            Some("voice_base_url_not_public"),
        ),
        (json!({ "apiKey": format!("{KEY} and more") }), Some("voice_invalid_api_key")),
        (json!({ "apiKey": null }), None),
    ] {
        let (status, text) = send(&mut router, "PUT", "/api/voice/providers/openai", &[], Some(body.clone())).await;
        assert_eq!(status, 400, "{body}: {text}");
        assert!(!text.contains(KEY), "{body}: {text}");
        if let Some(code) = code {
            assert!(text.contains(&format!(r#""error":"{code}""#)), "{body}: {text}");
        }
    }

    let raw = format!("transcription failed: invalid api key {KEY}");
    assert_eq!(
        state.drive.injections.host.redact(&raw),
        "transcription failed: invalid api key [redacted]"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(state.drive.paths.instance_db()).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the database holding the key is 0600");
    }
}
