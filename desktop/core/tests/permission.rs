//! Unit tests for [`droppen_desktop_core::permission`].

use droppen_desktop_core::permission::{decide, decide_frame, Decision, FrameKind, FrameRequest, Origin, PermissionKind};
use url::Url;

const PORT: u16 = 51_234;

#[test]
fn allows_microphone_only_from_local_server_loopback_ipv4() {
    for raw in [
        "http://127.0.0.1:51234",
        "http://127.0.0.1:51234/",
        "http://127.0.0.1:51234/sessions/abc?tab=1",
        "HTTP://127.0.0.1:51234/",
    ] {
        let origin = Origin::parse(raw);
        assert!(origin.is_some(), "expected parsed origin for {raw}");
        assert_eq!(
            decide(origin.as_ref(), PermissionKind::Microphone, Some(PORT)),
            Decision::Allow,
            "should allow microphone for {raw}"
        );
    }

    let wk_ipv4 = Origin::from_security_origin("http", "127.0.0.1", i64::from(PORT));
    assert_eq!(decide(wk_ipv4.as_ref(), PermissionKind::Microphone, Some(PORT)), Decision::Allow);

    // Default HTTP port (0 in WKSecurityOrigin) matches only when the server is actually on port 80.
    let wk_default_http = Origin::from_security_origin("http", "127.0.0.1", 0);
    assert_eq!(decide(wk_default_http.as_ref(), PermissionKind::Microphone, Some(80)), Decision::Allow);
    assert_eq!(decide(wk_default_http.as_ref(), PermissionKind::Microphone, Some(PORT)), Decision::Deny);
}

#[test]
fn denies_wrong_port_and_missing_or_zero_server_port() {
    let origin = Origin::parse("http://127.0.0.1:51234");
    assert_eq!(decide(origin.as_ref(), PermissionKind::Microphone, Some(8700)), Decision::Deny);
    assert_eq!(decide(origin.as_ref(), PermissionKind::Microphone, None), Decision::Deny);
    assert_eq!(decide(origin.as_ref(), PermissionKind::Microphone, Some(0)), Decision::Deny);

    let default_port = Origin::parse("http://127.0.0.1/");
    assert_eq!(decide(default_port.as_ref(), PermissionKind::Microphone, Some(PORT)), Decision::Deny);
}

#[test]
fn denies_localhost_other_hosts_schemes_opaque_and_malformed_origins() {
    for raw in [
        "http://localhost:51234",
        "http://localhost:51234/sessions",
        "HTTP://LOCALHOST:51234/",
        "http://127.0.0.2:51234",
        "http://0.0.0.0:51234",
        "http://[::1]:51234",
        "http://localhost.evil.com:51234",
        "http://evil.localhost:51234",
        "http://localhost.:51234",
        "http://127.0.0.1.nip.io:51234",
        "https://127.0.0.1:51234",
        "https://localhost:51234",
        "https://example.com",
        "https://example.com:51234",
        "http://example.com:51234",
        "file:///Users/alice/index.html",
        "file://localhost/etc/passwd",
        "null",
        "",
        "tauri://localhost",
        "tauri://localhost/index.html",
        "about:blank",
        "about:srcdoc",
        "data:text/html,<h1>hi</h1>",
        "javascript:alert(1)",
        "blob:http://127.0.0.1:51234/550e8400-e29b-41d4-a716-446655440000",
        "http://user:pass@127.0.0.1:51234/",
        "http://user@localhost:51234/",
        "ws://127.0.0.1:51234/",
    ] {
        let origin = Origin::parse(raw);
        assert_eq!(
            decide(origin.as_ref(), PermissionKind::Microphone, Some(PORT)),
            Decision::Deny,
            "should deny microphone for {raw:?}"
        );
    }

    let wk_localhost = Origin::from_security_origin("HTTP", "LocalHost", i64::from(PORT));
    assert_eq!(
        decide(wk_localhost.as_ref(), PermissionKind::Microphone, Some(PORT)),
        Decision::Deny,
        "localhost must be denied to stay aligned with web::is_server"
    );

    // Explicit `None` origin (opaque/null).
    assert_eq!(decide(None, PermissionKind::Microphone, Some(PORT)), Decision::Deny);

    // `from_url` also rejects non-HTTP(S) schemes and userinfo.
    let blob_url = Url::parse("blob:http://127.0.0.1:51234/uuid").expect("valid blob url");
    assert_eq!(Origin::from_url(&blob_url), None);
    let file_url = Url::parse("file:///etc/hosts").expect("valid file url");
    assert_eq!(Origin::from_url(&file_url), None);
}

