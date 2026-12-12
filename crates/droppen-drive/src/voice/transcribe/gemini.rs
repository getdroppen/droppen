//! Gemini's `POST {base}/models/{model}:generateContent`, the recording
//! inline (base64) as `audio/wav`, the key in `x-goog-api-key`. The language
//! hint goes as `generationConfig.audioTranscriptionConfig.languageCodes`,
//! the BCP 47 tag as stored.
//!
//! [`request`] is the one place the request is made: should the endpoint or
//! the body's shape change, it changes there.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use reqwest::header::HeaderValue;
use serde_json::{json, Value};

use super::{key_of, Refused, TranscribeCode};
use crate::voice::store::VoiceProvider;

/// The request for `wav`: where it goes, how it is signed, what it carries.
pub(super) fn request(client: &reqwest::Client, provider: &VoiceProvider, wav: &[u8]) -> reqwest::RequestBuilder {
    let model = provider.model.strip_prefix("models/").unwrap_or(&provider.model);
    let url = format!("{}/models/{model}:generateContent", provider.base_url);
    let mut body = json!({
        "contents": [{
            "role": "user",
            "parts": [{ "inlineData": { "mimeType": "audio/wav", "data": STANDARD.encode(wav) } }],
        }],
    });
    if let Some(tag) = provider.language.as_deref() {
        body["generationConfig"] = json!({ "audioTranscriptionConfig": { "languageCodes": [tag] } });
    }
    let request = client.post(url).json(&body);
    match key_of(provider).map(HeaderValue::from_str) {
        Some(Ok(mut key)) => {
            key.set_sensitive(true);
            request.header("x-goog-api-key", key)
        }
        // A stored key that is no header value: sent as none, refused upstream.
        Some(Err(_)) | None => request,
    }
}

/// The text of a successful answer: every part's `text` of the first
/// candidate (each part also carries it as `audioTranscription.text`). An
/// answer blocked or without a candidate holds none.
pub(super) fn text(body: &Value) -> Result<String, &'static str> {
    if body["promptFeedback"]["blockReason"].is_string() {
        return Err("the provider blocked the recording");
    }
    let parts = body["candidates"][0]["content"]["parts"]
        .as_array()
        .ok_or("the provider's answer holds no text")?;
    let texts: Vec<&str> = parts
        .iter()
        .filter_map(|part| part["text"].as_str().or_else(|| part["audioTranscription"]["text"].as_str()))
        .collect();
    if texts.is_empty() {
        return Err("the provider's answer holds no text");
    }
    Ok(texts.concat())
}

/// Gemini's own rules: a `400` whose `details[].reason` is `API_KEY_INVALID`
/// is a bad key, and so is a `403` (`PERMISSION_DENIED`: a wrong, blocked or
/// leaked key); a `400` `FAILED_PRECONDITION` is the free tier refused in the
/// user's country, not the recording. Any other `400` is the request's.
pub(super) fn code(refused: &Refused) -> Option<TranscribeCode> {
    match refused.status.as_u16() {
        400 if refused.has_code(&["API_KEY_INVALID"]) => Some(TranscribeCode::InvalidKey),
        400 if refused.has_code(&["FAILED_PRECONDITION"]) => Some(TranscribeCode::UpstreamRejected),
        403 => Some(TranscribeCode::InvalidKey),
        _ => None,
    }
}
