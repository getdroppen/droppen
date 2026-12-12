//! `POST /api/voice/transcribe` through the router as the server builds it:
//! `Use` on the bridge and allowed on a `blob` stream, refusal of plugin
//! frames and scoped tokens, the refusals' codes, the body cap, and a
//! recording sent to a provider stub on this computer with its text back and
//! the key nowhere in an answer.
//!
//! Every provider here is a row pointing at a stub on `127.0.0.1`, with the
//! drive's test switch on: no request can reach a provider's real address.

use std::sync::{Arc, Mutex};

use droppen_agent::bridge::{allowed, classify, refusal, RouteClass, Standing, View};
use droppen_drive::testing::voice_wav;
use droppen_drive::voice::MAX_AUDIO_BYTES;
use droppen_proto::mux::StreamClass;
use serde_json::{json, Value};
use tower_service::Service;

/// An obviously fake key, shaped like no pattern the redaction knows.
const KEY: &str = "fake-voice-route-key-aaaaaaaa";
const BOUNDARY: &str = "voice-route-test-boundary";

/// A multipart body holding `bytes` as its part `name`.
fn multipart(name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body =
        format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"voice.wav\"\r\nContent-Type: audio/wav\r\n\r\n")
            .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

async fn post(router: &mut gotcha::axum::Router, path: &str, headers: &[(&str, &str)], body: Vec<u8>) -> (u16, String) {
    let mut req = gotcha::axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "127.0.0.1:8700")
        .header("content-type", format!("multipart/form-data; boundary={BOUNDARY}"));
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let mut req = req.body(gotcha::axum::body::Body::from(body)).expect("request");
    let peer: std::net::SocketAddr = "127.0.0.1:50000".parse().expect("peer");
    req.extensions_mut().insert(gotcha::axum::extract::ConnectInfo(peer));
    let response = router.call(req).await.expect("infallible");
    let status = response.status().as_u16();
    let bytes = gotcha::axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// A provider stub on `127.0.0.1` answering every request with `status` and
/// `body`, and the `authorization` headers it was sent.
async fn stub(status: u16, body: Value) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let auth = Arc::clone(&seen);
    let app = gotcha::axum::Router::new().fallback(move |headers: gotcha::axum::http::HeaderMap| {
        let auth = Arc::clone(&auth);
        let body = body.clone();
        async move {
            let sent = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            auth.lock().expect("lock").push(sent);
            (
                gotcha::axum::http::StatusCode::from_u16(status).expect("status"),
                gotcha::axum::Json(body),
            )
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{port}/v1"), seen)
}

/// Store an OpenAI-style provider `id` at `base_url` (a stub) as the
/// default, and let transcriptions reach stubs on this computer.
fn store_stub_provider(state: &super::AppState, id: &str, base_url: &str) {
    let row = json!({ "kind": "openai", "label": "", "baseUrl": base_url, "apiKey": KEY, "model": "m-1",
        "createdAt": "2026-12-12T00:00:00.000Z", "updatedAt": "2026-12-12T00:00:00.000Z" });
    droppen_instance::db::at(state.drive.paths.instance_db())
        .put_voice_provider_row(id, &row.to_string(), true)
        .expect("row");
    state.drive.voice.allow_local_stubs();
}

#[test]
fn transcription_is_use_on_the_bridge_and_rides_the_blob_lane() {
    let limited = Standing {
        admin: false,
        view: View::Fresh,
        controls: true,
    };
    assert_eq!(classify("POST", "/api/voice/transcribe"), Some(RouteClass::Use));
    assert_eq!(refusal("POST", "/api/voice/transcribe?provider=openai", limited), None);
    assert!(allowed(StreamClass::Blob, "/api/voice/transcribe?provider=openai"));
    assert!(allowed(StreamClass::Rpc, "/api/voice/transcribe"));
}

#[tokio::test]
async fn scoped_callers_and_plugin_frames_are_refused() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let (base, seen) = stub(200, json!({ "text": "never" })).await;
    store_stub_provider(&state, "stub", &base);

    for token in ["rhn1.example", "rha1.example", "rhm1.example"] {
        let bearer = format!("Bearer {token}");
        let (status, text) = post(
            &mut router,
            "/api/voice/transcribe",
            &[("authorization", bearer.as_str())],
            multipart("audio", &voice_wav(300)),
        )
        .await;
        assert_eq!(status, 403, "{token}: {text}");
        assert!(text.contains(r#""error":"primary_credential_required""#), "{token}: {text}");
    }
    let cred = state.drive.auth.internal_credential().to_string();
    let plugin = [
        (droppen_http::bridge::CREDENTIAL_HEADER, cred.as_str()),
        (droppen_http::bridge::DEVICE_HEADER, "d-1"),
        (droppen_http::bridge::PLUGIN_HEADER, "tasks"),
    ];
    let (status, text) = post(&mut router, "/api/voice/transcribe", &plugin, multipart("audio", &voice_wav(300))).await;
    assert!(matches!(status, 403 | 404), "a plugin frame must be refused: {status} {text}");
    assert!(seen.lock().expect("lock").is_empty(), "nothing was sent");
}

#[tokio::test]
async fn a_recording_goes_to_the_provider_and_its_text_comes_back_without_the_key() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let (base, seen) = stub(200, json!({ "text": " hello from the stub " })).await;
    store_stub_provider(&state, "stub", &base);

    // A phone, through the cloud bridge.
    let cred = state.drive.auth.internal_credential().to_string();
    let cloud = [
        (droppen_http::bridge::CREDENTIAL_HEADER, cred.as_str()),
        (droppen_http::bridge::DEVICE_HEADER, "d-1"),
    ];
    let (status, text) = post(&mut router, "/api/voice/transcribe", &cloud, multipart("audio", &voice_wav(800))).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).expect("json"),
        json!({ "text": "hello from the stub", "providerId": "stub" })
    );
    assert!(!text.contains(KEY));
    assert_eq!(*seen.lock().expect("lock"), [format!("Bearer {KEY}")]);

    let (status, text) = post(
        &mut router,
        "/api/voice/transcribe?provider=stub",
        &[],
        multipart("audio", &voice_wav(800)),
    )
    .await;
    assert_eq!(status, 200, "{text}");
}

