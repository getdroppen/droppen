//! What voice input sends, pinned on both sides to one file,
//! `contract-request.multipart` beside this one: the request body the web
//! client sends for a fixed recording (`web/test/voice-contract.test.tsx`
//! says its encoder and composer still make it, byte for byte). Here the
//! file goes through the router as the server builds it to a provider stub
//! on this computer: the stub gets the file's WAV unchanged, and the text it
//! answers comes back as it gave it. The file cut short, or its recording
//! cut or changed, is refused with the code the client words, and nothing is
//! sent.

use gotcha::axum::body::{to_bytes, Body};
use gotcha::axum::http::Request;

use super::*;

/// The file. Its boundary is [`BOUNDARY`], the one [`post`] sends.
const REQUEST: &[u8] = include_bytes!("contract-request.multipart");

/// What the provider says, as it is to come back: only its ends would be
/// trimmed, and it has nothing there to trim.
const SAID: &str = "Fix the login: 500 after the session expires — 「変換」 \"quoted\"\nsecond line";

/// The audio part's head and the closing boundary, as the client writes them.
fn head() -> String {
    format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"audio\"; filename=\"recording.wav\"\r\nContent-Type: audio/wav\r\n\r\n")
}

fn tail() -> String {
    format!("\r\n--{BOUNDARY}--\r\n")
}

/// The recording inside the file.
fn recording() -> &'static [u8] {
    let (head, tail) = (head(), tail());
    assert!(REQUEST.starts_with(head.as_bytes()), "the file starts with the audio part's head");
    assert!(REQUEST.ends_with(tail.as_bytes()), "and ends with the closing boundary");
    &REQUEST[head.len()..REQUEST.len() - tail.len()]
}

/// The file with its recording replaced by `wav`.
fn with_recording(wav: &[u8]) -> Vec<u8> {
    [head().as_bytes(), wav, tail().as_bytes()].concat()
}

/// Requests a stub took: each one's content type and body.
type Taken = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// A provider stub on `127.0.0.1` answering every request with `{"text": SAID}`.
async fn recording_stub() -> (String, Taken) {
    let taken: Taken = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&taken);
    let app = gotcha::axum::Router::new().fallback(move |request: Request<Body>| {
        let seen = Arc::clone(&seen);
        async move {
            let (parts, body) = request.into_parts();
            let content_type = parts
                .headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let bytes = to_bytes(body, usize::MAX).await.expect("request body");
            seen.lock().expect("lock").push((content_type, bytes.to_vec()));
            gotcha::axum::Json(json!({ "text": SAID }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = gotcha::axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{port}/v1"), taken)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// The part `name` of a multipart `body` sent as `content_type`.
fn part(content_type: &str, body: &[u8], name: &str) -> Option<Vec<u8>> {
    let boundary = content_type.split("boundary=").nth(1)?.trim_matches('"');
    // Every delimiter but the first follows a line break: give it one too.
    let mut rest = [b"\r\n".as_slice(), body].concat();
    let delimiter = format!("\r\n--{boundary}");
    let wanted = format!("; name=\"{name}\"");
    while let Some(at) = find(&rest, delimiter.as_bytes()) {
        rest = rest[at + delimiter.len()..].to_vec();
        if rest.starts_with(b"--") {
            return None;
        }
        let end = find(&rest, delimiter.as_bytes())?;
        let section = &rest[..end];
        let split = find(section, b"\r\n\r\n")?;
        if String::from_utf8_lossy(&section[..split]).contains(&wanted) {
            return Some(section[split + 4..].to_vec());
        }
    }
    None
}

#[tokio::test]
async fn the_clients_request_reaches_the_provider_as_it_was_recorded() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let (base, taken) = recording_stub().await;
    store_stub_provider(&state, "stub", &base);

    let (status, text) = post(&mut router, "/api/voice/transcribe", &[], REQUEST.to_vec()).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).expect("json"),
        json!({ "text": SAID, "providerId": "stub" }),
        "the provider's text, as it said it"
    );

    let taken = taken.lock().expect("lock").clone();
    assert_eq!(taken.len(), 1, "one request to the provider");
    let (content_type, body) = &taken[0];
    let sent = part(content_type, body, "file").expect("the recording, as the provider's `file` part");
    assert!(
        sent == recording(),
        "the provider got the file's WAV unchanged: {} bytes, the file's {}",
        sent.len(),
        recording().len()
    );
}

#[tokio::test]
async fn the_file_cut_or_changed_is_refused_with_the_clients_codes_and_nothing_is_sent() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, mut router) = crate::api::test_support::guarded_router(home.path(), Some(false)).await;
    let (base, taken) = recording_stub().await;
    store_stub_provider(&state, "stub", &base);

    let wav = recording();
    // At 44.1 kHz: the header says another rate, the samples are the same.
    let mut resampled = wav.to_vec();
    resampled[24..28].copy_from_slice(&44_100u32.to_le_bytes());
    resampled[28..32].copy_from_slice(&88_200u32.to_le_bytes());
    let cases: Vec<(&str, Vec<u8>, u16, &str)> = vec![
        (
            "the recording a byte short",
            with_recording(&wav[..wav.len() - 1]),
            400,
            "unsupported_audio",
        ),
        ("the recording's header only", with_recording(&wav[..44]), 400, "unsupported_audio"),
        ("the recording at another rate", with_recording(&resampled), 400, "unsupported_audio"),
        (
            "the body cut in the recording",
            REQUEST[..REQUEST.len() / 2].to_vec(),
            400,
            "unsupported_audio",
        ),
        (
            "the body without its closing boundary",
            REQUEST[..REQUEST.len() - tail().len()].to_vec(),
            400,
            "unsupported_audio",
        ),
        (
            "the recording under another name",
            [head().replace("name=\"audio\"", "name=\"file\"").as_bytes(), wav, tail().as_bytes()].concat(),
            400,
            "unsupported_audio",
        ),
    ];
    for (what, body, want_status, want_code) in cases {
        let (status, text) = post(&mut router, "/api/voice/transcribe", &[], body).await;
        assert_eq!((status, code_of(&text)), (want_status, want_code.to_string()), "{what}: {text}");
    }
    assert!(taken.lock().expect("lock").is_empty(), "nothing was sent");
}
