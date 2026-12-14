//! Configuration, lockfile pin, and permission-fallback tests for macOS
//! microphone support.

use std::path::Path;

use droppen_desktop_core::permission::{Origin, PermissionKind as CorePermissionKind};
use droppen_desktop_lib::permission::{decide_tauri_fallback, map_tauri_kind};
use serde_json::Value;
use tauri::webview::{PermissionKind as TauriPermissionKind, PermissionResponse};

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
    let lower = value.to_ascii_lowercase();
    assert!(
        lower.contains("microphone") && lower.contains("voice input"),
        "usage description should state voice input and microphone usage: {value}"
    );
    assert!(
        lower.contains("agent sessions"),
        "usage description should disclose that agent sessions started by Droppen can also use the microphone: {value}"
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
fn notarise_and_build_scripts_apply_entitlements_to_app_only() {
    let notarise = read_manifest_file("../notarise.sh");
    assert!(
        notarise.contains("ENTITLEMENTS=$ROOT/desktop/src-tauri/Entitlements.plist"),
        "notarise.sh must point at desktop/src-tauri/Entitlements.plist"
    );
    let app_sign_line = notarise
        .lines()
        .find(|line| line.starts_with("codesign --force") && line.ends_with("\"$APP\""))
        .expect("codesign line for $APP");
    assert!(
        app_sign_line.contains("--entitlements \"$ENTITLEMENTS\""),
        "$APP codesign must pass --entitlements: {app_sign_line}"
    );
    let server_sign_line = notarise
        .lines()
        .find(|line| line.starts_with("codesign --force") && line.ends_with("\"$SERVER_BIN\""))
        .expect("codesign line for $SERVER_BIN");
    assert!(
        !server_sign_line.contains("--entitlements"),
        "$SERVER_BIN must not get entitlements: {server_sign_line}"
    );
    assert!(
        notarise.contains("must not carry codesign entitlements after signing"),
        "notarise.sh must verify the sidecar carries no entitlements"
    );

    let build = read_manifest_file("../build.sh");
    assert!(
        build.contains("must not carry codesign entitlements"),
        "build.sh must verify the sidecar carries no entitlements"
    );
    let sidecar_resign_lines: Vec<&str> = build
        .lines()
        .filter(|line| line.contains("codesign --force") && line.ends_with("\"$APP/Contents/MacOS/$BIN_NAME\""))
        .collect();
    assert_eq!(
        sidecar_resign_lines.len(),
        2,
        "build.sh should re-seal sidecar ad-hoc with hardened runtime and no entitlements on both --from-apps and single-arch paths: {sidecar_resign_lines:?}"
    );
    for line in sidecar_resign_lines {
        assert!(!line.contains("--entitlements"), "sidecar re-seal must not pass --entitlements: {line}");
        assert!(line.contains("--options runtime"), "sidecar re-seal must keep hardened runtime: {line}");
    }
    for var in ["APPLE_SIGNING_IDENTITY", "APPLE_ID", "APPLE_PASSWORD", "APPLE_TEAM_ID"] {
        assert!(build.contains(&format!("-u {var}")), "build.sh must unset {var} when calling cargo-tauri");
    }
}

#[test]
fn wry_version_is_pinned_for_wk_ui_delegate_selector_audit() {
    let lock = read_manifest_file("../Cargo.lock");
    let mut versions = Vec::new();
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        if line == "name = \"wry\"" {
            if let Some(version_line) = lines.next() {
                if let Some(ver) = version_line.strip_prefix("version = \"").and_then(|rest| rest.strip_suffix('"')) {
                    versions.push(ver.to_string());
                }
            }
        }
    }
    assert_eq!(
        versions,
        vec!["0.57.0".to_string()],
        "wry version changed in desktop/Cargo.lock (found {versions:?}); audit DroppenWebViewUIDelegate in desktop/src-tauri/src/permission.rs to verify all WKUIDelegate selectors implemented by wry are still forwarded"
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

#[test]
fn tauri_fallback_fails_closed_on_macos_when_delegate_is_inactive() {
    let local = Origin::parse("http://127.0.0.1:51234");
    let external = Origin::parse("https://example.com");

    // On macOS, Tauri's on_permission_request lacks WKSecurityOrigin / WKFrameInfo,
    // so reaching it must always deny (fail-closed) even for local-server microphone.
    for kind in [
        TauriPermissionKind::Microphone,
        TauriPermissionKind::Camera,
        TauriPermissionKind::DisplayCapture,
        TauriPermissionKind::Other,
    ] {
        assert_eq!(
            decide_tauri_fallback(true, local.as_ref(), kind, Some(51_234)),
            PermissionResponse::Deny,
            "macOS Tauri fallback must fail closed for {kind:?}"
        );
    }

    // On non-macOS, Tauri's callback delegates to the core origin+kind policy.
    assert_eq!(
        decide_tauri_fallback(false, local.as_ref(), TauriPermissionKind::Microphone, Some(51_234)),
        PermissionResponse::Allow
    );
    assert_eq!(
        decide_tauri_fallback(false, external.as_ref(), TauriPermissionKind::Microphone, Some(51_234)),
        PermissionResponse::Deny
    );
    assert_eq!(
        decide_tauri_fallback(false, local.as_ref(), TauriPermissionKind::Camera, Some(51_234)),
        PermissionResponse::Deny
    );
}