#[tokio::test]
async fn a_providers_refusal_is_its_code_and_its_words_without_the_key() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let (base, _) = stub(401, json!({ "error": { "message": format!("Incorrect API key provided: {KEY}") } })).await;
    store_stub_provider(&state, "bad-key", &base);
    let (status, text) = post(&mut router, "/api/voice/transcribe", &[], multipart("audio", &voice_wav(300))).await;
    assert_eq!(status, 502, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).expect("json"),
        json!({ "error": "invalid_key", "detail": "Incorrect API key provided: [redacted]" })
    );

    let (base, _) = stub(429, json!({ "error": { "message": "slow down", "code": "rate_limit_exceeded" } })).await;
    store_stub_provider(&state, "busy", &base);
    let (status, text) = post(
        &mut router,
        "/api/voice/transcribe?provider=busy",
        &[],
        multipart("audio", &voice_wav(300)),
    )
    .await;
    assert_eq!(status, 429, "{text}");
    assert!(text.contains(r#""error":"rate_limited""#), "{text}");
}

#[tokio::test]
async fn the_refusals_before_sending_carry_their_codes() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;

    let (status, text) = post(&mut router, "/api/voice/transcribe", &[], multipart("audio", &voice_wav(300))).await;
    assert_eq!((status, code_of(&text)), (409, "voice_no_provider".to_string()), "{text}");

    let (base, seen) = stub(200, json!({ "text": "never" })).await;
    store_stub_provider(&state, "stub", &base);
    let cases: Vec<(&str, Vec<u8>, u16, &str)> = vec![
        (
            "/api/voice/transcribe?provider=nope",
            multipart("audio", &voice_wav(300)),
            404,
            "voice_provider_not_found",
        ),
        ("/api/voice/transcribe", multipart("file", &voice_wav(300)), 400, "unsupported_audio"),
        (
            "/api/voice/transcribe",
            multipart("audio", b"RIFF....WAVEnot really"),
            400,
            "unsupported_audio",
        ),
        ("/api/voice/transcribe", multipart("audio", &voice_wav(50)), 400, "too_short"),
        ("/api/voice/transcribe", multipart("audio", &voice_wav(120_500)), 413, "too_long"),
        // Over the file cap, inside the route's body cap: the handler's own check.
        (
            "/api/voice/transcribe",
            multipart("audio", &vec![0; MAX_AUDIO_BYTES + 1]),
            413,
            "too_long",
        ),
        // Over the route's body cap: refused while the body is read, still with the code.
        (
            "/api/voice/transcribe",
            multipart("audio", &vec![0; MAX_AUDIO_BYTES + 128 * 1024]),
            413,
            "too_long",
        ),
    ];
    for (path, body, want_status, want_code) in cases {
        let (status, text) = post(&mut router, path, &[], body).await;
        assert_eq!(
            (status, code_of(&text)),
            (want_status, want_code.to_string()),
            "{path} {want_code}: {text}"
        );
        assert!(!text.contains(KEY));
    }
    assert!(seen.lock().expect("lock").is_empty(), "nothing was sent");
}

fn code_of(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_string))
        .unwrap_or_default()
}

mod contract_tests;
mod upload;
