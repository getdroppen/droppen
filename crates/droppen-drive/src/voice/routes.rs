//! HTTP routes for the speech-to-text providers (`/api/voice/*`).
//!
//! * **No key echo**: every response is a [`VoiceProviderInfo`] or a list of
//!   them, which say `hasKey` and nothing more.
//! * **Primary credentials only** ([`PrimaryCaller`]): session notify tokens
//!   (`rhn1`), agent-bus tokens (`rha1`), MCP proxy tokens (`rhm1`), bridged
//!   plugin frames (`X-Rh-Plugin`), and `cloud:agent-sync` are refused with
//!   `403`, the rule of the extra MCP servers' routes. In
//!   `droppen-agent::bridge::ROUTES` the list is `Use` and every change
//!   `Posture` (admin device + 12 h fresh view). In open mode
//!   (`auth.enabled = false`) any unauthenticated loopback caller passes, as
//!   on `/api/chat-provider`.
//! * **Adding is not changing**: `PUT /api/voice/providers/{id}?create=true`
//!   adds and answers `409` when the id is taken; without it the provider must
//!   exist (`404`). A client working from a stale list cannot overwrite a
//!   provider someone else just added, nor bring back one just removed.
//! * **Refusals carry a code** (`voice_*`, [`Refusal::code`](super::Refusal::code)) beside the
//!   English sentence, for the client to say in the user's language.
//! * **Audit logging without secrets**: every add, change, removal and choice
//!   of default writes an `agent_audit_log` row (`voice_provider_create`,
//!   `voice_provider_update`, `voice_provider_delete`,
//!   `voice_provider_default`) with the id, kind, address origin and whether
//!   a key is stored.
//! * **Transcription** (`POST /api/voice/transcribe`) is for the same
//!   callers, `Use` in `ROUTES` and listed in `BLOB_ROUTES`, so a phone sends
//!   its recording through the bridge. Its body cap is the recording's
//!   ([`MAX_AUDIO_BYTES`]) and the multipart framing; every other route
//!   keeps axum's 2 MiB.

use std::sync::Arc;

use gotcha::axum::extract::multipart::{MultipartError, MultipartRejection};
use gotcha::axum::extract::{DefaultBodyLimit, FromRef, FromRequest, Multipart, Request};
use gotcha::axum::http::StatusCode;
use gotcha::oas::{Parameter, RequestBody};
use gotcha::{api, Either, GotchaRouter, Json, ParameterProvider, Schematic, State};
use serde::{Deserialize, Serialize};

use droppen_http::SendResult;
use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath, ApiQuery};

use crate::Drive;
use crate::credential_settings::{PrimaryCaller, PrimaryWords};

use super::audio::{Arriving, AudioRefusal, MAX_AUDIO_BYTES};
use super::audit::{VoiceChange, record_voice_audit};
use super::store::{SaveMode, VoiceDefault, VoiceProviderInfo, VoiceProviderList, VoiceProviderUpdate, VoiceStoreError};
use super::{TranscribeCode, TranscribeError};

/// Headroom over [`MAX_AUDIO_BYTES`] for the multipart framing around the
/// recording: one at the cap still arrives, one over it is refused with the
/// handler's own code.
const MULTIPART_OVERHEAD: usize = 64 * 1024;

/// The transcription route's body cap: a recording at [`MAX_AUDIO_BYTES`]
/// and the multipart framing around it. The bridge holds a recording sent
/// through it to the same cap (`droppen_agent::bridge::TRANSCRIBE_BODY_MAX`).
pub const TRANSCRIBE_BODY_MAX: usize = MAX_AUDIO_BYTES + MULTIPART_OVERHEAD;

/// State slice used by `/api/voice/*` routes.
#[derive(Clone)]
pub struct VoiceState {
    /// Application drive owning paths, auth, and the provider store.
    pub drive: Arc<Drive>,
}
droppen_http::substate!(VoiceState);

/// Query of `PUT /api/voice/providers/{id}`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, Schematic)]
pub struct VoiceSaveQuery {
    /// `true` adds a new provider and answers `409` when the id is taken;
    /// absent or `false` changes an existing one and answers `404` when there
    /// is none.
    pub create: Option<bool>,
}

/// Query of `POST /api/voice/transcribe`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, Schematic)]
pub struct VoiceTranscribeQuery {
    /// The provider to transcribe with; absent for the default one.
    pub provider: Option<String>,
}

