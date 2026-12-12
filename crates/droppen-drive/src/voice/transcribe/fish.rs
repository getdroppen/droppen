//! Fish Audio's `POST {base}/v1/asr`: a multipart body with the recording as
//! `audio`, the key as a bearer token, and the model in a `model` header,
//! which is required: without it (or misspelled) Fish answers with its
//! oldest model, and bills it, without saying so. The language hint goes as
//! `language`, its ISO 639-1 code.

use reqwest::multipart::{Form, Part};
use serde_json::Value;

use super::{key_of, primary_language, Refused, TranscribeCode};
use crate::voice::store::VoiceProvider;

/// The request for `wav`.
pub(super) fn request(client: &reqwest::Client, provider: &VoiceProvider, wav: Vec<u8>) -> reqwest::RequestBuilder {
    let audio = Part::bytes(wav).file_name("audio.wav").mime_str("audio/wav").expect("a valid MIME type");
    let mut form = Form::new().part("audio", audio);
    if let Some(tag) = provider.language.as_deref() {
        form = form.text("language", primary_language(tag));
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
    body["text"].as_str().map(str::to_string).ok_or("the provider's answer holds no text")
}

/// Fish's own rule: a `415` is the format this server sent, not the user's
/// recording, so it is logged as this server's error.
pub(super) fn code(refused: &Refused) -> Option<TranscribeCode> {
    if refused.status.as_u16() == 415 {
        tracing::error!(code = ?refused.codes(), "voice: Fish Audio refused the WAV this server sends as an unsupported media type");
        return Some(TranscribeCode::UpstreamRejected);
    }
    None
}
