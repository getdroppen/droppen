//! Byte-exact wire checks for Gemini's `generateContent` request body and
//! headers.

use super::*;

fn build_request(model: &str, language: Option<&str>, key: &str, wav: &[u8]) -> reqwest::Request {
    let client = stub_client();
    let sent = provider(
        VoiceProviderKind::Gemini,
        "https://generativelanguage.googleapis.com/v1beta",
        model,
        language,
        key,
    );
    gemini::request(client.http(), &sent, wav).build().expect("gemini request")
}

fn body_bytes(request: &reqwest::Request) -> &[u8] {
    request.body().and_then(reqwest::Body::as_bytes).expect("in-memory request body")
}

#[test]
fn gemini_request_without_language_matches_wire_bytes_and_headers() {
    let request = build_request("gemini-transcribe-1", None, KEY, b"RIFF");
    assert_eq!(request.method(), reqwest::Method::POST);
    assert_eq!(
        request.url().as_str(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-transcribe-1:generateContent"
    );
    assert_eq!(request.headers()["content-type"], "application/json");
    assert_eq!(request.headers()["x-goog-api-key"], KEY);
    assert!(request.headers()["x-goog-api-key"].is_sensitive());
    assert!(request.headers().get("authorization").is_none());
    assert_eq!(
        body_bytes(&request),
        br#"{"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":"audio/wav","data":"UklGRg=="}}]}]}"#
    );
}

#[test]
fn gemini_request_with_language_matches_wire_bytes_and_headers() {
    let request = build_request("models/gemini-transcribe-1", Some("zh-Hant-TW"), KEY, b"RIFF");
    assert_eq!(request.method(), reqwest::Method::POST);
    assert_eq!(
        request.url().as_str(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-transcribe-1:generateContent"
    );
    assert_eq!(request.headers()["content-type"], "application/json");
    assert_eq!(request.headers()["x-goog-api-key"], KEY);
    assert!(request.headers()["x-goog-api-key"].is_sensitive());
    assert!(request.headers().get("authorization").is_none());
    assert_eq!(
        body_bytes(&request),
        br#"{"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":"audio/wav","data":"UklGRg=="}}]}],"generationConfig":{"audioTranscriptionConfig":{"languageCodes":["zh-Hant-TW"]}}}"#
    );
}

#[test]
fn gemini_request_escapes_special_characters_in_language_tag() {
    let request = build_request("gemini-transcribe-1", Some("en-\"US\"\\tag\n\t"), KEY, b"RIFF");
    assert_eq!(
        body_bytes(&request),
        br#"{"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":"audio/wav","data":"UklGRg=="}}]}],"generationConfig":{"audioTranscriptionConfig":{"languageCodes":["en-\"US\"\\tag\n\t"]}}}"#
    );
}
