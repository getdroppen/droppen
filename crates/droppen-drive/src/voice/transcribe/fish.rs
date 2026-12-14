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

/// The text of a successful answer: `{"text": …, "segments": […]}` with
/// `<|…|>` markers stripped (see [`strip_markers`]).
pub(super) fn text(body: &Value) -> Result<String, &'static str> {
    body["text"].as_str().map(strip_markers).ok_or("the provider's answer holds no text")
}

/// Strips inline special markers (`<|…|>`, e.g. `<|speaker:0|>`) from a
/// transcript, trims each surrounding segment, and joins non-empty segments.
///
/// Adjacent segments are joined directly without a space when the left
/// segment's last character and the right segment's first character both
/// satisfy [`is_unspaced_script`]; otherwise they are joined with a single
/// ASCII space. Ordinary `<` and `|` characters in speech are left intact.
fn strip_markers(raw: &str) -> String {
    static MARKER: OnceLock<Regex> = OnceLock::new();
    let marker = MARKER.get_or_init(|| Regex::new(r"<\|[^|\s<>]+\|>").expect("valid marker pattern"));
    let mut out = String::with_capacity(raw.len());
    for segment in marker.split(raw).map(str::trim).filter(|segment| !segment.is_empty()) {
        if let (Some(prev), Some(next)) = (out.chars().next_back(), segment.chars().next()) {
            if !(is_unspaced_script(prev) && is_unspaced_script(next)) {
                out.push(' ');
            }
        }
        out.push_str(segment);
    }
    out
}

/// Whether `ch` belongs to a script written without inter-word spaces:
///
/// - CJK Symbols and Punctuation (`U+3000–U+303F`)
/// - Hiragana (`U+3040–U+309F`)
/// - Katakana (`U+30A0–U+30FF`) and Katakana Phonetic Extensions (`U+31F0–U+31FF`)
/// - CJK Unified Ideographs Extension A (`U+3400–U+4DBF`) and BMP (`U+4E00–U+9FFF`)
/// - CJK Compatibility Ideographs (`U+F900–U+FAFF`)
/// - Halfwidth and Fullwidth Forms (`U+FF00–U+FFEF`) excluding Halfwidth Hangul
///   letters (`U+FFA0–U+FFDC`)
/// - CJK Unified Ideographs Extension B and beyond plus Compatibility Ideographs
///   Supplement (`U+20000–U+2FA1F`)
/// - CJK Unified Ideographs Extensions G–I (`U+30000–U+323AF`)
///
/// Hangul (fullwidth and halfwidth) is excluded because Korean separates words
/// with spaces.
fn is_unspaced_script(ch: char) -> bool {
    matches!(
        ch,
        '\u{3000}'..='\u{303F}'
            | '\u{3040}'..='\u{309F}'
            | '\u{30A0}'..='\u{30FF}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF00}'..='\u{FF9F}'
            | '\u{FFDD}'..='\u{FFEF}'
            | '\u{20000}'..='\u{2FA1F}'
            | '\u{30000}'..='\u{323AF}'
    )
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
