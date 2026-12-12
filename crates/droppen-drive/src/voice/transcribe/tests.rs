//! Each adapter's request and answer against a stub on this computer, the
//! error table row by row, and what never leaves: the key to a second hop,
//! into an answer, a refusal or a log line.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use gotcha::axum::body::{to_bytes, Body};
use gotcha::axum::http::{HeaderMap, Request, Response};
use serde_json::{json, Value};

use droppen_base::outbound::{endpoint_client_for_tests, EndpointClient};
use droppen_instance::paths::Paths;

use super::*;
use crate::testing::voice_wav;
use crate::voice::{AudioRefusal, TranscribeError, VoiceProviders};

/// An obviously fake key.
const KEY: &str = "fake-voice-transcribe-key-aaaaaaaa";
/// Another provider's, stored beside it.
const OTHER_KEY: &str = "fake-voice-other-key-bbbbbbbb";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One request a stub took.
#[derive(Debug, Clone)]
struct Taken {
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

/// A provider stub on `127.0.0.1` answering every request alike.
struct Stub {
    port: u16,
    taken: Arc<Mutex<Vec<Taken>>>,
}

impl Stub {
    async fn answering(status: u16, body: &str, headers: &[(&str, &str)]) -> Self {
        let taken = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&taken);
        let body = body.to_string();
        let headers: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let app = gotcha::axum::Router::new().fallback(move |request: Request<Body>| {
            let seen = Arc::clone(&seen);
            let body = body.clone();
            let headers = headers.clone();
            async move {
                let (parts, request_body) = request.into_parts();
                let bytes = to_bytes(request_body, usize::MAX).await.expect("request body");
                lock(&seen).push(Taken {
                    path: parts.uri.to_string(),
                    headers: parts.headers,
                    body: bytes.to_vec(),
                });
                let mut response = Response::builder().status(status).header("content-type", "application/json");
                for (name, value) in &headers {
                    response = response.header(name.as_str(), value.as_str());
                }
                response.body(Body::from(body)).expect("response")
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, app).await;
        });
        Self { port, taken }
    }

    fn base(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn taken(&self) -> Vec<Taken> {
        lock(&self.taken).clone()
    }

    fn only(&self) -> Taken {
        let taken = self.taken();
        assert_eq!(taken.len(), 1, "{taken:#?}");
        taken[0].clone()
    }
}

/// A multipart part: its file name, content type and bytes.
type PartOf = (Option<String>, Option<String>, Vec<u8>);

/// The parts of a multipart body, by name.
fn parts(taken: &Taken) -> BTreeMap<String, PartOf> {
    let content_type = taken.headers["content-type"].to_str().expect("content type");
    let boundary = content_type.split("boundary=").nth(1).expect("boundary");
    let delimiter = format!("--{boundary}");
    let mut out = BTreeMap::new();
    for section in split(&taken.body, delimiter.as_bytes()).into_iter().skip(1) {
        if section.starts_with(b"--") {
            break;
        }
        let section = section.strip_prefix(b"\r\n").unwrap_or(section);
        let at = find(section, b"\r\n\r\n").expect("a part's head");
        let head = String::from_utf8_lossy(&section[..at]).into_owned();
        let mut content = section[at + 4..].to_vec();
        if content.ends_with(b"\r\n") {
            content.truncate(content.len() - 2);
        }
        let disposition = head.lines().next().unwrap_or_default();
        let attribute = |key: &str| {
            disposition
                .split(';')
                .map(str::trim)
                .find_map(|part| part.strip_prefix(&format!("{key}=\"")))
                .map(|value| value.trim_end_matches('"').to_string())
        };
        let content_type = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-type").then(|| value.trim().to_string())
        });
        out.insert(attribute("name").expect("name"), (attribute("filename"), content_type, content));
    }
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn split<'a>(mut haystack: &'a [u8], delimiter: &[u8]) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    while let Some(at) = find(haystack, delimiter) {
        out.push(&haystack[..at]);
        haystack = &haystack[at + delimiter.len()..];
    }
    out.push(haystack);
    out
}

