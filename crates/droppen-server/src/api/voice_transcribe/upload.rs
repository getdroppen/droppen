//! What the route makes of a body before a recording is read out of it: a
//! body that is no multipart is `unsupported_audio`, answered after the
//! caller is checked; a recording is refused as soon as its bytes say it is
//! too long, without waiting for the rest; and the route's body cap holds
//! for a part of any name.

use std::time::Duration;

use futures_util::StreamExt as _;
use gotcha::axum::body::Body;

use super::*;

/// How long a refusal may take: one that waits for the rest of the body
/// never comes.
const PROMPT: Duration = Duration::from_secs(5);

/// Post `body` with `content_type` (or none) and the extra `headers`.
async fn post_body(router: &mut gotcha::axum::Router, content_type: Option<&str>, headers: &[(&str, &str)], body: Body) -> (u16, String) {
    let mut req = gotcha::axum::http::Request::builder()
        .method("POST")
        .uri("/api/voice/transcribe")
        .header("host", "127.0.0.1:8700");
    if let Some(content_type) = content_type {
        req = req.header("content-type", content_type);
    }
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let mut req = req.body(body).expect("request");
    let peer: std::net::SocketAddr = "127.0.0.1:50000".parse().expect("peer");
    req.extensions_mut().insert(gotcha::axum::extract::ConnectInfo(peer));
    let response = router.call(req).await.expect("infallible");
    let status = response.status().as_u16();
    let bytes = gotcha::axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// A body that sends `pieces` and then nothing more, never ending.
fn stalled(pieces: Vec<Vec<u8>>) -> Body {
    let pieces = futures_util::stream::iter(pieces.into_iter().map(Ok::<_, std::io::Error>));
    Body::from_stream(pieces.chain(futures_util::stream::pending()))
}

/// The opening of a multipart body whose `audio` part follows.
fn audio_part_head() -> Vec<u8> {
    format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"audio\"; filename=\"voice.wav\"\r\nContent-Type: audio/wav\r\n\r\n").into_bytes()
}

#[tokio::test]
async fn a_body_that_is_no_multipart_is_unsupported_audio() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let (base, seen) = stub(200, json!({ "text": "never" })).await;
    store_stub_provider(&state, "stub", &base);
    let wav = multipart("audio", &voice_wav(300));
    for content_type in [Some("multipart/form-data"), Some("application/json"), Some("audio/wav"), None] {
        let (status, text) = post_body(&mut router, content_type, &[], Body::from(wav.clone())).await;
        let answer: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(
            (status, code_of(&text)),
            (400, "unsupported_audio".to_string()),
            "{content_type:?}: {text}"
        );
        assert!(answer["hint"].as_str().is_some_and(|hint| hint.contains("multipart/form-data")), "{text}");
    }
    // The caller is checked first: a scoped token is refused as one.
    let bearer = [("authorization", "Bearer rhn1.example")];
    let (status, text) = post_body(&mut router, Some("multipart/form-data"), &bearer, Body::from(wav)).await;
    assert_eq!(status, 403, "{text}");
    assert!(seen.lock().expect("lock").is_empty(), "nothing was sent");
}

/// The header of a recording that says 121 s and a second of samples, then
/// nothing: refused at once, not when the upload ends.
#[tokio::test]
async fn a_recording_whose_header_says_too_long_is_refused_before_the_rest_arrives() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let (base, seen) = stub(200, json!({ "text": "never" })).await;
    store_stub_provider(&state, "stub", &base);
    let mut wav = voice_wav(1_000);
    wav[40..44].copy_from_slice(&(121u32 * 32_000).to_le_bytes());
    let content_type = format!("multipart/form-data; boundary={BOUNDARY}");
    let body = stalled(vec![audio_part_head(), wav]);
    let answer = tokio::time::timeout(PROMPT, post_body(&mut router, Some(&content_type), &[], body)).await;
    let (status, text) = answer.expect("refused without waiting for the rest");
    assert_eq!((status, code_of(&text)), (413, "too_long".to_string()), "{text}");
    assert!(seen.lock().expect("lock").is_empty(), "nothing was sent");
}

/// One byte past the file cap, then nothing: refused there, short of the
/// route's body cap.
#[tokio::test]
async fn an_upload_past_the_file_cap_is_refused_at_once() {
    let home = tempfile::tempdir().expect("tempdir");
    let (_state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let mut pieces = vec![audio_part_head()];
    pieces.extend((0..MAX_AUDIO_BYTES / (64 * 1024)).map(|_| vec![0; 64 * 1024]));
    pieces.push(vec![0]);
    let content_type = format!("multipart/form-data; boundary={BOUNDARY}");
    let answer = tokio::time::timeout(PROMPT, post_body(&mut router, Some(&content_type), &[], stalled(pieces))).await;
    let (status, text) = answer.expect("refused without waiting for the rest");
    assert_eq!((status, code_of(&text)), (413, "too_long".to_string()), "{text}");
}

/// A part that is not `audio` is held to the route's body cap too.
#[tokio::test]
async fn a_part_of_another_name_past_the_body_cap_is_too_long() {
    let home = tempfile::tempdir().expect("tempdir");
    let (_state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let body = multipart("notes", &vec![0; MAX_AUDIO_BYTES + 128 * 1024]);
    let (status, text) = post(&mut router, "/api/voice/transcribe", &[], body).await;
    assert_eq!((status, code_of(&text)), (413, "too_long".to_string()), "{text}");
}

/// The bridge holds a recording to the route's own cap, and past it answers
/// what the route answers on this computer.
#[tokio::test]
async fn the_bridge_caps_a_recording_as_the_route_does() {
    let cap = droppen_agent::bridge::body_cap("POST", "/api/voice/transcribe");
    assert_eq!(cap.max, droppen_drive::voice::TRANSCRIBE_BODY_MAX);
    assert_eq!(droppen_agent::bridge::TRANSCRIBE_BODY_MAX, droppen_drive::voice::TRANSCRIBE_BODY_MAX);
    let home = tempfile::tempdir().expect("tempdir");
    let (_state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let body = multipart("audio", &vec![0; MAX_AUDIO_BYTES + 128 * 1024]);
    let (status, text) = post(&mut router, "/api/voice/transcribe", &[], body).await;
    let routes: Value = serde_json::from_str(&text).expect("json");
    let (bridge_status, bridges) = cap.too_large().expect("the route's own answer");
    assert_eq!(
        (bridge_status, &bridges["error"], &bridges["hint"]),
        (status, &routes["error"], &routes["hint"]),
        "{text}"
    );
}
