//! A key a provider quotes back goes nowhere: not into the text a page
//! shows, not into a refusal's words however short the key, and not into a
//! log line, whatever field of the answer it hides in.

use super::*;

/// A stored key shorter than the exact-value redaction takes out.
const SHORT_KEY: &str = "k3y-6b";

/// Every event logged on this thread while `run` runs.
async fn logged<F: std::future::Future>(run: F) -> (F::Output, Vec<String>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    // See `no_log_line_holds_a_key`: a second dispatcher keeps the call
    // sites asked each time.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _logging = tracing::subscriber::set_default(Captured(Arc::clone(&lines)));
    tracing::callsite::rebuild_interest_cache();
    let output = run.await;
    let lines = lock(&lines).clone();
    (output, lines)
}

fn quoted_key() -> Result<String, Failure> {
    Err(Failure::Provider {
        code: TranscribeCode::UpstreamRejected,
        detail: QUOTED_KEY.into(),
    })
}

/// A provider that answers with a key in its text, whole or across
/// Gemini's parts, has its answer refused, not passed on or cut.
#[tokio::test]
async fn an_answer_that_quotes_a_key_is_refused() {
    for (kind, answer) in [
        (VoiceProviderKind::Openai, json!({ "text": format!("the key is {KEY}") })),
        (
            VoiceProviderKind::Fish,
            json!({ "text": format!("{OTHER_KEY} said aloud"), "segments": [] }),
        ),
        (
            VoiceProviderKind::Gemini,
            json!({ "candidates": [{ "content": { "parts": [{ "text": "fake-voice-transcribe-" }, { "text": "key-aaaaaaaa." }] } }] }),
        ),
    ] {
        let stub = Stub::answering(200, &answer.to_string(), &[]).await;
        let sent = provider(kind, &stub.base("/v1"), "m-1", None, KEY);
        assert_eq!(run(&sent, voice_wav(300)).await, quoted_key(), "{kind:?}");
    }
    // A key shorter than the redaction takes out is looked for too.
    let stub = Stub::answering(200, &json!({ "text": format!("say {SHORT_KEY}") }).to_string(), &[]).await;
    let sent = provider(VoiceProviderKind::Openai, &stub.base("/v1"), "m-1", None, SHORT_KEY);
    assert_eq!(run(&sent, voice_wav(300)).await, quoted_key());
    // Text without a key comes through.
    let stub = Stub::answering(200, r#"{"text":"fake-voice is fine"}"#, &[]).await;
    let sent = provider(VoiceProviderKind::Openai, &stub.base("/v1"), "m-1", None, KEY);
    assert_eq!(run(&sent, voice_wav(300)).await, Ok("fake-voice is fine".to_string()));
}

/// Through the whole transcription: the text a page would show never
/// holds the key.
#[tokio::test]
async fn a_transcript_never_carries_a_key() {
    let stub = Stub::answering(200, &json!({ "text": format!("echo {KEY}") }).to_string(), &[]).await;
    let (_dir, providers) = providers_with(&[("echo", row("openai", &stub.base("/v1"), KEY))]);
    let failure = providers.transcribe(None, voice_wav(300)).await.expect_err("refused");
    assert!(
        matches!(&failure, TranscribeError::Provider { code: TranscribeCode::UpstreamRejected, detail } if detail == QUOTED_KEY),
        "{failure:?}"
    );
}

/// A stored key of six bytes, quoted back in a refusal: the words are
/// withheld, from the answer and from every log line.
#[tokio::test]
async fn a_short_key_never_comes_back_in_a_refusal_or_a_log_line() {
    let echo = format!("Incorrect API key provided: {SHORT_KEY}");
    let stub = Stub::answering(401, &json!({ "error": { "message": echo } }).to_string(), &[]).await;
    let (_dir, providers) = providers_with(&[("short", row("openai", &stub.base("/v1"), SHORT_KEY))]);
    let (failure, lines) = logged(providers.transcribe(None, voice_wav(300))).await;
    let failure = failure.expect_err("refused");
    assert!(
        matches!(&failure, TranscribeError::Provider { code: TranscribeCode::InvalidKey, detail } if detail == WITHHELD),
        "{failure:?}"
    );
    assert!(lines.iter().any(|line| line.contains("voice: transcription refused")), "{lines:#?}");
    assert!(!lines.iter().any(|line| line.contains(SHORT_KEY)), "{lines:#?}");
}

/// Fish's `415` with the key in each of its fields: the error event this
/// server logs names its own values, nothing the provider said.
#[tokio::test]
async fn a_media_type_refusal_logs_nothing_the_provider_said() {
    let body = json!({ "status": KEY, "message": format!("no {KEY}"), "code": KEY, "type": OTHER_KEY, "reason": KEY,
        "error": { "code": KEY, "status": OTHER_KEY, "details": [{ "reason": KEY }] } });
    let stub = Stub::answering(415, &body.to_string(), &[]).await;
    let (_dir, providers) = providers_with(&[
        ("fish", row("fish", &stub.base(""), KEY)),
        ("other", row("openai", &stub.base("/v1"), OTHER_KEY)),
    ]);
    let (failure, lines) = logged(providers.transcribe(None, voice_wav(300))).await;
    assert!(
        matches!(
            failure,
            Err(TranscribeError::Provider {
                code: TranscribeCode::UpstreamRejected,
                ..
            })
        ),
        "{failure:?}"
    );
    assert!(lines.iter().any(|line| line.contains("refused the media type")), "{lines:#?}");
    for leak in [KEY, OTHER_KEY, "aaaaaaaa", "bbbbbbbb"] {
        assert!(!lines.iter().any(|line| line.contains(leak)), "{leak}: {lines:#?}");
    }
}