/// The body of `POST /api/voice/transcribe`, for the API description: the
/// handler reads the one part.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct VoiceRecording {
    /// The recording: a WAV file of 16 kHz mono 16-bit PCM, at most 120 s.
    pub audio: serde_json::Value,
}

/// What a provider made of a recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct VoiceTranscript {
    /// The text, trimmed; empty when the provider heard no words.
    pub text: String,
    /// The provider that transcribed it.
    pub provider_id: String,
}

/// What the refusals of the voice routes say.
const VOICE_WORDS: PrimaryWords = PrimaryWords {
    scoped: "voice input settings require a primary user credential, not a session or agent token",
    plugin: "plugins cannot manage voice input settings",
    primary: "voice input settings require a primary user credential",
};

/// What the refusals of the transcription say.
const TRANSCRIBE_WORDS: PrimaryWords = PrimaryWords {
    scoped: "voice input requires a primary user credential, not a session or agent token",
    plugin: "plugins cannot use voice input",
    primary: "voice input requires a primary user credential",
};

/// A store failure as the status and code it answers with. The words never
/// carry a key.
fn store_error(error: VoiceStoreError) -> ApiError {
    let words = error.to_string();
    let (status, code) = match &error {
        VoiceStoreError::Invalid(refusal) => (StatusCode::BAD_REQUEST, refusal.code()),
        VoiceStoreError::NotFound => (StatusCode::NOT_FOUND, "voice_provider_not_found"),
        VoiceStoreError::Exists => (StatusCode::CONFLICT, "voice_provider_exists"),
        VoiceStoreError::Unreadable => (StatusCode::CONFLICT, "voice_provider_unreadable"),
        VoiceStoreError::Internal { source, .. } => {
            tracing::warn!(error = %words, %source, "voice: store failure");
            return ApiError::internal(words);
        }
    };
    ApiError::hinted(status, code, &words)
}

/// List the speech-to-text providers configured on this device and the
/// default among them. Each says whether it has an API key (`hasKey`); the
/// key itself is never returned.
#[api(
    id = "voice_providers",
    group = "voice",
    summary = "List voice input providers",
    responses(200 = "Configured speech-to-text providers, oldest first, and the default (hasKey only, never the key)"),
    errors(403 = "Primary user credential required (session and agent tokens and plugins are refused)")
)]
pub(super) async fn list_voice_providers(
    State(state): State<VoiceState>,
    #[api(skip)] caller: PrimaryCaller,
) -> Result<Json<VoiceProviderList>, ApiError> {
    caller.require_primary_for(&state.drive.auth, &VOICE_WORDS)?;
    let providers = state.drive.voice.store().list().map_err(store_error)?;
    Ok(Json(providers.info()))
}

/// Add or update a speech-to-text provider.
///
/// `?create=true` adds one (`409` when the id is taken); without it the
/// provider must exist (`404`). Every field is a patch. `kind` is required
/// when adding one; `baseUrl` and `model` then default to the kind's own. The
/// base URL must be `https://` to a public host and is stored normalized.
/// `apiKey` is write-only: absent keeps the stored key, a value replaces it,
/// `""` clears it, `null` is refused. Changing `kind` or `baseUrl` of a
/// provider that has a key needs the key again. The first provider added
/// becomes the default. Refusals carry a `voice_*` code.
#[api(
    id = "put_voice_provider",
    group = "voice",
    summary = "Add or update a voice input provider",
    responses(200 = "The provider as now configured (hasKey only, never the key)"),
    errors(
        400 = "Invalid id, kind, label, base URL, API key, model or language; a null API key; a changed kind or base URL without the key; or the provider limit (`voice_*` code)",
        403 = "Primary user credential required (session and agent tokens and plugins are refused)",
        404 = "No such voice provider to change (`voice_provider_not_found`)",
        409 = "Adding under an id that is taken (`voice_provider_exists`), or a stored row this version cannot read (`voice_provider_unreadable`)"
    )
)]
pub(super) async fn put_voice_provider(
    State(state): State<VoiceState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiPath(id): ApiPath<String>,
    ApiQuery(query): ApiQuery<VoiceSaveQuery>,
    ApiJson(body): ApiJson<VoiceProviderUpdate>,
) -> Result<Json<VoiceProviderInfo>, ApiError> {
    caller.require_primary_for(&state.drive.auth, &VOICE_WORDS)?;
    let mode = if query.create == Some(true) {
        SaveMode::Create
    } else {
        SaveMode::Update
    };
    let saved = state.drive.voice.store().save(&id, &body, mode).map_err(store_error)?;
    state.drive.voice.refresh_secrets();
    let change = if saved.created { VoiceChange::Create } else { VoiceChange::Update };
    record_voice_audit(&state.drive, &caller, change, &saved.provider.id, Some(&saved.provider));
    Ok(Json(saved.provider.info()))
}

