//! HTTP routes for the speech-to-text providers (`/api/voice/*`).
//!
//! * **No key echo**: every response is a [`VoiceProviderInfo`] or a list of
//!   them, which say `hasKey` and nothing more.
//! * **Primary credentials only**: session notify tokens (`rhn1`), agent-bus
//!   tokens (`rha1`), MCP proxy tokens (`rhm1`), bridged plugin frames
//!   (`X-Rh-Plugin`), and `cloud:agent-sync` are refused with `403`, the rule
//!   of the extra MCP servers' routes. In `droppen-agent::bridge::ROUTES` the
//!   list is `Use` and every change `Posture` (admin device + 12 h fresh view).
//!   In open mode (`auth.enabled = false`) any unauthenticated loopback caller
//!   passes, as on `/api/chat-provider`.

use std::sync::Arc;

use gotcha::axum::extract::{FromRef, FromRequestParts};
use gotcha::axum::http::request::Parts;
use gotcha::{api, GotchaRouter, Json, State};

use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath};
use droppen_http::SendResult;

use crate::mcp::routes::{McpCaller, PrimaryWords};
use crate::Drive;

use super::store::{VoiceDefault, VoiceProviderInfo, VoiceProviderList, VoiceProviderUpdate, VoiceStoreError};

/// State slice used by `/api/voice/*` routes.
#[derive(Clone)]
pub struct VoiceState {
    /// Application drive owning paths, auth, and the provider store.
    pub drive: Arc<Drive>,
}
droppen_http::substate!(VoiceState);

/// What the refusals of the voice routes say.
const VOICE_WORDS: PrimaryWords = PrimaryWords {
    scoped: "voice input settings require a primary user credential, not a session or agent token",
    plugin: "plugins cannot manage voice input settings",
    primary: "voice input settings require a primary user credential",
};

/// The caller of a voice route, judged as the MCP server routes judge theirs
/// ([`McpCaller`]). Annotated `#[api(skip)]` so it adds nothing to OpenAPI.
pub struct VoiceCaller(McpCaller);

impl<S: Send + Sync> FromRequestParts<S> for VoiceCaller {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        McpCaller::from_request_parts(parts, state).await.map(Self)
    }
}

impl VoiceCaller {
    fn require_primary(&self, state: &VoiceState) -> Result<(), ApiError> {
        self.0.require_primary_for(&state.drive.auth, &VOICE_WORDS)
    }
}

/// A store refusal as the status it answers with. The messages never carry
/// a key.
fn store_error(error: VoiceStoreError) -> ApiError {
    match error {
        VoiceStoreError::Invalid(msg) => ApiError::bad_request(msg),
        VoiceStoreError::NotFound => ApiError::not_found("no such voice provider"),
        VoiceStoreError::Conflict(msg) => ApiError::conflict(msg),
        VoiceStoreError::Internal(msg) => ApiError::internal(msg),
    }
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
pub async fn list_voice_providers(
    State(state): State<VoiceState>,
    #[api(skip)] caller: VoiceCaller,
) -> Result<Json<VoiceProviderList>, ApiError> {
    caller.require_primary(&state)?;
    state.drive.voice.store().list_info().map(Json).map_err(store_error)
}

/// Add or update a speech-to-text provider.
///
/// Every field is a patch. `kind` is required when adding one; `baseUrl` and
/// `model` then default to the kind's own. The base URL must be `https://` to
/// a public host. `apiKey` is write-only: absent keeps the stored key, a value
/// replaces it, `""` clears it, `null` is refused. Changing `kind` or
/// `baseUrl` of a provider that has a key needs the key again. The first
/// provider added becomes the default.
#[api(
    id = "put_voice_provider",
    group = "voice",
    summary = "Add or update a voice input provider",
    responses(200 = "The provider as now configured (hasKey only, never the key)"),
    errors(
        400 = "Invalid id, kind, label, base URL, API key, model or language; a null API key; a changed kind or base URL without the key; or the provider limit",
        403 = "Primary user credential required (session and agent tokens and plugins are refused)",
        409 = "Stored row uses an unrecognized format and cannot be safely overwritten"
    )
)]
pub async fn put_voice_provider(
    State(state): State<VoiceState>,
    #[api(skip)] caller: VoiceCaller,
    ApiPath(id): ApiPath<String>,
    ApiJson(body): ApiJson<VoiceProviderUpdate>,
) -> Result<Json<VoiceProviderInfo>, ApiError> {
    caller.require_primary(&state)?;
    let (saved, created) = state.drive.voice.store().upsert(&id, &body).map_err(store_error)?;
    let _ = state.drive.voice.refresh_secrets();
    tracing::info!(
        provider_id = %saved.id,
        kind = saved.kind.as_str(),
        created,
        has_key = !saved.api_key.is_empty(),
        "voice: provider saved"
    );
    Ok(Json(saved.info()))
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
        404 = "No such voice provider"
    )
)]
pub async fn delete_voice_provider(
    State(state): State<VoiceState>,
    #[api(skip)] caller: VoiceCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<SendResult>, ApiError> {
    caller.require_primary(&state)?;
    state.drive.voice.store().remove(&id).map_err(store_error)?;
    let _ = state.drive.voice.refresh_secrets();
    tracing::info!(provider_id = %id, "voice: provider removed");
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
        404 = "No such voice provider"
    )
)]
pub async fn set_voice_default(
    State(state): State<VoiceState>,
    #[api(skip)] caller: VoiceCaller,
    ApiJson(body): ApiJson<VoiceDefault>,
) -> Result<Json<VoiceProviderList>, ApiError> {
    caller.require_primary(&state)?;
    let store = state.drive.voice.store();
    store.set_default(&body.id).map_err(store_error)?;
    store.list_info().map(Json).map_err(store_error)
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
    }
}

#[cfg(test)]
mod tests;