#[test]
fn denies_malformed_wk_security_origin_components() {
    // Opaque / null WKSecurityOrigin.
    assert_eq!(Origin::from_security_origin("", "", 0), None);
    assert_eq!(Origin::from_security_origin("http", "", 51234), None);
    assert_eq!(Origin::from_security_origin("", "127.0.0.1", 51234), None);

    // Out-of-range or negative ports.
    assert_eq!(Origin::from_security_origin("http", "127.0.0.1", -1), None);
    assert_eq!(Origin::from_security_origin("http", "127.0.0.1", 65_536), None);
    assert_eq!(Origin::from_security_origin("http", "127.0.0.1", i64::MAX), None);

    // Unknown default-port schemes.
    assert_eq!(Origin::from_security_origin("file", "localhost", 0), None);
    assert_eq!(Origin::from_security_origin("tauri", "localhost", 0), None);

    // Whitespace-padded host/protocol must not be silently trimmed into a match.
    let padded_host = Origin::from_security_origin("http", " 127.0.0.1", i64::from(PORT));
    assert_eq!(decide(padded_host.as_ref(), PermissionKind::Microphone, Some(PORT)), Decision::Deny);
    let padded_proto = Origin::from_security_origin(" http", "127.0.0.1", i64::from(PORT));
    assert_eq!(decide(padded_proto.as_ref(), PermissionKind::Microphone, Some(PORT)), Decision::Deny);
}

#[test]
fn denies_camera_display_capture_and_other_permissions_even_on_local_server() {
    let origin = Origin::parse("http://127.0.0.1:51234");
    for kind in [
        PermissionKind::Camera,
        PermissionKind::CameraAndMicrophone,
        PermissionKind::DisplayCapture,
        PermissionKind::Other,
    ] {
        assert_eq!(
            decide(origin.as_ref(), kind, Some(PORT)),
            Decision::Deny,
            "should deny {kind:?} even on local server"
        );
    }
}

#[test]
fn decide_frame_allows_only_main_frame_with_matching_local_server_origins() {
    let local_ipv4 = Origin::parse("http://127.0.0.1:51234");
    let local_host = Origin::parse("http://localhost:51234");
    let external = Origin::parse("https://evil.example");
    let wrong_port = Origin::parse("http://127.0.0.1:8700");

    // Main frame on local server (127.0.0.1) requesting microphone: allowed.
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Main,
                top_origin: local_ipv4.as_ref(),
                frame_origin: local_ipv4.as_ref(),
                webview_origin: local_ipv4.as_ref(),
                kind: PermissionKind::Microphone,
            },
            Some(PORT),
        ),
        Decision::Allow
    );

    // Main frame on localhost: denied (sidecar binds 127.0.0.1 only).
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Main,
                top_origin: local_host.as_ref(),
                frame_origin: local_host.as_ref(),
                webview_origin: local_host.as_ref(),
                kind: PermissionKind::Microphone,
            },
            Some(PORT),
        ),
        Decision::Deny
    );

    // External iframe inside a valid local-server main frame: denied.
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Sub,
                top_origin: local_ipv4.as_ref(),
                frame_origin: external.as_ref(),
                webview_origin: local_ipv4.as_ref(),
                kind: PermissionKind::Microphone,
            },
            Some(PORT),
        ),
        Decision::Deny
    );

    // Sandboxed / opaque (`null`) iframe inside a valid main frame: denied.
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Sub,
                top_origin: local_ipv4.as_ref(),
                frame_origin: None,
                webview_origin: local_ipv4.as_ref(),
                kind: PermissionKind::Microphone,
            },
            Some(PORT),
        ),
        Decision::Deny
    );

    // Same-origin subframe (e.g. embedded third-party app iframe): denied.
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Sub,
                top_origin: local_ipv4.as_ref(),
                frame_origin: local_ipv4.as_ref(),
                webview_origin: local_ipv4.as_ref(),
                kind: PermissionKind::Microphone,
            },
            Some(PORT),
        ),
        Decision::Deny
    );

    // Main frame with mismatched top_origin, frame_origin, or webview_origin: denied.
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Main,
                top_origin: external.as_ref(),
                frame_origin: local_ipv4.as_ref(),
                webview_origin: local_ipv4.as_ref(),
                kind: PermissionKind::Microphone,
            },
            Some(PORT),
        ),
        Decision::Deny
    );
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Main,
                top_origin: local_ipv4.as_ref(),
                frame_origin: external.as_ref(),
                webview_origin: local_ipv4.as_ref(),
                kind: PermissionKind::Microphone,
            },
            Some(PORT),
        ),
        Decision::Deny
    );
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Main,
                top_origin: local_ipv4.as_ref(),
                frame_origin: local_ipv4.as_ref(),
                webview_origin: wrong_port.as_ref(),
                kind: PermissionKind::Microphone,
            },
            Some(PORT),
        ),
        Decision::Deny
    );
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Main,
                top_origin: local_ipv4.as_ref(),
                frame_origin: local_ipv4.as_ref(),
                webview_origin: None,
                kind: PermissionKind::Microphone,
            },
            Some(PORT),
        ),
        Decision::Deny
    );

    // Main frame on local server asking for camera or combined camera+mic: denied.
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Main,
                top_origin: local_ipv4.as_ref(),
                frame_origin: local_ipv4.as_ref(),
                webview_origin: local_ipv4.as_ref(),
                kind: PermissionKind::Camera,
            },
            Some(PORT),
        ),
        Decision::Deny
    );
    assert_eq!(
        decide_frame(
            &FrameRequest {
                frame: FrameKind::Main,
                top_origin: local_ipv4.as_ref(),
                frame_origin: local_ipv4.as_ref(),
                webview_origin: local_ipv4.as_ref(),
                kind: PermissionKind::CameraAndMicrophone,
            },
            Some(PORT),
        ),
        Decision::Deny
    );
}