/// Remove a speech-to-text provider and its stored API key. When it was the
/// default, the oldest provider left becomes the default.
#[api(
    id = "delete_voice_provider",
    group = "voice",
    summary = "Remove a voice input provider",
    responses(200 = "The provider and its key are removed"),
    errors(
        403 = "Primary user credential required (session and agent tokens and plugins are refused)",
        404 = "No such voice provider (`voice_provider_not_found`)"
    )
)]
pub(super) async fn delete_voice_provider(
    State(state): State<VoiceState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<SendResult>, ApiError> {
    caller.require_primary_for(&state.drive.auth, &VOICE_WORDS)?;
    let removed = state.drive.voice.store().remove(&id).map_err(store_error)?;
    state.drive.voice.refresh_secrets();
    record_voice_audit(&state.drive, &caller, VoiceChange::Delete, &id, removed.as_ref());
    Ok(Json(SendResult { accepted: true }))
}

/// Choose the provider voice input uses.
#[api(
    id = "set_voice_default",
    group = "voice",
    summary = "Set the default voice input provider",
    responses(200 = "Configured speech-to-text providers and the new default (hasKey only, never the key)"),
    errors(
        403 = "Primary user credential required (session and agent tokens and plugins are refused)",
        404 = "No such voice provider (`voice_provider_not_found`)"
    )
)]
pub(super) async fn set_voice_default(
    State(state): State<VoiceState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiJson(body): ApiJson<VoiceDefault>,
) -> Result<Json<VoiceProviderList>, ApiError> {
    caller.require_primary_for(&state.drive.auth, &VOICE_WORDS)?;
    let store = state.drive.voice.store();
    store.set_default(&body.id).map_err(store_error)?;
    // The default has changed: its row is written even when reading the list
    // back fails, then by id alone.
    let providers = store.list();
    let chosen = providers
        .as_ref()
        .ok()
        .and_then(|providers| providers.list.iter().find(|provider| provider.id == body.id));
    record_voice_audit(&state.drive, &caller, VoiceChange::Default, &body.id, chosen);
    Ok(Json(providers.map_err(store_error)?.info()))
}

/// A transcription that gave no text as the status and code it answers
/// with: a refused recording or setting with its sentence (`hint`), a
/// provider's answer with its own words, redacted (`detail`).
fn transcribe_error(error: TranscribeError) -> ApiError {
    let words = error.to_string();
    match error {
        TranscribeError::Audio(refusal) => {
            let code = refusal.code();
            ApiError::hinted(code.status(), code.as_str(), &words)
        }
        TranscribeError::Store(error) => store_error(error),
        TranscribeError::NoProvider => ApiError::hinted(StatusCode::CONFLICT, "voice_no_provider", &words),
        TranscribeError::NotFound => ApiError::hinted(StatusCode::NOT_FOUND, "voice_provider_not_found", &words),
        TranscribeError::NoKey => ApiError::hinted(StatusCode::CONFLICT, TranscribeCode::InvalidKey.as_str(), &words),
        TranscribeError::NotPublic | TranscribeError::FakeIp => ApiError::hinted(StatusCode::CONFLICT, "voice_base_url_not_public", &words),
        TranscribeError::Provider { code, detail } => ApiError::detailed(code.status(), code.as_str(), &detail),
        TranscribeError::NoClient => ApiError::internal(words),
    }
}

/// A request's multipart body, or why it has none (no `multipart/form-data`
/// type, or no boundary). Never refused here: the handler answers a caller it
/// refuses first, then a body it cannot read with its own code.
pub(super) struct Upload(Result<Multipart, MultipartRejection>);

impl<S: Send + Sync> FromRequest<S> for Upload {
    type Rejection = std::convert::Infallible;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(Multipart::from_request(request, state).await))
    }
}

impl ParameterProvider for Upload {
    fn generate(url: String) -> Either<Vec<Parameter>, RequestBody> {
        <Multipart as ParameterProvider>::generate(url)
    }

