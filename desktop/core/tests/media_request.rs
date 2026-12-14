//! Tests for [`droppen_desktop_core::permission::MediaRequest`]: what a
//! WebKitGTK media request's flags map to, and what the policy then decides
//! from the main frame's URL, the only origin WebKitGTK gives.

use droppen_desktop_core::permission::{decide, Decision, MediaRequest, Origin, PermissionKind};

const PORT: u16 = 51_234;

fn request(is_for_audio: bool, is_for_video: bool, is_for_display: bool) -> MediaRequest {
    MediaRequest {
        is_for_audio,
        is_for_video,
        is_for_display,
    }
}

#[test]
fn flags_map_to_one_kind_each() {
    assert_eq!(request(true, false, false).kind(), PermissionKind::Microphone);
    assert_eq!(request(false, true, false).kind(), PermissionKind::Camera);
    assert_eq!(request(true, true, false).kind(), PermissionKind::CameraAndMicrophone);
    assert_eq!(request(false, false, false).kind(), PermissionKind::Other);
    assert_eq!(MediaRequest::default().kind(), PermissionKind::Other, "no flag set is no known kind");
}

/// `getDisplayMedia` is the screen whatever else the request carries: with
/// its audio it is still not a microphone request.
#[test]
fn a_screen_capture_is_display_capture_whatever_else_it_asks_for() {
    for (audio, video) in [(false, false), (true, false), (false, true), (true, true)] {
        assert_eq!(
            request(audio, video, true).kind(),
            PermissionKind::DisplayCapture,
            "audio={audio} video={video} display=true"
        );
    }
}

#[test]
fn only_audio_from_the_local_servers_page_is_allowed() {
    let page = Origin::parse("http://127.0.0.1:51234/sessions/abc");
    assert_eq!(decide(page.as_ref(), request(true, false, false).kind(), Some(PORT)), Decision::Allow);
    for (audio, video, display) in [
        (false, true, false),
        (true, true, false),
        (false, false, true),
        (true, false, true),
        (true, true, true),
        (false, false, false),
    ] {
        assert_eq!(
            decide(page.as_ref(), request(audio, video, display).kind(), Some(PORT)),
            Decision::Deny,
            "audio={audio} video={video} display={display}"
        );
    }
}

#[test]
fn audio_from_any_other_page_is_denied() {
    let microphone = request(true, false, false).kind();
    for raw in [
        "http://127.0.0.1:8700/",
        "http://localhost:51234/",
        "https://127.0.0.1:51234/",
        "https://example.com/",
        "tauri://localhost/index.html",
        "about:blank",
        "file:///tmp/page.html",
    ] {
        assert_eq!(decide(Origin::parse(raw).as_ref(), microphone, Some(PORT)), Decision::Deny, "{raw}");
    }
    // No page URL, or no server yet.
    assert_eq!(decide(None, microphone, Some(PORT)), Decision::Deny);
    let page = Origin::parse("http://127.0.0.1:51234/");
    assert_eq!(decide(page.as_ref(), microphone, None), Decision::Deny);
}
