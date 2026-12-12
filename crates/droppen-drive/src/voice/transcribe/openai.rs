//! OpenAI's `POST {base}/audio/transcriptions`, which OpenRouter and other
//! OpenAI-compatible addresses take as well: a multipart body with the
//! recording as `file` and the `model`, the key as a bearer token.
//!
//! The language hint goes as `language`, its ISO 639-1 code; OpenAI's own
//! `gpt-transcribe` models take `languages[]` instead and refuse both.

use reqwest::multipart::{Form, Part};
use serde_json::Value;

use super::{key_of, primary_language, Refused, TranscribeCode};
use crate::voice::store::VoiceProvider;

/// OpenAI's own host, where the `gpt-transcribe` models take `languages[]`.
const OPENAI_HOST: &str = "api.openai.com";

/// The request for `wav`.
pub(super) fn request(client: &reqwest::Client, provider: &VoiceProvider, wav: Vec<u8>) -> reqwest::RequestBuilder {
    let file = Part::bytes(wav).file_name("audio.wav").mime_str("audio/wav").expect("a valid MIME type");
    let mut form = Form::new().part("file", file).text("model", provider.model.clone());
    if let Some(tag) = provider.language.as_deref() {
        let field = if takes_languages(provider) { "languages[]" } else { "language" };
        form = form.text(field, primary_language(tag));
    }
    let request = client.post(format!("{}/audio/transcriptions", provider.base_url)).multipart(form);
    match key_of(provider) {
        Some(key) => request.bearer_auth(key),
        None => request,
    }
}

/// Whether the provider is OpenAI's own and its model a `gpt-transcribe` one.
fn takes_languages(provider: &VoiceProvider) -> bool {
    let host = reqwest::Url::parse(&provider.base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase));
    host.as_deref() == Some(OPENAI_HOST) && provider.model.starts_with("gpt-transcribe")
}

/// The text of a successful answer: `{"text": …}`.
pub(super) fn text(body: &Value) -> Result<String, &'static str> {
    body["text"].as_str().map(str::to_string).ok_or("the provider's answer holds no text")
}

/// OpenAI's own rule: a `429` is the account's credit run out when its
/// `code` or `type` says so (`credit_balance_exhausted`, `insufficient_quota`),
/// and a rate limit otherwise.
pub(super) fn code(refused: &Refused) -> Option<TranscribeCode> {
    if refused.status.as_u16() != 429 {
        return None;
    }
    Some(if refused.has_code(&["credit_balance_exhausted", "insufficient_quota"]) {
        TranscribeCode::OutOfCredit
    } else {
        TranscribeCode::RateLimited
    })
}
