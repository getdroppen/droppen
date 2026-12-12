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
//!   key taken out first ([`droppen_base::process_env::redact_values_and_secrets`]);
//!   words that would still hold one (a key too short for that to take out)
//!   are not passed on at all. An answer whose text holds a key is refused.
//!   A provider that quotes a key back does not get it into a response or a
//!   log line: sending, reading and every failure's log line go through one
//!   [`Outbound`].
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
    /// The provider's name resolves inside the network, or its host is a
    /// proxy's name; nothing was sent.
    AddressRefused,
    /// The provider's name resolves to a fake-ip proxy's address, and it is
    /// none of [`PROVIDER_HOSTS`], which alone are dialled there; nothing was
    /// sent.
    FakeIp,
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

/// What a provider answers with a redirect: not followed, so the key goes
/// nowhere else.
const REDIRECT: &str = "the provider answered with a redirect, which is not followed";
/// What stands for a provider's words that hold a key no redaction can take
/// out.
const WITHHELD: &str = "the provider's message is withheld: it contains a stored key";
/// What stands for a provider's text that holds a key.
const QUOTED_KEY: &str = "the provider's answer contains a stored key, so it is not passed on";

/// One transcription on its way out: the client, the provider, and every
/// key that must not come back, the stored ones and the provider's own.
/// Sending, reading the answer, redacting and the log line of every failure
/// go through it, so no way out leaves one of them out.
pub(super) struct Outbound<'a> {
    client: &'a EndpointClient,
    provider: &'a VoiceProvider,
    secrets: Vec<&'a str>,
}

impl<'a> Outbound<'a> {
    /// `provider` on `client` (`droppen_base::outbound::endpoint_client`),
    /// with `stored`, every stored key: the key in hand is added, as a store
    /// read that failed leaves those as they were last read.
    pub(super) fn new(client: &'a EndpointClient, provider: &'a VoiceProvider, stored: &'a [String]) -> Self {
        let secrets = stored
            .iter()
            .map(String::as_str)
            .chain(key_of(provider))
            .filter(|secret| !secret.is_empty())
            .collect();
        Self { client, provider, secrets }
    }

    /// Send the recording `wav` and return its text.
    ///
    /// The caller has checked the recording ([`super::audio::check_wav`])
    /// and the provider's address
    /// ([`droppen_base::outbound::endpoint_is_acceptable`]).
    pub(super) async fn send(&self, wav: Vec<u8>) -> Result<String, Failure> {
        let http = self.client.http();
        let request = match self.provider.kind {
            VoiceProviderKind::Openai => openai::request(http, self.provider, wav),
            VoiceProviderKind::Gemini => gemini::request(http, self.provider, &wav),
            VoiceProviderKind::Fish => fish::request(http, self.provider, wav),
        };
        let response = match self.client.send(request).await {
            Ok(response) => response,
            Err(EndpointError::Refused(refused)) => return Err(self.address_refused(&refused.to_string(), false)),
            Err(EndpointError::ProxyName(name)) => return Err(self.address_refused(&format!("{name} is a proxy's name"), false)),
            Err(EndpointError::Unresolved(why)) => return Err(self.not_delivered(TranscribeCode::Network, self.redact(&why))),
            Err(EndpointError::Http(error)) => return Err(self.transport_failure(&error)),
        };
        let status = response.status();
        let ok = status.is_success();
        let (bytes, complete) = match read_capped(response, if ok { MAX_ANSWER_BYTES } else { MAX_ERROR_BYTES }).await {
            Ok(read) => read,
            Err(error) => return Err(self.transport_failure(&error)),
        };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if ok {
            return self.text_of(status, &body, complete);
        }
        let refused = Refused { status, body, text };
        let code = code_for(self.provider.kind, &refused);
        let detail = if status.is_redirection() {
            REDIRECT.to_string()
        } else {
            self.redact(&refused.message())
        };
        Err(self.refused(status, code, detail))
    }

    /// The text of a successful answer: all of it is checked for a key
    /// (Gemini's comes in parts), and one that holds a key is refused
    /// rather than cut.
    fn text_of(&self, status: StatusCode, body: &Value, complete: bool) -> Result<String, Failure> {
        let answer = match self.provider.kind {
            VoiceProviderKind::Openai => openai::text(body),
            VoiceProviderKind::Gemini => gemini::text(body),
            VoiceProviderKind::Fish => fish::text(body),
        };
        match answer {
            Ok(text) if self.holds_secret(&text) => Err(self.refused(status, TranscribeCode::UpstreamRejected, QUOTED_KEY.to_string())),
            Ok(text) => Ok(text.trim().to_string()),
            Err(why) => {
                let why = if complete { why } else { "the provider's answer is too large" };
                Err(self.refused(status, TranscribeCode::UpstreamRejected, why.to_string()))
            }
        }
    }

    /// Whether `text` holds any key.
    fn holds_secret(&self, text: &str) -> bool {
        self.secrets.iter().any(|secret| text.contains(secret))
    }

