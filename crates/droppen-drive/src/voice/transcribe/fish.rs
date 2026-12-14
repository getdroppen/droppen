//! Fish Audio's `POST {base}/v1/asr`: a multipart body with the recording as
//! `audio`, the key as a bearer token, and the model in a `model` header,
//! which is required: without it (or misspelled) Fish answers with its
//! oldest model, and bills it, without saying so. The language hint goes as
//! `language`: to `transcribe-2-pro`, which takes ISO 639-1 and ISO 639-3
//! codes (and ignores one it does not know), the tag's primary subtag of
//! two or three letters; to the other models its ISO 639-1 code, the form
//! `transcribe-1-pro` documents, or none.
//!
//! The Pro models (`transcribe-1-pro`, `transcribe-2-pro`) default to
//! `diarize=auto`, which prefixes speaker turns in `text` with inline markers
//! such as `<|speaker:0|>`. Requests to those models pass `diarize=false`,
//! and [`text`] strips any `<|…|>` special markers regardless so transcripts
//! stay plain speech even if a model ignores the parameter.

use std::sync::OnceLock;

use regex::Regex;
use reqwest::multipart::{Form, Part};
use serde_json::Value;

use super::{iso_639_1, key_of, primary_subtag, Refused, TranscribeCode};
use crate::voice::store::VoiceProvider;

/// The model that takes a three-letter (ISO 639-3) language code too.
const TAKES_ISO_639_3: &str = "transcribe-2-pro";
/// The models that accept the `diarize` multipart field (`transcribe-1` does not).
const TAKES_DIARIZE: [&str; 2] = ["transcribe-1-pro", "transcribe-2-pro"];

/// The request for `wav`.
pub(super) fn request(client: &reqwest::Client, provider: &VoiceProvider, wav: Vec<u8>) -> reqwest::RequestBuilder {
    let audio = Part::bytes(wav).file_name("audio.wav").mime_str("audio/wav").expect("a valid MIME type");
    let mut form = Form::new().part("audio", audio);
    if TAKES_DIARIZE.contains(&provider.model.as_str()) {
        form = form.text("diarize", "false");
    }
    let code = match provider.model.as_str() {
        TAKES_ISO_639_3 => provider.language.as_deref().and_then(primary_subtag),
        _ => provider.language.as_deref().and_then(iso_639_1),
    };
    if let Some(code) = code {
        form = form.text("language", code);
    }
    let request = client
        .post(format!("{}/v1/asr", provider.base_url))
        .header("model", provider.model.as_str())
        .multipart(form);
    match key_of(provider) {
        Some(key) => request.bearer_auth(key),
        None => request,
    }
}

/// The text of a successful answer: `{"text": …, "segments": […]}`.
pub(super) fn text(body: &Value) -> Result<String, &'static str> {
    body["text"].as_str().map(strip_markers).ok_or("the provider's answer holds no text")
}

/// Strips inline special markers (`<|…|>`, e.g. `<|speaker:0|>`) from a
/// transcript, collapses whitespace across removed markers to a single space,
/// and trims the ends. Ordinary `<` and `|` characters in speech are left intact.
fn strip_markers(raw: &str) -> String {
    static MARKER: OnceLock<Regex> = OnceLock::new();
    let marker = MARKER.get_or_init(|| Regex::new(r"<\|[^|\s<>]+\|>").expect("valid marker pattern"));
    marker
        .split(raw)
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Fish's own rule: a `400` whose `code` is `invalid_request` (the body
/// could not be parsed), `invalid_parameter` (a value or a combination it
/// does not take) or `upstream_rejected` is the request's, not the
/// recording's. `invalid_audio`, `audio_too_long`, `audio_too_short` and a
/// `400` without a code (`transcribe-1` gives none) keep the shared rules.
pub(super) fn code(refused: &Refused) -> Option<TranscribeCode> {
    let request = ["invalid_request", "invalid_parameter", "upstream_rejected"];
    (refused.status.as_u16() == 400 && refused.has_code(&request)).then_some(TranscribeCode::UpstreamRejected)
}