    fn is_request_body() -> bool {
        true
    }
}

/// The `audio` part of `upload`, read as it arrives: refused as soon as it
/// is past [`MAX_AUDIO_BYTES`] or its header says more than two minutes,
/// not once it has all come.
async fn take_audio(upload: Upload) -> Result<Vec<u8>, AudioRefusal> {
    let Upload(Ok(mut multipart)) = upload else {
        return Err(AudioRefusal::Missing);
    };
    let unreadable = |error: MultipartError| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            AudioRefusal::TooLong
        } else {
            AudioRefusal::Missing
        }
    };
    while let Some(mut field) = multipart.next_field().await.map_err(unreadable)? {
        if field.name() != Some("audio") {
            continue;
        }
        let mut audio = Arriving::default();
        while let Some(piece) = field.chunk().await.map_err(unreadable)? {
            audio.push(&piece)?;
        }
        return Ok(audio.into_bytes());
    }
    Err(AudioRefusal::Missing)
}

/// Transcribe a recording with the provider `?provider=`, or the default.
///
/// The recording is the `audio` part: a WAV file of 16 kHz mono 16-bit PCM,
/// at most 120 s (4 MiB), refused as soon as its bytes say it is longer. It
/// goes to the provider as it is, on a client that checks every address the
/// provider's name resolves to and follows no redirect. A refusal carries a
/// code: the recording's or the setting's (`unsupported_audio`, `too_long`,
/// `too_short`, `voice_*`, and `invalid_key` when a provider that needs a key
/// has none) with a `hint`, or the provider's (`invalid_key`,
/// `out_of_credit`, `rate_limited`, `unsupported_audio`, `too_long`,
/// `too_short`, `upstream_rejected`, `upstream_unavailable`, `network`) with
/// its own words, redacted, as `detail`.
#[api(
    id = "transcribe_voice",
    group = "voice",
    summary = "Transcribe a recording",
    responses(200 = "The provider's text for the recording"),
    errors(
        400 = "No multipart body, or no 16 kHz mono 16-bit WAV as its `audio` part (`unsupported_audio`), shorter than 100 ms (`too_short`), or the provider refused the audio",
        403 = "Primary user credential required (session and agent tokens and plugins are refused)",
        404 = "No such voice provider (`voice_provider_not_found`)",
        409 = "No provider configured (`voice_no_provider`), an address that is not public or, behind a proxy in fake-IP (TUN) mode, a custom address (`voice_base_url_not_public`), no key stored for OpenAI, OpenRouter, Gemini or Fish Audio (`invalid_key`, nothing sent), or a stored row this version cannot read",
        413 = "Longer than 120 s or larger than 4 MiB (`too_long`)",
        429 = "The provider asks to slow down (`rate_limited`)",
        502 = "The provider refused the key (`invalid_key`), has no credit (`out_of_credit`), refused the request (`upstream_rejected`), or was not reached (`network`)",
        503 = "The provider failed or is overloaded (`upstream_unavailable`)"
    ),
    request_body(content_type = "multipart/form-data", body = "VoiceRecording", description = "The recording, as the `audio` part")
)]
pub(super) async fn transcribe_voice(
    State(state): State<VoiceState>,
    #[api(skip)] caller: PrimaryCaller,
    ApiQuery(query): ApiQuery<VoiceTranscribeQuery>,
    upload: Upload,
) -> Result<Json<VoiceTranscript>, ApiError> {
    caller.require_primary_for(&state.drive.auth, &TRANSCRIBE_WORDS)?;
    let wav = take_audio(upload).await.map_err(|refusal| transcribe_error(refusal.into()))?;
    let transcript = state
        .drive
        .voice
        .transcribe(query.provider.as_deref(), wav)
        .await
        .map_err(transcribe_error)?;
    Ok(Json(transcript))
}

impl VoiceState {
    /// Register the `/api/voice/*` routes on `router`.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        VoiceState: FromRef<S>,
    {
        router
            .get("/api/voice/providers", list_voice_providers)
            .put("/api/voice/providers/{id}", put_voice_provider)
            .delete("/api/voice/providers/{id}", delete_voice_provider)
            .put("/api/voice/default", set_voice_default)
            .route(
                "/api/voice/transcribe",
                gotcha::post(transcribe_voice).layer(DefaultBodyLimit::max(TRANSCRIBE_BODY_MAX)),
            )
    }
}

#[cfg(test)]
mod tests;