    /// `text` with every key taken out, cut to [`MAX_DETAIL_CHARS`]: taken
    /// out first, so no half of a key is left at the cut. The exact-value
    /// redaction leaves a value shorter than 8 bytes where it is rather than
    /// shred the words around it, so words that still hold a key are not
    /// passed on at all.
    fn redact(&self, text: &str) -> String {
        let redacted = redact_values_and_secrets(text, self.secrets.iter().copied());
        if self.holds_secret(&redacted) {
            return WITHHELD.to_string();
        }
        shorten(&redacted)
    }

    /// The provider answered with no text: logged with its status and code,
    /// `detail` redacted already. A `415` is the format this server sends,
    /// not the user's recording, so it is also logged as this server's
    /// error, with nothing the provider said.
    fn refused(&self, status: StatusCode, code: TranscribeCode, detail: String) -> Failure {
        let provider = self.provider;
        if status == StatusCode::UNSUPPORTED_MEDIA_TYPE {
            tracing::error!(
                provider_id = %provider.id,
                kind = provider.kind.as_str(),
                status = status.as_u16(),
                "voice: the provider refused the media type of the WAV this server sends"
            );
        }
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
    /// inside the network, or to a fake-ip proxy's address (`fake_ip`), as
    /// `why` says.
    fn address_refused(&self, why: &str, fake_ip: bool) -> Failure {
        let origin = endpoint_origin(&self.provider.base_url);
        tracing::warn!(provider_id = %self.provider.id, %origin, why, fake_ip, "voice: the provider's host is not one sent to; nothing sent");
        if fake_ip {
            Failure::FakeIp
        } else {
            Failure::AddressRefused
        }
    }

    /// A request that got no answer: its name did not resolve here, it could
    /// not be built, or it was not delivered (`detail`, redacted already).
    fn not_delivered(&self, code: TranscribeCode, detail: String) -> Failure {
        let provider = self.provider;
        let origin = endpoint_origin(&provider.base_url);
        tracing::warn!(provider_id = %provider.id, kind = provider.kind.as_str(), %origin, code = code.as_str(), %detail, "voice: transcription not delivered");
        Failure::Provider { code, detail }
    }

    /// A request that got no answer: refused where it was dialled (the name
    /// resolved inside the network by then), unbuildable, or not delivered.
    fn transport_failure(&self, error: &reqwest::Error) -> Failure {
        if let Some(refused) = refused_address(error) {
            return self.address_refused(&refused.to_string(), refused.fake_ip());
        }
        // A stored model or key that no header can carry (a row this server
        // did not write) is the request's fault, not the network's.
        if error.is_builder() {
            return self.not_delivered(TranscribeCode::UpstreamRejected, "the stored settings do not make a request".to_string());
        }
        if error.is_timeout() {
            return self.not_delivered(TranscribeCode::Network, "the provider did not answer in time".to_string());
        }
        self.not_delivered(TranscribeCode::Network, self.redact(&root_cause(error)))
    }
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

/// The ISO 639-1 code of a language hint, the one the OpenAI-style APIs and
/// most Fish models take: its primary subtag, lower-cased, when that has two
/// letters (`zh-Hant-TW` → `zh`). A BCP 47 tag uses a three-letter one
/// (`yue-Hant-HK`, `fil`) only for a language ISO 639-1 has no code for:
/// then no hint is sent, and the provider detects the language.
fn iso_639_1(tag: &str) -> Option<String> {
    primary_subtag(tag).filter(|primary| primary.len() == 2)
}

/// A language hint's primary subtag, lower-cased: the ISO 639-1 code of two
/// letters, or the ISO 639-3 code of three (`fil-PH` → `fil`).
fn primary_subtag(tag: &str) -> Option<String> {
    let primary = tag.split('-').next()?;
    let letters = (2..=3).contains(&primary.len()) && primary.bytes().all(|b| b.is_ascii_alphabetic());
    letters.then(|| primary.to_ascii_lowercase())
}

/// The provider's key, if one is stored: a provider at an address of its
/// own ([`needs_key`] false) without one is sent no credential and answers
/// for itself.
fn key_of(provider: &VoiceProvider) -> Option<&str> {
    provider.api_key.is_set().then(|| provider.api_key.expose())
}

/// The hosts of the providers voice input names. Each refuses a request
/// without a key; and a proxy in fake-ip mode answering for one is dialled
/// (`droppen_base::outbound::endpoint_client`), where a host of the user's
/// own is not.
pub(super) const PROVIDER_HOSTS: [&str; 4] = ["api.openai.com", "openrouter.ai", "generativelanguage.googleapis.com", "api.fish.audio"];

/// Whether `provider` is at one of [`PROVIDER_HOSTS`], which take nothing
/// without a key: a recording is not sent there only to be refused. An
/// address of the user's own (a self-hosted OpenAI-compatible service) may
/// need none.
pub(super) fn needs_key(provider: &VoiceProvider) -> bool {
    host_of(&provider.base_url).is_some_and(|host| PROVIDER_HOSTS.contains(&host.as_str()))
}

/// The host of `base_url` as a provider's own is compared with: lower-cased,
/// without the port, and without the dot that ends a fully qualified name
/// (`https://API.OpenAI.com.:443/v1` is `api.openai.com`).
fn host_of(base_url: &str) -> Option<String> {
    let url = reqwest::Url::parse(base_url).ok()?;
    Some(url.host_str()?.trim_end_matches('.').to_ascii_lowercase())
}

#[cfg(test)]
mod tests;
