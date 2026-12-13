//! Configuration and permission-mapping tests for macOS microphone support.

use std::path::Path;

use droppen_desktop_core::permission::PermissionKind as CorePermissionKind;
use droppen_desktop_lib::permission::map_tauri_kind;
use serde_json::Value;
use tauri::webview::PermissionKind as TauriPermissionKind;

fn read_manifest_file(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn tauri_config_wires_macos_info_plist_and_entitlements() {
    let conf: Value = serde_json::from_str(&read_manifest_file("tauri.conf.json")).expect("valid tauri.conf.json");
    let macos = &conf["bundle"]["macOS"];
    assert_eq!(macos["infoPlist"].as_str(), Some("./Info.plist"));
    assert_eq!(macos["entitlements"].as_str(), Some("./Entitlements.plist"));
}

#[test]
fn info_plist_declares_microphone_usage_description() {
    let plist = read_manifest_file("Info.plist");
    let marker = "<key>NSMicrophoneUsageDescription</key>";
    let after_key = plist.split_once(marker).expect("NSMicrophoneUsageDescription key present").1;
    let start = after_key.find("<string>").expect("opening <string> tag") + "<string>".len();
    let end = after_key[start..].find("</string>").expect("closing </string> tag") + start;
    let value = after_key[start..end].trim();
    assert!(!value.is_empty(), "NSMicrophoneUsageDescription must not be empty");
    assert!(
        value.to_ascii_lowercase().contains("microphone"),
        "usage description should explain microphone usage: {value}"
    );
}

#[test]
fn entitlements_plist_grants_only_audio_input() {
    let plist = read_manifest_file("Entitlements.plist");
    assert!(
        plist.contains("<key>com.apple.security.device.audio-input</key>"),
        "missing audio-input entitlement"
    );
    let after_key = plist
        .split_once("<key>com.apple.security.device.audio-input</key>")
        .expect("audio-input key")
        .1
        .trim_start();
    assert!(after_key.starts_with("<true/>"), "audio-input entitlement must be <true/>");

    // Ensure no unnecessary entitlements were added.
    assert_eq!(plist.matches("<key>").count(), 1, "Entitlements.plist should only declare audio-input");
    for unwanted in [
        "com.apple.security.cs.allow-jit",
        "com.apple.security.cs.allow-unsigned-executable-memory",
        "com.apple.security.device.camera",
        "com.apple.security.app-sandbox",
    ] {
        assert!(!plist.contains(unwanted), "unexpected entitlement {unwanted}");
    }
}

#[test]
fn notarise_script_applies_entitlements_to_app_only() {
    let script = read_manifest_file("../notarise.sh");
    assert!(
        script.contains("ENTITLEMENTS=$ROOT/desktop/src-tauri/Entitlements.plist"),
        "notarise.sh must point at desktop/src-tauri/Entitlements.plist"
    );
    let app_sign_line = script
        .lines()
        .find(|line| line.starts_with("codesign --force") && line.ends_with("\"$APP\""))
        .expect("codesign line for $APP");
    assert!(
        app_sign_line.contains("--entitlements \"$ENTITLEMENTS\""),
        "$APP codesign must pass --entitlements: {app_sign_line}"
    );
    let server_sign_line = script
        .lines()
        .find(|line| line.starts_with("codesign --force") && line.ends_with("\"$SERVER_BIN\""))
        .expect("codesign line for $SERVER_BIN");
    assert!(
        !server_sign_line.contains("--entitlements"),
        "$SERVER_BIN does not open the microphone and must not get entitlements: {server_sign_line}"
    );
}

#[test]
fn tauri_permission_kinds_map_strictly() {
    assert_eq!(map_tauri_kind(TauriPermissionKind::Microphone), CorePermissionKind::Microphone);
    assert_eq!(map_tauri_kind(TauriPermissionKind::Camera), CorePermissionKind::Camera);
    assert_eq!(map_tauri_kind(TauriPermissionKind::DisplayCapture), CorePermissionKind::DisplayCapture);
    assert_eq!(map_tauri_kind(TauriPermissionKind::Geolocation), CorePermissionKind::Other);
    assert_eq!(map_tauri_kind(TauriPermissionKind::Notifications), CorePermissionKind::Other);
    assert_eq!(map_tauri_kind(TauriPermissionKind::ClipboardRead), CorePermissionKind::Other);
    assert_eq!(map_tauri_kind(TauriPermissionKind::Other), CorePermissionKind::Other);
}
