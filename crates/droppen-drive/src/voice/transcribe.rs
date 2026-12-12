//! Sending a recording to a provider and reading back its text.
//!
//! One adapter per API ([`VoiceProviderKind`]): OpenAI's multipart
//! `audio/transcriptions` (OpenAI, OpenRouter and any compatible address),
//! Gemini's `generateContent` with the audio inline, and Fish Audio's
//! `/v1/asr`. Each builds its request and reads its answer; what an answer
//! that is not text means is decided here, for all three:
//!
//! * **Nine codes** ([`TranscribeCode`]), the same whoever answered, read
//!   off the status and, where the status alone is ambiguous, the body
//!   (Gemini's `400` names a bad key by `details[].reason`; OpenAI's `429` is
//!   out of credit by `code`/`type`). A case no provider documents is
//!   mapped by its status.
//! * **The provider's own words, redacted**: at most [`MAX_DETAIL_CHARS`]
//!   characters of its message go back beside the code, with every stored
//!   key taken out first ([`droppen_base::process_env::redact_values_and_secrets`]).
//!   A provider that quotes the key back does not get it into a response or
//!   a log line.
//! * **Bounded reads**: an error body is read up to [`MAX_ERROR_BYTES`], an
//!   answer up to [`MAX_ANSWER_BYTES`].

mod fish;
mod gemini;
mod openai;

use gotcha::axum::http::StatusCode;
use serde_json::Value;

use droppen_base::outbound::{endpoint_origin, refused_address, EndpointClient, EndpointError};
use droppen_base::process_env::redact_values_and_secrets;

use super::store::{VoiceProvider, VoiceProviderKind};

/// The most bytes of an error answer read.
const MAX_ERROR_BYTES: usize = 4096;
/// The most bytes of a successful answer read: far more than two minutes of
/// speech come to, with Fish's segments and Gemini's envelope.
const MAX_ANSWER_BYTES: usize = 1024 * 1024;
/// The most characters of a provider's own words passed on.
const MAX_DETAIL_CHARS: usize = 300;

/// What a transcription that gave no text ended in: a code a client words in
/// the user's language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscribeCode {
    /// The provider refused the key.
    InvalidKey,
    /// The account behind the key has no credit left.
    OutOfCredit,
    /// The provider asks to slow down.
    RateLimited,
    /// The recording is not audio the provider (or this server) takes.
    UnsupportedAudio,
    /// The recording is too long or too large.
    TooLong,
    /// The recording is too short to hold a word.
    TooShort,
    /// The provider refused the request for a reason none of the others
    /// names (a region, a model, a redirect, an answer that holds no text).
    UpstreamRejected,
    /// The provider failed or is overloaded (`5xx`).
    UpstreamUnavailable,
    /// The provider was not reached, or did not answer in time.
    Network,
}

impl TranscribeCode {
    /// The code on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidKey => "invalid_key",
            Self::OutOfCredit => "out_of_credit",
            Self::RateLimited => "rate_limited",
            Self::UnsupportedAudio => "unsupported_audio",
            Self::TooLong => "too_long",
            Self::TooShort => "too_short",
            Self::UpstreamRejected => "upstream_rejected",
            Self::UpstreamUnavailable => "upstream_unavailable",
            Self::Network => "network",
        }
    }

    /// The status this server answers with.
    pub const fn status(self) -> StatusCode {
        match self {
            Self::UnsupportedAudio | Self::TooShort => StatusCode::BAD_REQUEST,
            Self::TooLong => StatusCode::PAYLOAD_TOO_LARGE,
            Self::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::UpstreamUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::InvalidKey | Self::OutOfCredit | Self::UpstreamRejected | Self::Network => StatusCode::BAD_GATEWAY,
        }
    }
}

/// Why a provider gave no text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Failure {
    /// The provider's answer, or the lack of one, as a code and the
    /// provider's own words (redacted).
    Provider {
        /// The code.
        code: TranscribeCode,
        /// What the provider said, or what went wrong on the way.
        detail: String,
    },
    /// The provider's name resolves inside the network; nothing was sent.
    AddressRefused,
}

/// What [`send`] needs besides the provider.
pub(super) struct Outbound<'a> {
    /// The client to send on (`droppen_base::outbound::endpoint_client`).
    pub client: &'a EndpointClient,
    /// Every stored key, taken out of whatever the provider says.
    pub secrets: &'a [String],
}

/// An answer that is not text: its status and the body read, as JSON when
/// it is JSON.
struct Refused {
    status: StatusCode,
    body: Value,
    text: String,
}

