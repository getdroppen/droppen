//! The capture policy every embedded app's response carries.

use gotcha::axum::http::{header, HeaderMap, HeaderValue};

use super::{ProxyHeaders, FRAME_ANCESTORS, NO_CAPTURE, PERMISSIONS_POLICY};

#[test]
fn an_embedded_app_may_not_capture_audio_video_or_the_screen() {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));

    headers.reframe();

    let policies: Vec<&str> = headers
        .get_all(&PERMISSIONS_POLICY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert_eq!(policies, [NO_CAPTURE], "an app that sets none still gets ours");
    for feature in ["microphone=()", "camera=()", "display-capture=()"] {
        assert!(NO_CAPTURE.contains(feature), "{feature} is not in {NO_CAPTURE}");
    }
    assert_eq!(
        headers[header::CONTENT_SECURITY_POLICY],
        FRAME_ANCESTORS,
        "the framing policy still applies"
    );
}

/// The app's own policy is kept — what else it forbids itself still holds —
/// and ours comes after it: of two values for one feature, the last wins.
#[test]
fn ours_comes_after_the_apps_own() {
    let mut headers = HeaderMap::new();
    headers.insert(PERMISSIONS_POLICY, HeaderValue::from_static("geolocation=(), microphone=(self)"));

    headers.reframe();

    let policies: Vec<&str> = headers
        .get_all(&PERMISSIONS_POLICY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert_eq!(policies, ["geolocation=(), microphone=(self)", NO_CAPTURE]);
}
