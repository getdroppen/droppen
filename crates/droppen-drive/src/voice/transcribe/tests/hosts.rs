//! A provider's own host is known however its address spells it (a
//! trailing dot, a port, capitals), and a language hint goes as the code
//! each API takes: ISO 639-1 for the OpenAI-style ones and most Fish
//! models, ISO 639-3 too for Fish's `transcribe-2-pro`, or not at all.

use super::*;

#[test]
fn a_host_is_compared_without_its_case_port_or_trailing_dot() {
    for (base, host) in [
        ("https://api.openai.com/v1", "api.openai.com"),
        ("https://api.openai.com./v1", "api.openai.com"),
        ("https://API.OpenAI.com.:443/v1", "api.openai.com"),
        ("https://openrouter.ai.:8443/api/v1", "openrouter.ai"),
        ("https://[::1]:8443/v1", "[::1]"),
    ] {
        assert_eq!(host_of(base).as_deref(), Some(host), "{base}");
    }
}

/// The four providers' hosts, each spelled as a fully qualified name or in
/// capitals, with no key stored: refused here, and the counter they
/// resolve to is never reached.
#[tokio::test]
async fn a_providers_own_host_spelled_otherwise_without_a_key_is_refused_before_sending() {
    let (port, hits) = listener();
    let rows = [
        ("openai", row("openai", &format!("https://api.openai.com.:{port}/v1"), "")),
        ("openrouter", row("openai", &format!("https://OpenRouter.AI.:{port}/api/v1"), "")),
        (
            "gemini",
            row("gemini", &format!("https://generativelanguage.googleapis.com.:{port}/v1beta"), ""),
        ),
        ("fish", row("fish", &format!("https://api.fish.audio.:{port}"), "")),
    ];
    let (_dir, providers) = providers_on(&rows, resolving(&[LOOPBACK], true, None));
    for (id, _) in &rows {
        let refused = providers.transcribe(Some(id), voice_wav(300)).await;
        assert!(matches!(refused, Err(TranscribeError::NoKey)), "{id}: {refused:?}");
    }
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing was sent");
}

/// OpenAI's own host with a trailing dot is still OpenAI's: a
/// `gpt-transcribe` model takes `languages[]` there.
#[tokio::test]
async fn openai_spelled_with_a_trailing_dot_still_takes_languages() {
    let stub = Stub::answering(200, r#"{"text":"hi"}"#, &[]).await;
    let base = format!("http://api.openai.com.:{}/v1", stub.port);
    let sent = provider(VoiceProviderKind::Openai, &base, "gpt-transcribe", Some("en-US"), KEY);
    run_on(&resolving(&[LOOPBACK], true, None), &sent, voice_wav(300)).await.expect("text");
    assert_eq!(parts_of(&stub.only()), ["file", "languages[]", "model"]);
}

#[test]
fn a_hint_is_its_iso_639_1_code_or_none() {
    for (tag, code) in [
        ("zh-Hant-TW", Some("zh")),
        ("EN", Some("en")),
        ("pt-BR", Some("pt")),
        ("yue-Hant-HK", None),
        ("fil", None),
        ("cmn-Hans-CN", None),
    ] {
        assert_eq!(iso_639_1(tag).as_deref(), code, "{tag}");
    }
}

/// A hint with no ISO 639-1 code goes to OpenAI-style providers as no hint
/// (they detect the language); to Gemini as the tag it is.
#[tokio::test]
async fn a_hint_without_an_iso_639_1_code_is_left_to_detection() {
    let openai = Stub::answering(200, r#"{"text":"hi"}"#, &[]).await;
    let sent = provider(VoiceProviderKind::Openai, &openai.base("/v1"), "whisper-1", Some("yue-Hant-HK"), KEY);
    run(&sent, voice_wav(300)).await.expect("text");
    assert_eq!(parts_of(&openai.only()), ["file", "model"]);

    let answer = json!({ "candidates": [{ "content": { "parts": [{ "text": "hi" }] } }] });
    let gemini = Stub::answering(200, &answer.to_string(), &[]).await;
    let sent = provider(
        VoiceProviderKind::Gemini,
        &gemini.base("/v1beta"),
        "gemini-transcribe-1",
        Some("yue-Hant-HK"),
        KEY,
    );
    run(&sent, voice_wav(300)).await.expect("text");
    let body = json_body(&gemini.only());
    assert_eq!(
        body["generationConfig"]["audioTranscriptionConfig"]["languageCodes"],
        json!(["yue-Hant-HK"])
    );
}

/// Fish's `transcribe-2-pro` takes ISO 639-3 codes too: a three-letter
/// hint goes as it is. Its other models take ISO 639-1 only.
#[tokio::test]
async fn fish_takes_a_three_letter_hint_on_transcribe_2_pro_only() {
    for (model, tag, sent) in [
        ("transcribe-2-pro", "fil", Some("fil")),
        ("transcribe-2-pro", "eng", Some("eng")),
        ("transcribe-2-pro", "pt-BR", Some("pt")),
        ("transcribe-1-pro", "fil", None),
        ("transcribe-1-pro", "en-US", Some("en")),
        ("transcribe-1", "yue-Hant-HK", None),
    ] {
        let fish = Stub::answering(200, r#"{"text":"hi"}"#, &[]).await;
        run(&provider(VoiceProviderKind::Fish, &fish.base(""), model, Some(tag), KEY), voice_wav(300))
            .await
            .expect("text");
        let parts = parts(&fish.only());
        let language = parts.get("language").map(|part| String::from_utf8_lossy(&part.2).into_owned());
        assert_eq!(language.as_deref(), sent, "{model} {tag}");
    }
}
