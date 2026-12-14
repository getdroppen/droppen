//! The GStreamer hook's variables (`apprun-hooks/linuxdeploy-plugin-gstreamer.sh`,
//! which the AppImage carries for the microphone's audio plugins) stay with
//! the app: what it starts gets none of them, the one that names no path
//! (`GST_REGISTRY_REUSE_PLUGIN_SCANNER`) included.

use std::ffi::OsString;
use std::path::Path;

use droppen_desktop_core::appimage::{outside_appimage, SET};

const MOUNT: &str = "/tmp/.mount_DroppeGs7Hk2";

/// What the hook exports, word for word but for `${APPDIR}`.
const HOOK: [(&str, &str); 5] = [
    ("GST_REGISTRY_REUSE_PLUGIN_SCANNER", "no"),
    ("GST_PLUGIN_SYSTEM_PATH_1_0", "${APPDIR}/usr/lib/gstreamer-1.0"),
    ("GST_PLUGIN_PATH_1_0", "${APPDIR}/usr/lib/gstreamer-1.0"),
    (
        "GST_PLUGIN_SCANNER_1_0",
        "${APPDIR}/usr/lib/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner",
    ),
    ("GST_PTP_HELPER_1_0", "${APPDIR}/usr/lib/gstreamer1.0/gstreamer-1.0/gst-ptp-helper"),
];

fn var(name: &str, value: &str) -> (OsString, OsString) {
    (OsString::from(name), OsString::from(value))
}

fn hook_env() -> Vec<(OsString, OsString)> {
    HOOK.iter().map(|(name, value)| var(name, &value.replace("${APPDIR}", MOUNT))).collect()
}

#[test]
fn every_variable_the_hook_exports_is_one_apprun_sets() {
    for (name, _) in HOOK {
        assert!(SET.contains(&name), "{name} is not in appimage::SET");
    }
}

#[test]
fn what_the_app_starts_gets_none_of_the_hooks_variables() {
    let mut env = hook_env();
    env.push(var("HOME", "/home/me"));
    env.push(var("APPDIR", MOUNT));
    env.push(var("XDG_RUNTIME_DIR", "/run/user/1000"));
    // The desktop's own GStreamer setting, which the hook does not touch.
    env.push(var("GST_DEBUG", "2"));
    let mut restored = outside_appimage(env, Path::new(MOUNT));
    restored.sort();
    assert_eq!(
        restored,
        vec![var("GST_DEBUG", "2"), var("HOME", "/home/me"), var("XDG_RUNTIME_DIR", "/run/user/1000")]
    );
}

/// They go by name, not by the path they hold: the hook wrote over whatever
/// the desktop had, so nothing of theirs is the desktop's to keep.
#[test]
fn they_go_by_name_whatever_they_hold() {
    let restored = outside_appimage(hook_env(), Path::new("/tmp/.mount_SomeOther"));
    assert!(restored.is_empty(), "left with another mount's APPDIR: {restored:?}");
}