fn provider(kind: VoiceProviderKind, base_url: &str, model: &str, language: Option<&str>, key: &str) -> VoiceProvider {
    VoiceProvider {
        id: "stub".into(),
        kind,
        label: "Stub".into(),
        base_url: base_url.into(),
        api_key: serde_json::from_value(json!(key)).expect("key"),
        model: model.into(),
        language: language.map(str::to_string),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

/// The client transcriptions to a stub go out on: the server's own, with
/// loopback allowed.
fn stub_client() -> EndpointClient {
    droppen_base::outbound::endpoint_client(Duration::from_secs(10), "test", true).expect("client")
}

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// A client on which every name resolves to `answer`, with loopback allowed
/// or not, through `proxy` or directly: no DNS server is asked.
fn resolving(answer: &[IpAddr], allow_loopback: bool, proxy: Option<&str>) -> EndpointClient {
    endpoint_client_for_tests(Duration::from_secs(10), allow_loopback, answer.to_vec(), proxy).expect("client")
}

async fn run_on(client: &EndpointClient, provider: &VoiceProvider, wav: Vec<u8>) -> Result<String, Failure> {
    let secrets = [KEY.to_string(), OTHER_KEY.to_string()];
    send(&Outbound { client, secrets: &secrets }, provider, wav).await
}

async fn run(provider: &VoiceProvider, wav: Vec<u8>) -> Result<String, Failure> {
    run_on(&stub_client(), provider, wav).await
}

fn json_body(taken: &Taken) -> Value {
    serde_json::from_slice(&taken.body).expect("a JSON body")
}

// ---- What each adapter sends --------------------------------------------

#[tokio::test]
async fn openai_compatible_sends_the_file_the_model_and_the_language_code() {
    let stub = Stub::answering(200, r#"{"text":"  你好 world \n","usage":{"seconds":1}}"#, &[]).await;
    let wav = voice_wav(500);
    let sent = provider(
        VoiceProviderKind::Openai,
        &stub.base("/api/v1"),
        "openai/gpt-transcribe",
        Some("zh-Hant-TW"),
        KEY,
    );
    assert_eq!(run(&sent, wav.clone()).await, Ok("你好 world".to_string()));
    let taken = stub.only();
    assert_eq!(taken.path, "/api/v1/audio/transcriptions");
    assert_eq!(taken.headers["authorization"], format!("Bearer {KEY}"));
    assert!(taken.headers["content-type"]
        .to_str()
        .expect("type")
        .starts_with("multipart/form-data; boundary="));
    assert!(taken.headers["user-agent"].to_str().expect("agent").starts_with("remote-hand/"));
    let parts = parts(&taken);
    assert_eq!(parts.keys().map(String::as_str).collect::<Vec<_>>(), ["file", "language", "model"]);
    assert_eq!(parts["file"], (Some("audio.wav".into()), Some("audio/wav".into()), wav));
    assert_eq!(parts["model"].2, b"openai/gpt-transcribe");
    assert_eq!(parts["language"].2, b"zh");
}

#[tokio::test]
async fn openai_compatible_without_a_language_sends_none() {
    let stub = Stub::answering(200, r#"{"text":"hi"}"#, &[]).await;
    run(
        &provider(VoiceProviderKind::Openai, &stub.base("/v1"), "whisper-1", None, KEY),
        voice_wav(300),
    )
    .await
    .expect("text");
    let parts = parts(&stub.only());
    assert_eq!(parts.keys().map(String::as_str).collect::<Vec<_>>(), ["file", "model"]);
}

/// OpenAI's own `gpt-transcribe` models take `languages[]`, never with
/// `language`; its other models, and every other host, take `language`.
#[tokio::test]
async fn openai_gpt_transcribe_takes_languages_and_only_on_openai() {
    let stub = Stub::answering(200, r#"{"text":"hi"}"#, &[]).await;
    // `api.openai.com` resolved to the stub here: nothing is looked up.
    let openai = resolving(&[LOOPBACK], true, None);
    let base = format!("http://api.openai.com:{}/v1", stub.port);
    for (model, field) in [
        ("gpt-transcribe", "languages[]"),
        ("gpt-transcribe-mini", "languages[]"),
        ("whisper-1", "language"),
    ] {
        run_on(
            &openai,
            &provider(VoiceProviderKind::Openai, &base, model, Some("en-US"), KEY),
            voice_wav(300),
        )
        .await
        .expect("text");
        let taken = stub.taken();
        let parts = parts(taken.last().expect("taken"));
        assert_eq!(parts.keys().map(String::as_str).collect::<Vec<_>>(), ["file", field, "model"], "{model}");
        assert_eq!(parts[field].2, b"en", "{model}");
    }
}

#[tokio::test]
async fn gemini_sends_the_recording_inline_with_the_key_in_its_header() {
    let answer = json!({
        "candidates": [{ "content": { "parts": [
            { "text": "hello ", "audioTranscription": { "text": "hello " } },
            { "text": "there" }
        ] } }]
    });
    let stub = Stub::answering(200, &answer.to_string(), &[]).await;
    let wav = voice_wav(400);
    let sent = provider(
        VoiceProviderKind::Gemini,
        &stub.base("/v1beta"),
        "gemini-transcribe-1",
        Some("zh-Hant-TW"),
        KEY,
    );
    assert_eq!(run(&sent, wav.clone()).await, Ok("hello there".to_string()));
    let taken = stub.only();
    assert_eq!(taken.path, "/v1beta/models/gemini-transcribe-1:generateContent");
    assert_eq!(taken.headers["x-goog-api-key"], KEY);
    assert!(taken.headers.get("authorization").is_none());
    assert!(!taken.path.contains(KEY), "never in the URL");
    let body = json_body(&taken);
    let inline = &body["contents"][0]["parts"][0]["inlineData"];
    assert_eq!(inline["mimeType"], "audio/wav");
    assert_eq!(inline["data"].as_str(), Some(STANDARD.encode(&wav).as_str()));
    assert_eq!(
        body["generationConfig"]["audioTranscriptionConfig"]["languageCodes"],
        json!(["zh-Hant-TW"])
    );
}

#[tokio::test]
async fn gemini_without_a_language_sends_no_config_and_takes_a_models_prefix() {
    let answer = json!({ "candidates": [{ "content": { "parts": [{ "audioTranscription": { "text": "only here" } }] } }] });
    let stub = Stub::answering(200, &answer.to_string(), &[]).await;
    let sent = provider(VoiceProviderKind::Gemini, &stub.base("/v1beta"), "models/gemini-x", None, KEY);
    assert_eq!(run(&sent, voice_wav(300)).await, Ok("only here".to_string()));
    let taken = stub.only();
    assert_eq!(taken.path, "/v1beta/models/gemini-x:generateContent");
    assert!(json_body(&taken).get("generationConfig").is_none());
}

#[tokio::test]
async fn gemini_answers_without_text_are_refusals() {
    for answer in [
        json!({ "promptFeedback": { "blockReason": "SAFETY" } }),
        json!({ "candidates": [] }),
        json!({ "candidates": [{ "content": { "parts": [] }, "finishReason": "SAFETY" }] }),
    ] {
        let stub = Stub::answering(200, &answer.to_string(), &[]).await;
        let sent = provider(VoiceProviderKind::Gemini, &stub.base("/v1beta"), "gemini-transcribe-1", None, KEY);
        let Err(Failure::Provider { code, .. }) = run(&sent, voice_wav(300)).await else {
            panic!("{answer} must be refused");
        };
        assert_eq!(code, TranscribeCode::UpstreamRejected, "{answer}");
    }
}

#[tokio::test]
async fn fish_sends_the_audio_part_and_always_the_model_header() {
    let stub = Stub::answering(200, r#"{"text":"ni hao","duration":0.3,"segments":[]}"#, &[]).await;
    let wav = voice_wav(300);
    let sent = provider(VoiceProviderKind::Fish, &stub.base(""), "transcribe-2-pro", Some("ZH-cn"), KEY);
    assert_eq!(run(&sent, wav.clone()).await, Ok("ni hao".to_string()));
    let taken = stub.only();
    assert_eq!(taken.path, "/v1/asr");
    assert_eq!(taken.headers["authorization"], format!("Bearer {KEY}"));
    assert_eq!(taken.headers["model"], "transcribe-2-pro");
    let parts = parts(&taken);
    assert_eq!(parts.keys().map(String::as_str).collect::<Vec<_>>(), ["audio", "language"]);
    assert_eq!(parts["audio"], (Some("audio.wav".into()), Some("audio/wav".into()), wav));
    assert_eq!(parts["language"].2, b"zh");

    let stub = Stub::answering(200, r#"{"text":"ok"}"#, &[]).await;
    run(
        &provider(VoiceProviderKind::Fish, &stub.base(""), "transcribe-2", None, KEY),
        voice_wav(300),
    )
    .await
    .expect("text");
    let taken = stub.only();
    assert_eq!(taken.headers["model"], "transcribe-2");
    assert_eq!(parts_of(&taken), ["audio"]);
}

fn parts_of(taken: &Taken) -> Vec<String> {
    parts(taken).into_keys().collect()
}

#[tokio::test]
async fn a_provider_without_a_key_is_sent_no_credential() {
    for kind in [VoiceProviderKind::Openai, VoiceProviderKind::Gemini, VoiceProviderKind::Fish] {
        let stub = Stub::answering(200, r#"{"text":"x","candidates":[{"content":{"parts":[{"text":"x"}]}}]}"#, &[]).await;
        run(&provider(kind, &stub.base("/v1"), "m-1", None, ""), voice_wav(300))
            .await
            .expect("text");
        let taken = stub.only();
        assert!(taken.headers.get("authorization").is_none(), "{kind:?}");
        assert!(taken.headers.get("x-goog-api-key").is_none(), "{kind:?}");
    }
}

// ---- The error table, row by row ------------------------------------------

fn refused(status: u16, body: Value) -> Refused {
    Refused {
        status: StatusCode::from_u16(status).expect("status"),
        text: body.to_string(),
        body,
    }
}

#[test]
fn every_documented_answer_maps_to_its_code() {
    use TranscribeCode::*;
    use VoiceProviderKind::{Fish, Gemini, Openai};
    let openai_error = |code: Value, kind: &str| json!({ "error": { "message": "m", "type": kind, "code": code } });
    let gemini_error = |code: u16, status: &str, reason: Option<&str>| {
        let details = reason.map_or_else(Vec::new, |reason| {
            vec![json!({ "@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": reason })]
        });
        json!({ "error": { "code": code, "message": "m", "status": status, "details": details } })
    };
    let fish_error = |status: u16, code: Option<&str>| match code {
        Some(code) => json!({ "status": status, "message": "m", "code": code, "request_id": "r-1" }),
        None => json!({ "status": status, "message": "m" }),
    };
    let openrouter_error = |code: u16| json!({ "error": { "code": code, "message": "m" } });
    let rows: Vec<(&str, VoiceProviderKind, u16, Value, TranscribeCode)> = vec![
        // OpenAI
        (
            "openai bad key",
            Openai,
            401,
            openai_error(json!("invalid_api_key"), "invalid_request_error"),
            InvalidKey,
        ),
        (
            "openai credit by code",
            Openai,
            429,
            openai_error(json!("credit_balance_exhausted"), "insufficient_quota"),
            OutOfCredit,
        ),
        (
            "openai credit by type",
            Openai,
            429,
            openai_error(Value::Null, "insufficient_quota"),
            OutOfCredit,
        ),
        (
            "openai rate",
            Openai,
            429,
            openai_error(json!("rate_limit_exceeded"), "requests"),
            RateLimited,
        ),
        ("openai slow down", Openai, 429, openai_error(json!("slow_down"), "requests"), RateLimited),
        (
            "openai bad audio",
            Openai,
            400,
            openai_error(json!("invalid_value"), "invalid_request_error"),
            UnsupportedAudio,
        ),
        (
            "openai short audio",
            Openai,
            400,
            openai_error(json!("audio_too_short"), "invalid_request_error"),
            TooShort,
        ),
        (
            "openai region",
            Openai,
            403,
            openai_error(json!("unsupported_country_region_territory"), "request_forbidden"),
            UpstreamRejected,
        ),
        (
            "openai no model",
            Openai,
            404,
            openai_error(json!("model_not_found"), "invalid_request_error"),
            UpstreamRejected,
        ),
        (
            "openai overloaded",
            Openai,
            503,
            openai_error(json!("server_is_overloaded"), "server_error"),
            UpstreamUnavailable,
        ),
        (
            "openai failed",
            Openai,
            500,
            openai_error(Value::Null, "server_error"),
            UpstreamUnavailable,
        ),
        // OpenRouter, the same adapter
        ("openrouter bad key", Openai, 401, openrouter_error(401), InvalidKey),
        ("openrouter credit", Openai, 402, openrouter_error(402), OutOfCredit),
        ("openrouter large", Openai, 413, openrouter_error(413), TooLong),
        ("openrouter rate", Openai, 429, openrouter_error(429), RateLimited),
        ("openrouter bad request", Openai, 400, openrouter_error(400), UnsupportedAudio),
        ("openrouter bad gateway", Openai, 502, openrouter_error(502), UpstreamUnavailable),
        ("openrouter timeout", Openai, 504, openrouter_error(504), UpstreamUnavailable),
        ("openrouter cloudflare", Openai, 524, openrouter_error(524), UpstreamUnavailable),
        ("openrouter overloaded", Openai, 529, openrouter_error(529), UpstreamUnavailable),
        // Gemini
        (
            "gemini bad key",
            Gemini,
            400,
            gemini_error(400, "INVALID_ARGUMENT", Some("API_KEY_INVALID")),
            InvalidKey,
        ),
        (
            "gemini bad body",
            Gemini,
            400,
            gemini_error(400, "INVALID_ARGUMENT", None),
            UnsupportedAudio,
        ),
        (
            "gemini other reason",
            Gemini,
            400,
            gemini_error(400, "INVALID_ARGUMENT", Some("BAD_AUDIO")),
            UnsupportedAudio,
        ),
        (
            "gemini region",
            Gemini,
            400,
            gemini_error(400, "FAILED_PRECONDITION", None),
            UpstreamRejected,
        ),
        ("gemini denied", Gemini, 403, gemini_error(403, "PERMISSION_DENIED", None), InvalidKey),
        ("gemini prepay", Gemini, 402, gemini_error(402, "RESOURCE_EXHAUSTED", None), OutOfCredit),
        ("gemini rate", Gemini, 429, gemini_error(429, "RESOURCE_EXHAUSTED", None), RateLimited),
        ("gemini internal", Gemini, 500, gemini_error(500, "INTERNAL", None), UpstreamUnavailable),
        (
            "gemini unavailable",
            Gemini,
            503,
            gemini_error(503, "UNAVAILABLE", None),
            UpstreamUnavailable,
        ),
        (
            "gemini deadline",
            Gemini,
            504,
            gemini_error(504, "DEADLINE_EXCEEDED", None),
            UpstreamUnavailable,
        ),
        ("gemini no model", Gemini, 404, gemini_error(404, "NOT_FOUND", None), UpstreamRejected),
        // Fish
        ("fish too long", Fish, 400, fish_error(400, Some("audio_too_long")), TooLong),
        ("fish too short", Fish, 400, fish_error(400, Some("audio_too_short")), TooShort),
        ("fish bad audio", Fish, 400, fish_error(400, None), UnsupportedAudio),
        ("fish bad key", Fish, 401, fish_error(401, None), InvalidKey),
        ("fish credit", Fish, 402, fish_error(402, None), OutOfCredit),
        ("fish large", Fish, 413, fish_error(413, Some("request_too_large")), TooLong),
        (
            "fish media type",
            Fish,
            415,
            fish_error(415, Some("unsupported_media_type")),
            UpstreamRejected,
        ),
        ("fish busy", Fish, 429, fish_error(429, None), RateLimited),
        ("fish failed", Fish, 500, fish_error(500, None), UpstreamUnavailable),
        // Any of them
        ("a redirect", Openai, 307, Value::Null, UpstreamRejected),
        ("a redirect to gemini", Gemini, 302, Value::Null, UpstreamRejected),
        ("a redirect to fish", Fish, 308, Value::Null, UpstreamRejected),
        ("an unknown 4xx", Fish, 418, Value::Null, UpstreamRejected),
    ];
    for (what, kind, status, body, want) in rows {
        assert_eq!(code_for(kind, &refused(status, body)), want, "{what}");
    }
}

#[test]
fn each_code_has_its_name_and_status() {
    use TranscribeCode::*;
    let table = [
        (InvalidKey, "invalid_key", 502),
        (OutOfCredit, "out_of_credit", 502),
        (RateLimited, "rate_limited", 429),
        (UnsupportedAudio, "unsupported_audio", 400),
        (TooLong, "too_long", 413),
        (TooShort, "too_short", 400),
        (UpstreamRejected, "upstream_rejected", 502),
        (UpstreamUnavailable, "upstream_unavailable", 503),
        (Network, "network", 502),
    ];
    for (code, name, status) in table {
        assert_eq!((code.as_str(), code.status().as_u16()), (name, status), "{code:?}");
    }
}

#[test]
fn the_providers_message_is_read_wherever_it_is() {
    assert_eq!(refused(400, json!({ "error": { "message": "openai" } })).message(), "openai");
    assert_eq!(refused(400, json!({ "status": 400, "message": "fish" })).message(), "fish");
    assert_eq!(refused(400, json!({ "detail": "fastapi" })).message(), "fastapi");
    assert_eq!(refused(400, json!({ "error": "bare" })).message(), "bare");
    let plain = Refused {
        status: StatusCode::BAD_GATEWAY,
        body: Value::Null,
        text: "\n<html>upstream down</html>\nmore".into(),
    };
    assert_eq!(plain.message(), "<html>upstream down</html>");
}

/// Through the wire: the status, the body and the provider's words.
#[tokio::test]
async fn a_refusal_comes_back_as_its_code_and_the_providers_words() {
    let body = json!({ "error": { "message": "You exceeded your current quota.", "type": "insufficient_quota", "code": "insufficient_quota" } });
    let stub = Stub::answering(429, &body.to_string(), &[("retry-after", "20")]).await;
    let failure = run(
        &provider(VoiceProviderKind::Openai, &stub.base("/v1"), "whisper-1", None, KEY),
        voice_wav(300),
    )
    .await;
    assert_eq!(
        failure,
        Err(Failure::Provider {
            code: TranscribeCode::OutOfCredit,
            detail: "You exceeded your current quota.".into(),
        })
    );

    let body = json!({ "error": { "code": 400, "message": "API key not valid. Please pass a valid API key.", "status": "INVALID_ARGUMENT",
        "details": [{ "@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "API_KEY_INVALID" }] } });
    let stub = Stub::answering(400, &body.to_string(), &[]).await;
    let failure = run(
        &provider(VoiceProviderKind::Gemini, &stub.base("/v1beta"), "gemini-transcribe-1", None, KEY),
        voice_wav(300),
    )
    .await;
    assert!(
        matches!(
            failure,
            Err(Failure::Provider {
                code: TranscribeCode::InvalidKey,
                ..
            })
        ),
        "{failure:?}"
    );

    let stub = Stub::answering(
        400,
        r#"{"status":400,"message":"Audio is too long","code":"audio_too_long","request_id":"r"}"#,
        &[],
    )
    .await;
    let failure = run(
        &provider(VoiceProviderKind::Fish, &stub.base(""), "transcribe-2-pro", None, KEY),
        voice_wav(300),
    )
    .await;
    assert!(
        matches!(
            failure,
            Err(Failure::Provider {
                code: TranscribeCode::TooLong,
                ..
            })
        ),
        "{failure:?}"
    );
}

#[tokio::test]
async fn an_unreachable_provider_is_a_network_failure() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let failure = run(
        &provider(VoiceProviderKind::Openai, &format!("http://127.0.0.1:{port}/v1"), "m", None, KEY),
        voice_wav(300),
    )
    .await;
    let Err(Failure::Provider { code, detail }) = failure else {
        panic!("{failure:?}");
    };
    assert_eq!(code, TranscribeCode::Network);
    assert!(!detail.contains("127.0.0.1"), "the cause, not reqwest's sentence with the URL: {detail}");
}

#[tokio::test]
async fn an_answer_too_large_to_read_is_refused() {
    let huge = format!(r#"{{"text":"{}"}}"#, "a".repeat(MAX_ANSWER_BYTES));
    let stub = Stub::answering(200, &huge, &[]).await;
    let failure = run(&provider(VoiceProviderKind::Openai, &stub.base("/v1"), "m", None, KEY), voice_wav(300)).await;
    assert_eq!(
        failure,
        Err(Failure::Provider {
            code: TranscribeCode::UpstreamRejected,
            detail: "the provider's answer is too large".into(),
        })
    );
}

// ---- What never leaves ----------------------------------------------------

#[tokio::test]
async fn the_providers_words_never_carry_a_stored_key() {
    let echoed = format!(
        "Incorrect API key provided: {KEY}. Header was Bearer {KEY}; the other one {OTHER_KEY}; an unknown sk-test-aaaaaaaaaaaaaaaaaaaaaaaa. {}",
        "x".repeat(400)
    );
    let stub = Stub::answering(401, &json!({ "error": { "message": echoed } }).to_string(), &[]).await;
    let Err(Failure::Provider { code, detail }) = run(&provider(VoiceProviderKind::Openai, &stub.base("/v1"), "m", None, KEY), voice_wav(300)).await
    else {
        panic!("refused");
    };
    assert_eq!(code, TranscribeCode::InvalidKey);
    for leak in [KEY, OTHER_KEY, "aaaaaaaa", "bbbbbbbb"] {
        assert!(!detail.contains(leak), "{leak} in {detail}");
    }
    assert!(
        detail.starts_with("Incorrect API key provided: [redacted]. Header was Bearer [redacted]"),
        "{detail}"
    );
    assert!(detail.chars().count() <= MAX_DETAIL_CHARS + 1 && detail.ends_with('…'), "{detail}");
}

#[tokio::test]
async fn a_key_the_length_cap_would_cut_in_half_is_still_redacted() {
    // The key straddles the cap: redaction comes first, so no half of it is left.
    let message = format!("{}{KEY} and more", "y".repeat(MAX_DETAIL_CHARS - 10));
    let stub = Stub::answering(401, &json!({ "error": { "message": message } }).to_string(), &[]).await;
    let Err(Failure::Provider { detail, .. }) = run(&provider(VoiceProviderKind::Openai, &stub.base("/v1"), "m", None, KEY), voice_wav(300)).await
    else {
        panic!("refused");
    };
    assert!(!detail.contains("fake-voice"), "{detail}");
}

/// A redirect is answered, not followed: the second address is never
/// reached, so the key does not go there.
#[tokio::test]
async fn a_redirect_is_not_followed_and_the_key_stays_with_the_first_hop() {
    let second = Stub::answering(200, r#"{"text":"stolen"}"#, &[]).await;
    let location = second.base("/v1/audio/transcriptions");
    let first = Stub::answering(307, "", &[("location", location.as_str())]).await;
    let failure = run(&provider(VoiceProviderKind::Openai, &first.base("/v1"), "m", None, KEY), voice_wav(300)).await;
    assert_eq!(
        failure,
        Err(Failure::Provider {
            code: TranscribeCode::UpstreamRejected,
            detail: "the provider answered with a redirect, which is not followed".into(),
        })
    );
    assert_eq!(first.only().headers["authorization"], format!("Bearer {KEY}"));
    assert!(second.taken().is_empty(), "the second hop is never reached");
}

/// No loopback allowed, as in production: a name that resolves to this
/// computer (`127.0.0.1.nip.io`) is not sent to, and that is told apart from
/// a network failure.
#[tokio::test]
async fn a_name_that_resolves_inside_the_network_is_not_sent_to() {
    let stub = Stub::answering(200, r#"{"text":"reached"}"#, &[]).await;
    let sent = provider(
        VoiceProviderKind::Openai,
        &format!("http://127.0.0.1.nip.io:{}/v1", stub.port),
        "m",
        None,
        KEY,
    );
    assert_eq!(
        run_on(&resolving(&[LOOPBACK], false, None), &sent, voice_wav(300)).await,
        Err(Failure::AddressRefused)
    );
    // The production client, whose own resolver asks the system: `localhost`
    // is the name that resolves here without asking a DNS server.
    let public = droppen_base::outbound::endpoint_client(Duration::from_secs(10), "test", false).expect("client");
    let sent = provider(VoiceProviderKind::Openai, &format!("http://localhost:{}/v1", stub.port), "m", None, KEY);
    assert_eq!(run_on(&public, &sent, voice_wav(300)).await, Err(Failure::AddressRefused));
    assert!(stub.taken().is_empty());
}

/// Through a proxy, which would resolve the name itself: the name is
/// resolved here first, and one inside the network never reaches the proxy.
#[tokio::test]
async fn through_a_proxy_a_name_inside_the_network_is_refused() {
    let proxy = Stub::answering(200, r#"{"text":"through the proxy"}"#, &[]).await;
    let proxy_url = proxy.base("");
    for inside in ["10.0.0.5", "169.254.169.254", "192.168.1.5"] {
        let client = resolving(&[inside.parse().expect("ip")], false, Some(&proxy_url));
        let sent = provider(VoiceProviderKind::Openai, "https://voice.example.com/v1", "m", None, KEY);
        assert_eq!(run_on(&client, &sent, voice_wav(300)).await, Err(Failure::AddressRefused), "{inside}");
    }
    assert!(proxy.taken().is_empty(), "the proxy is never asked");
}

/// A name that does not resolve here is not sent, whichever way it would go.
#[tokio::test]
async fn a_name_that_does_not_resolve_is_a_network_failure() {
    let sent = provider(VoiceProviderKind::Openai, "https://voice.example.com/v1", "m", None, KEY);
    let failure = run_on(&resolving(&[], false, None), &sent, voice_wav(300)).await;
    assert!(
        matches!(
            failure,
            Err(Failure::Provider {
                code: TranscribeCode::Network,
                ..
            })
        ),
        "{failure:?}"
    );
}

/// Every event logged on this thread, as its fields.
struct Captured(Arc<Mutex<Vec<String>>>);

impl tracing::Subscriber for Captured {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!("{}={value:?} ", field.name()));
            }
        }
        let mut fields = Fields(format!("{} ", event.metadata().target()));
        event.record(&mut fields);
        lock(&self.0).push(fields.0);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Providers stored as `rows` (id and row), the first the default, with
/// transcriptions let through to stubs on this computer.
fn providers_with(rows: &[(&str, Value)]) -> (tempfile::TempDir, VoiceProviders) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "unittest");
    let db = droppen_instance::db::at(paths.instance_db());
    for (at, (id, row)) in rows.iter().enumerate() {
        db.put_voice_provider_row(id, &row.to_string(), at == 0).expect("row");
    }
    let providers = VoiceProviders::new(Arc::new(paths));
    providers.allow_local_stubs();
    (dir, providers)
}

/// [`providers_with`], sending on `client`.
fn providers_on(rows: &[(&str, Value)], client: EndpointClient) -> (tempfile::TempDir, VoiceProviders) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "unittest");
    let db = droppen_instance::db::at(paths.instance_db());
    for (at, (id, row)) in rows.iter().enumerate() {
        db.put_voice_provider_row(id, &row.to_string(), at == 0).expect("row");
    }
    let providers = VoiceProviders::new(Arc::new(paths));
    providers.use_local_client(client);
    (dir, providers)
}

/// A connection counter on `127.0.0.1` that answers nothing: whatever
/// reaches it is counted, TLS or not.
fn listener() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stream.is_err() {
                break;
            }
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    (port, hits)
}

/// A stored address is `https://` to a host public by its form before
/// anything else (`endpoint_is_acceptable`): plain http, which would carry
/// the key in the clear, and a name like `printer.local` are refused, even
/// where the name resolves to an address the client would dial (here a
/// counter on this computer, which nothing reaches).
#[tokio::test]
async fn a_stored_address_that_is_not_https_to_a_public_name_is_refused() {
    let (port, hits) = listener();
    let rows = [
        ("clear", row("openai", &format!("http://voice.example.com:{port}/v1"), KEY)),
        ("local", row("openai", &format!("https://printer.local:{port}/v1"), KEY)),
        ("single", row("openai", &format!("https://voicebox:{port}/v1"), KEY)),
    ];
    let (_dir, providers) = providers_on(&rows, resolving(&[LOOPBACK], true, None));
    for (id, _) in &rows {
        let refused = providers.transcribe(Some(id), voice_wav(300)).await;
        assert!(matches!(refused, Err(TranscribeError::NotPublic)), "{id}: {refused:?}");
    }
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing was sent");
}

/// OpenAI, OpenRouter, Gemini and Fish Audio take nothing without a key: a
/// provider at one of their hosts with none stored is refused here, and the
/// recording goes nowhere. Each host resolves to a counter on this
/// computer, which nothing reaches.
#[tokio::test]
async fn a_providers_own_host_without_a_key_is_refused_before_sending() {
    let (port, hits) = listener();
    let rows = [
        ("openai", row("openai", &format!("https://api.openai.com:{port}/v1"), "")),
        ("openrouter", row("openai", &format!("https://openrouter.ai:{port}/api/v1"), "")),
        (
            "gemini",
            row("gemini", &format!("https://generativelanguage.googleapis.com:{port}/v1beta"), ""),
        ),
        ("fish", row("fish", &format!("https://API.fish.audio:{port}"), "")),
    ];
    let (_dir, providers) = providers_on(&rows, resolving(&[LOOPBACK], true, None));
    for (id, _) in &rows {
        let refused = providers.transcribe(Some(id), voice_wav(300)).await;
        assert!(matches!(refused, Err(TranscribeError::NoKey)), "{id}: {refused:?}");
    }
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing was sent");
}

/// An address of the user's own may need no key: it is sent the recording
/// without a credential, and answers for itself.
#[tokio::test]
async fn an_address_of_ones_own_without_a_key_is_sent_without_a_credential() {
    let stub = Stub::answering(200, r#"{"text":"self-hosted"}"#, &[]).await;
    let (_dir, providers) = providers_with(&[("mine", row("openai", &stub.base("/v1"), ""))]);
    assert_eq!(providers.transcribe(None, voice_wav(300)).await.expect("text").text, "self-hosted");
    assert!(stub.only().headers.get("authorization").is_none());

    let refusing = Stub::answering(401, r#"{"error":{"message":"a key is required"}}"#, &[]).await;
    let (_dir, providers) = providers_with(&[("mine", row("openai", &refusing.base("/v1"), ""))]);
    let failure = providers.transcribe(None, voice_wav(300)).await;
    assert!(
        matches!(
            failure,
            Err(TranscribeError::Provider {
                code: TranscribeCode::InvalidKey,
                ..
            })
        ),
        "{failure:?}"
    );
}

fn row(kind: &str, base_url: &str, key: &str) -> Value {
    json!({ "kind": kind, "label": "", "baseUrl": base_url, "apiKey": key, "model": "m-1",
        "createdAt": "2026-12-12T00:00:00.000Z", "updatedAt": "2026-12-12T00:00:00.000Z" })
}

/// Every log line of a transcription that succeeded and of one whose
/// provider quoted the key back: none of them holds a key, at any level.
#[tokio::test]
async fn no_log_line_holds_a_key() {
    let lines = Arc::new(Mutex::new(Vec::new()));
    // With one subscriber of a thread's own the only one there is, a test on
    // another thread that meets these call sites first has them remembered as
    // never logged; with two, they are asked for each time.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _logging = tracing::subscriber::set_default(Captured(Arc::clone(&lines)));
    tracing::callsite::rebuild_interest_cache();

    let good = Stub::answering(200, r#"{"text":"fine"}"#, &[]).await;
    let echo = format!("bad key {KEY} and {OTHER_KEY}");
    let bad = Stub::answering(401, &json!({ "error": { "message": echo } }).to_string(), &[]).await;
    let (_dir, providers) = providers_with(&[
        ("good", row("openai", &good.base("/v1"), KEY)),
        ("bad", row("fish", &bad.base(""), OTHER_KEY)),
    ]);
    let transcript = providers.transcribe(None, voice_wav(300)).await.expect("text");
    assert_eq!((transcript.text.as_str(), transcript.provider_id.as_str()), ("fine", "good"));
    let failure = providers.transcribe(Some("bad"), voice_wav(300)).await.expect_err("refused");
    assert!(
        matches!(
            failure,
            TranscribeError::Provider {
                code: TranscribeCode::InvalidKey,
                ..
            }
        ),
        "{failure:?}"
    );
    assert!(!format!("{failure} {failure:?}").contains(OTHER_KEY));

    let lines = lock(&lines).clone();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("voice: transcribed") && line.contains("provider_id=good")),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("voice: transcription refused") && line.contains("code=\"invalid_key\"")),
        "{lines:#?}"
    );
    for leak in [KEY, OTHER_KEY, "aaaaaaaa", "bbbbbbbb"] {
        assert!(!lines.iter().any(|line| line.contains(leak)), "{leak}: {lines:#?}");
    }
}

#[tokio::test]
async fn the_provider_is_the_one_asked_for_or_the_default() {
    let one = Stub::answering(200, r#"{"text":"one"}"#, &[]).await;
    let two = Stub::answering(200, r#"{"text":"two"}"#, &[]).await;
    let (_dir, providers) = providers_with(&[
        ("one", row("openai", &one.base("/v1"), KEY)),
        ("two", row("openai", &two.base("/v1"), KEY)),
    ]);
    assert_eq!(providers.transcribe(None, voice_wav(300)).await.expect("default").text, "one");
    assert_eq!(providers.transcribe(Some("two"), voice_wav(300)).await.expect("asked").text, "two");
    assert!(matches!(
        providers.transcribe(Some("three"), voice_wav(300)).await,
        Err(TranscribeError::NotFound)
    ));

    let (_dir, none) = providers_with(&[]);
    assert!(matches!(none.transcribe(None, voice_wav(300)).await, Err(TranscribeError::NoProvider)));
}

#[tokio::test]
async fn a_recording_is_checked_before_anything_is_sent() {
    let stub = Stub::answering(200, r#"{"text":"x"}"#, &[]).await;
    let (_dir, providers) = providers_with(&[("one", row("openai", &stub.base("/v1"), KEY))]);
    for (wav, want) in [
        (voice_wav(121_000), AudioRefusal::TooLong),
        (voice_wav(50), AudioRefusal::TooShort),
        (b"not a wav".to_vec(), AudioRefusal::Format),
    ] {
        let refused = providers.transcribe(None, wav).await;
        assert!(matches!(refused, Err(TranscribeError::Audio(got)) if got == want), "{refused:?}");
    }
    assert!(stub.taken().is_empty());
}

/// Without the test switch, an address on this computer stored in a row
/// this server did not write is refused before anything is sent.
#[tokio::test]
async fn a_stored_address_on_this_computer_is_refused_without_the_test_switch() {
    let stub = Stub::answering(200, r#"{"text":"x"}"#, &[]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "unittest");
    droppen_instance::db::at(paths.instance_db())
        .put_voice_provider_row("local", &row("openai", &stub.base("/v1"), KEY).to_string(), true)
        .expect("row");
    let providers = VoiceProviders::new(Arc::new(paths));
    assert!(matches!(
        providers.transcribe(None, voice_wav(300)).await,
        Err(TranscribeError::NotPublic)
    ));
    assert!(stub.taken().is_empty());
}
