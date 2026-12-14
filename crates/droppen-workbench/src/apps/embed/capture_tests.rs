//! The capture policy every embedded app's response carries.

use gotcha::axum::http::{header, HeaderMap, HeaderValue};

use super::{ProxyHeaders, FRAME_ANCESTORS, NO_CAPTURE, PERMISSIONS_POLICY};

#[test]
fn an_embedded_app_may_not_capture_audio_video_or_the_screen() {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));

    headers.reframe();

    assert_eq!(policies(&headers), [NO_CAPTURE], "an app that sets none still gets ours");
    for feature in ["microphone=()", "camera=()", "display-capture=()"] {
        assert!(NO_CAPTURE.contains(feature), "{feature} is not in {NO_CAPTURE}");
    }
    assert_eq!(
        headers[header::CONTENT_SECURITY_POLICY],
        FRAME_ANCESTORS,
        "the framing policy still applies"
    );
}

/// The app's own policy goes, and whatever else it forbade itself with it.
#[test]
fn ours_replaces_the_apps_own() {
    let mut headers = HeaderMap::new();
    headers.insert(PERMISSIONS_POLICY, HeaderValue::from_static("geolocation=(), microphone=(self)"));

    headers.reframe();

    assert_eq!(policies(&headers), [NO_CAPTURE]);
}

/// A malformed policy of the app's (here the old `Feature-Policy` syntax, on
/// two lines) would make a browser drop the whole header, ours included.
#[test]
fn a_malformed_policy_of_the_apps_leaves_only_ours() {
    let mut headers = HeaderMap::new();
    headers.append(PERMISSIONS_POLICY, HeaderValue::from_static("microphone 'self'"));
    headers.append(PERMISSIONS_POLICY, HeaderValue::from_static("camera=(\"https://a.example\""));

    headers.reframe();

    assert_eq!(policies(&headers), [NO_CAPTURE]);
}

fn policies(headers: &HeaderMap) -> Vec<&str> {
    headers
        .get_all(&PERMISSIONS_POLICY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect()
}
