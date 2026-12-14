//! The Linux app's microphone: what Tauri's permission callback leaves to
//! WebKitGTK, the guard every frame gets, and the build's GStreamer plugins
//! and checks.

use std::path::Path;

use droppen_desktop_lib::permission::{linux_fallback, FRAME_MEDIA_GUARD};
use serde_json::Value;
use tauri::webview::{PermissionKind as TauriPermissionKind, PermissionResponse};

/// The audio plugins the AppImage carries, and nothing else.
const PLUGINS: [&str; 10] = [
    "libgstcoreelements.so",
    "libgstaudioconvert.so",
    "libgstaudioresample.so",
    "libgstapp.so",
    "libgstvolume.so",
    "libgstplayback.so",
    "libgstpulseaudio.so",
    "libgstautodetect.so",
    "libgstinterleave.so",
    "libgstalsa.so",
];

fn read_manifest_file(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn media_requests_are_left_to_webkitgtk_and_the_rest_denied() {
    for kind in [
        TauriPermissionKind::Microphone,
        TauriPermissionKind::Camera,
        TauriPermissionKind::DisplayCapture,
    ] {
        assert_eq!(linux_fallback(kind), PermissionResponse::Default, "{kind:?}");
    }
    for kind in [
        TauriPermissionKind::Geolocation,
        TauriPermissionKind::Notifications,
        TauriPermissionKind::ClipboardRead,
        TauriPermissionKind::PointerLock,
        TauriPermissionKind::Other,
    ] {
        assert_eq!(linux_fallback(kind), PermissionResponse::Deny, "{kind:?}");
    }
}

#[test]
fn the_frame_guard_leaves_the_page_alone_and_seals_every_capture_call_in_a_frame() {
    let guard = FRAME_MEDIA_GUARD;
    let top_check = guard.find("if (window === window.top) return;").expect("the page itself is left alone");
    let first_seal = guard.find("seal(media,").expect("seals MediaDevices.prototype");
    assert!(top_check < first_seal, "the page check comes before any change");
    for call in ["getUserMedia", "getDisplayMedia", "enumerateDevices"] {
        assert!(
            guard.contains(&format!("seal(media, \"{call}\", refuse, true);")),
            "MediaDevices.prototype.{call} is not sealed"
        );
    }
    for call in ["getUserMedia", "webkitGetUserMedia"] {
        assert!(
            guard.contains(&format!("seal(navigatorPrototype, \"{call}\", refuseLegacy, false);")),
            "Navigator.prototype.{call} is not sealed where it exists"
        );
    }
    assert!(guard.contains("writable: false, configurable: false"), "a frame could put the call back");
    assert!(
        guard.contains("\"NotAllowedError\""),
        "a refusal is a NotAllowedError, as WebKit's own is"
    );
    assert!(guard.contains("window.MediaDevices && window.MediaDevices.prototype"));
}

/// What holds where the frame guard does not is the embedded app's
/// `<iframe allow>`; the end-to-end test frames an embedded app with the UI's,
/// word for word.
#[test]
fn the_embedded_apps_frame_refuses_capture_and_the_e2e_frames_it_so() {
    let ui = read_manifest_file("../../web/src/features/apps/app-frames.tsx");
    let allow = ui
        .lines()
        .find_map(|line| line.trim().strip_prefix("allow=\""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("the embedded app's <iframe allow>");
    for feature in ["microphone 'none'", "camera 'none'", "display-capture 'none'"] {
        assert!(allow.contains(feature), "the embedded app's frame does not refuse {feature}");
    }
    let e2e = read_manifest_file("../e2e-microphone-linux.sh");
    assert!(
        e2e.contains(&format!("element.allow = \"{allow}\";")),
        "the end-to-end test does not frame the embedded app as the UI does"
    );
}

#[test]
fn every_window_gets_the_guard_in_all_frames_and_the_linux_handler() {
    let window = read_manifest_file("src/window.rs");
    assert!(
        window.contains(
            "#[cfg(target_os = \"linux\")]\n    let builder = builder.initialization_script_for_all_frames(crate::permission::FRAME_MEDIA_GUARD);"
        ),
        "configure() must add the frame guard for all frames on Linux"
    );
    let build_window = window.split_once("fn build_window").expect("build_window").1;
    let build_window = build_window.split_once("\n}\n").expect("end of build_window").0;
    assert!(
        build_window.contains("crate::permission::install_linux_handler(&window,"),
        "every window built must get the Linux permission handler"
    );
}

#[test]
fn the_media_stream_is_on_without_webrtc_and_with_its_handler() {
    let permission = read_manifest_file("src/permission.rs");
    let linux = permission.split_once("mod linux {").expect("linux module").1;
    let connect = linux.find("connect_permission_request").expect("the handler is connected");
    let enable = linux.find("set_enable_media_stream(true)").expect("the media stream is turned on");
    assert!(connect < enable, "the media stream is never on without the handler");
    assert!(!permission.contains("set_enable_webrtc"), "voice input needs no WebRTC");
    let mock = linux.find("set_enable_mock_capture_devices(true)").expect("the e2e mock devices");
    let gate = linux[..mock]
        .rfind("#[cfg(feature = \"e2e\")]")
        .expect("mock devices only in an e2e build");
    assert!(linux[gate..mock].contains("MOCK_MEDIA_ENV"), "and only when the test asks for them");
}

/// The bundler copies the plugins it is pointed at (`GSTREAMER_PLUGINS_DIR`);
/// without `bundleMediaFramework` it copies none, and the .deb keeps the
/// dependencies the bundler finds itself (a `depends` list replaces them).
#[test]
fn the_appimage_bundles_gstreamer_and_the_deb_keeps_its_found_dependencies() {
    let conf: Value = serde_json::from_str(&read_manifest_file("tauri.linux.conf.json")).expect("valid tauri.linux.conf.json");
    assert_eq!(conf["bundle"]["linux"]["appimage"]["bundleMediaFramework"], Value::Bool(true));
    assert!(
        conf["bundle"]["linux"]["deb"].get("depends").is_none(),
        "a depends list replaces the found ones"
    );
}

#[test]
fn the_container_build_carries_the_audio_plugins_and_checks_them() {
    let build = read_manifest_file("../linux/build-in-container.sh");
    let list = build
        .lines()
        .find_map(|line| line.strip_prefix("GST_PLUGINS=\""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("a GST_PLUGINS=\"…\" line");
    let mut listed: Vec<&str> = list.split_whitespace().collect();
    listed.sort_unstable();
    let mut wanted: Vec<&str> = PLUGINS.iter().map(|file| &file["libgst".len()..file.len() - ".so".len()]).collect();
    wanted.sort_unstable();
    assert_eq!(listed, wanted, "exactly these: no PipeWire plugin, nothing of plugins-bad");
    assert!(build.contains("export GSTREAMER_PLUGINS_DIR=") && build.contains("export GSTREAMER_HELPERS_DIR="));
    assert!(
        build.contains("| AppRun | AppRun.wrapped | apprun-hooks/linuxdeploy-plugin-gtk.sh | apprun-hooks/linuxdeploy-plugin-gstreamer.sh \\"),
        "inspect_appimage must account for the GStreamer hook"
    );
    let needles = build
        .lines()
        .find(|line| line.trim_start().starts_with("for needle in DROPPEN_DESKTOP_TEST_CONTROL"))
        .expect("the release build's test-hook needles");
    assert!(
        needles.contains("DROPPEN_DESKTOP_MOCK_MEDIA"),
        "a release build must not carry the mock media switch"
    );

    let dockerfile = read_manifest_file("../linux/Dockerfile");
    assert!(dockerfile.contains("gstreamer1.0-alsa"), "the image installs the ALSA plugin it bundles");
    assert!(dockerfile.contains(" patchelf "), "the bundler's GStreamer plugin stops without patchelf");

    let smoke = read_manifest_file("../../.github/scripts/smoke-desktop-linux.sh");
    for plugin in PLUGINS {
        assert!(smoke.contains(plugin), "the smoke test does not check {plugin}");
    }
}

/// The macOS build never compiles the mock media switch in (Linux and e2e
/// only), so its release check refuses it while its e2e check does not ask
/// for it.
#[test]
fn the_macos_release_build_refuses_the_mock_media_switch() {
    let build = read_manifest_file("../build.sh");
    let hooks = build
        .lines()
        .find(|line| line.trim_start().starts_with("for needle in DROPPEN_DESKTOP_TEST_CONTROL"))
        .expect("the test hooks an e2e build must carry");
    assert!(
        !hooks.contains("DROPPEN_DESKTOP_MOCK_MEDIA"),
        "a macOS e2e build has no mock media switch to carry"
    );
    let release = build
        .split_once("\nelse\n  [ \"$HOOKS\" = 0 ]")
        .and_then(|(_, rest)| rest.split_once("\nfi\n"))
        .expect("the release build's hook checks")
        .0;
    assert!(
        release.contains("grep -aqF DROPPEN_DESKTOP_MOCK_MEDIA"),
        "a macOS release build must be refused with the mock media switch in it"
    );
}

#[test]
fn readme_appimage_names_the_gstreamer_hook_and_its_licence() {
    let readme = read_manifest_file("../linux/README.AppImage.in");
    assert!(readme.contains("apprun-hooks/linuxdeploy-plugin-gstreamer.sh"));
    assert!(readme.contains("Copyright (c) 2017 - Present Tauri Apps Contributors"));
    assert!(readme.contains("usr/lib/gstreamer-1.0"));
}