impl Refused {
    /// The machine-readable words an error body carries, wherever the
    /// provider puts them: `error.code`, `error.type`, `error.status`,
    /// `code`, and every `error.details[].reason`.
    fn codes(&self) -> Vec<String> {
        let error = &self.body["error"];
        let mut codes: Vec<String> = [&error["code"], &error["type"], &error["status"], &self.body["code"]]
            .into_iter()
            .filter_map(|value| match value {
                Value::String(text) => Some(text.clone()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            })
            .collect();
        if let Some(details) = error["details"].as_array() {
            codes.extend(details.iter().filter_map(|detail| detail["reason"].as_str().map(str::to_string)));
        }
        codes
    }

    /// Whether any of [`Self::codes`] is one of `wanted`.
    fn has_code(&self, wanted: &[&str]) -> bool {
        self.codes().iter().any(|code| wanted.contains(&code.as_str()))
    }

    /// The provider's message: `error.message`, `message`, `detail`, or the
    /// first line of a body that is not JSON.
    fn message(&self) -> String {
        let from_json = [
            &self.body["error"]["message"],
            &self.body["message"],
            &self.body["detail"],
            &self.body["error"],
        ]
        .into_iter()
        .find_map(Value::as_str);
        match from_json {
            Some(message) => message.to_string(),
            None => self.text.lines().find(|line| !line.trim().is_empty()).unwrap_or_default().to_string(),
        }
    }
}

/// The code for an answer that is not text, by the rules every provider
/// shares; an adapter's own rules ([`openai::code`], [`gemini::code`],
/// [`fish::code`]) come first.
fn shared_code(refused: &Refused) -> TranscribeCode {
    if refused.has_code(&["audio_too_short"]) {
        return TranscribeCode::TooShort;
    }
    if refused.has_code(&["audio_too_long"]) {
        return TranscribeCode::TooLong;
    }
    match refused.status.as_u16() {
        400 => TranscribeCode::UnsupportedAudio,
        401 => TranscribeCode::InvalidKey,
        402 => TranscribeCode::OutOfCredit,
        413 => TranscribeCode::TooLong,
        429 => TranscribeCode::RateLimited,
        500..=599 => TranscribeCode::UpstreamUnavailable,
        _ => TranscribeCode::UpstreamRejected,
    }
}

/// The code for an answer that is not text, from `kind`'s provider.
fn code_for(kind: VoiceProviderKind, refused: &Refused) -> TranscribeCode {
    let own = match kind {
        VoiceProviderKind::Openai => openai::code(refused),
        VoiceProviderKind::Gemini => gemini::code(refused),
        VoiceProviderKind::Fish => fish::code(refused),
    };
    own.unwrap_or_else(|| shared_code(refused))
}

/// Send the recording `wav` to `provider` and return its text.
///
/// The caller has checked the recording ([`super::audio::check_wav`]) and
/// the provider's address ([`droppen_base::outbound::endpoint_is_acceptable`]).
pub(super) async fn send(outbound: &Outbound<'_>, provider: &VoiceProvider, wav: Vec<u8>) -> Result<String, Failure> {
    let request = match provider.kind {
        VoiceProviderKind::Openai => openai::request(outbound.client.http(), provider, wav),
        VoiceProviderKind::Gemini => gemini::request(outbound.client.http(), provider, &wav),
        VoiceProviderKind::Fish => fish::request(outbound.client.http(), provider, wav),
    };
    // The key in hand as well as the stored ones: a store read that failed
    // leaves those as they were last read.
    let secrets = outbound.secrets.iter().map(String::as_str).chain(key_of(provider));
    let redact = |text: &str| shorten(&redact_values_and_secrets(text, secrets.clone()));
    let response = match outbound.client.send(request).await {
        Ok(response) => response,
        Err(EndpointError::Refused(refused)) => return Err(address_refused(provider, Some(refused.address))),
        Err(EndpointError::Unresolved(why)) => return Err(unresolved(provider, &redact(&why))),
        Err(EndpointError::Http(error)) => return Err(transport_failure(provider, &error, redact)),
    };
    let status = response.status();
    let ok = status.is_success();
    let (bytes, complete) = match read_capped(response, if ok { MAX_ANSWER_BYTES } else { MAX_ERROR_BYTES }).await {
        Ok(read) => read,
        Err(error) => return Err(transport_failure(provider, &error, redact)),
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if ok {
        let answer = match provider.kind {
            VoiceProviderKind::Openai => openai::text(&body),
            VoiceProviderKind::Gemini => gemini::text(&body),
            VoiceProviderKind::Fish => fish::text(&body),
        };
        return match answer {
            Ok(text) => Ok(text.trim().to_string()),
            Err(why) => {
                let why = if complete { why } else { "the provider's answer is too large" };
                Err(failed(provider, status, TranscribeCode::UpstreamRejected, why.to_string()))
            }
        };
    }
    let refused = Refused { status, body, text };
    let code = code_for(provider.kind, &refused);
    let detail = if status.is_redirection() {
        "the provider answered with a redirect, which is not followed".to_string()
    } else {
        redact(&refused.message())
    };
    Err(failed(provider, status, code, detail))
}

/// A failure, logged without the key (`detail` is redacted already).
fn failed(provider: &VoiceProvider, status: StatusCode, code: TranscribeCode, detail: String) -> Failure {
    tracing::warn!(
        provider_id = %provider.id,
        kind = provider.kind.as_str(),
        origin = %endpoint_origin(&provider.base_url),
        status = status.as_u16(),
        code = code.as_str(),
        %detail,
        "voice: transcription refused"
    );
    Failure::Provider { code, detail }
}

/// A request not sent: the provider's host is, or its name resolves,
/// inside the network (`address`, the first such one, when it is known).
fn address_refused(provider: &VoiceProvider, address: Option<std::net::IpAddr>) -> Failure {
    let origin = endpoint_origin(&provider.base_url);
    tracing::warn!(provider_id = %provider.id, %origin, ?address, "voice: the provider's host resolves inside the network; nothing sent");
    Failure::AddressRefused
}

/// A request not sent: the provider's name does not resolve here (`why`,
/// redacted).
fn unresolved(provider: &VoiceProvider, why: &str) -> Failure {
    let origin = endpoint_origin(&provider.base_url);
    tracing::warn!(provider_id = %provider.id, %origin, detail = %why, "voice: the provider's name does not resolve; nothing sent");
    Failure::Provider {
        code: TranscribeCode::Network,
        detail: why.to_string(),
    }
}

/// A request that got no answer: refused where it was dialled (the name
/// resolved inside the network by then), unbuildable, or not delivered.
fn transport_failure(provider: &VoiceProvider, error: &reqwest::Error, redact: impl Fn(&str) -> String) -> Failure {
    let origin = endpoint_origin(&provider.base_url);
    if refused_address(error) {
        return address_refused(provider, None);
    }
    // A stored model or key that no header can carry (a row this server
    // did not write) is the request's fault, not the network's.
    let (code, detail) = if error.is_builder() {
        (TranscribeCode::UpstreamRejected, "the stored settings do not make a request".to_string())
    } else if error.is_timeout() {
        (TranscribeCode::Network, "the provider did not answer in time".to_string())
    } else {
        (TranscribeCode::Network, redact(&root_cause(error)))
    };
    tracing::warn!(provider_id = %provider.id, kind = provider.kind.as_str(), %origin, code = code.as_str(), %detail, "voice: transcription not delivered");
    Failure::Provider { code, detail }
}

/// The innermost cause of `error`: "Connection refused", "dns error", a TLS
/// failure; the URL reqwest's own words carry left out.
fn root_cause(error: &(dyn std::error::Error + 'static)) -> String {
    let mut cause = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    cause.to_string()
}

/// `text` cut to [`MAX_DETAIL_CHARS`] characters, on one line.
fn shorten(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MAX_DETAIL_CHARS) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// At most `cap` bytes of `response`'s body, and whether that is all of it.
async fn read_capped(mut response: reqwest::Response, cap: usize) -> Result<(Vec<u8>, bool), reqwest::Error> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        let room = cap - body.len();
        if chunk.len() > room {
            body.extend_from_slice(&chunk[..room]);
            return Ok((body, false));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, true))
}

/// The primary subtag of a language hint, lower-cased: `zh-Hant-TW` → `zh`,
/// the ISO 639-1 code the OpenAI-style and Fish APIs take.
fn primary_language(tag: &str) -> String {
    tag.split('-').next().unwrap_or(tag).to_ascii_lowercase()
}

/// The provider's key, if one is stored: a provider at an address of its
/// own ([`needs_key`] false) without one is sent no credential and answers
/// for itself.
fn key_of(provider: &VoiceProvider) -> Option<&str> {
    provider.api_key.is_set().then(|| provider.api_key.expose())
}

/// The hosts of the providers voice input names: each refuses a request
/// without a key.
const KEYED_HOSTS: [&str; 4] = ["api.openai.com", "openrouter.ai", "generativelanguage.googleapis.com", "api.fish.audio"];

/// Whether `provider` is at one of [`KEYED_HOSTS`], which take nothing
/// without a key: a recording is not sent there only to be refused. An
/// address of the user's own (a self-hosted OpenAI-compatible service) may
/// need none.
pub(super) fn needs_key(provider: &VoiceProvider) -> bool {
    let host = reqwest::Url::parse(&provider.base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase));
    host.is_some_and(|host| KEYED_HOSTS.contains(&host.as_str()))
}

#[cfg(test)]
mod tests;
