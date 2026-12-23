//! Web Push HTTP wire shapes ([`VapidKey`], [`SubscribeBody`],
//! [`UnsubscribeBody`]), [`PushState`], and route handlers ([`vapid_key`],
//! [`subscribe`], [`unsubscribe`]).

use std::sync::Arc;

use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, Schematic, State, WithStatus};
use serde::{Deserialize, Serialize};

use droppen_http::error::ApiError;
use droppen_http::extract::ApiJson;
use droppen_http::openapi_ext::Optional;
use droppen_http::SendResult;
use droppen_instance::paths::Paths;

use super::store;
#[cfg(doc)]
use super::CLIENT;

/// The key a browser passes to `pushManager.subscribe`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct VapidKey {
    /// base64url of the uncompressed P-256 public point, ready to be handed to
    /// `applicationServerKey` after the client's own base64url-to-bytes step.
    pub public_key: String,
}

/// The `keys` half of a browser's `PushSubscription`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct SubscriptionKeys {
    /// The subscription's public key, base64url of an uncompressed P-256 point.
    pub p256dh: String,
    /// The subscription's auth secret, base64url of 16 bytes.
    pub auth: String,
}

/// A new subscription.
///
/// Deliberately the exact shape of `PushSubscription.toJSON()`, so a client
/// posts what the browser handed it rather than unpacking and re-packing it —
/// one fewer place the two keys can be swapped.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct SubscribeBody {
    /// The push service URL. Unique per device; re-posting one replaces it.
    pub endpoint: String,
    /// The two keys the payload is encrypted against.
    pub keys: SubscriptionKeys,
    /// Optional name for the device, for a future management UI.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub label: Optional<String>,
}

/// Which subscription to forget.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct UnsubscribeBody {
    /// The endpoint of the subscription to remove.
    pub endpoint: String,
}

/* ── routes ──────────────────────────────────────────────────────────── */

/// The env opt-in that lets plain-HTTP loopback endpoints through.
///
/// Off in production, where every real push service is HTTPS and a plain-HTTP
/// endpoint would only ever be a mistake or an attempt to make this server post
/// to something on its own host. The send-path integration tests set it to reach
/// a loopback listener over a real socket, and it is also useful while diagnosing
/// locally — but it is never on unless a deployment says so in so many words:
/// `1`, `true`, `yes` or `on` (any case), never `0`, `false` or an empty value.
pub(super) const ALLOW_INSECURE_ENDPOINT_ENV: &str = "DROPPEN_PUSH_ALLOW_INSECURE_ENDPOINT";

/// Whether plain-HTTP loopback endpoints are permitted in this process.
pub(super) fn insecure_endpoints_allowed() -> bool {
    droppen_base::env::flag(ALLOW_INSECURE_ENDPOINT_ENV)
}

/// Whether an endpoint is somewhere this server is willing to send to.
///
/// Push services are always HTTPS, so production requires it. Plain HTTP is
/// accepted only for loopback and only when [`ALLOW_INSECURE_ENDPOINT_ENV`] is
/// set — the opt-in the send path is tested through, where there is nothing on
/// the wire to protect. Note this is a *first-hop* check: the shared [`CLIENT`]
/// does not follow redirects, so an endpoint cannot 3xx its way to somewhere
/// this would have refused.
pub(super) fn endpoint_is_acceptable(endpoint: &str) -> bool {
    droppen_base::outbound::endpoint_is_acceptable(endpoint, insecure_endpoints_allowed())
}

/// What the push routes use of the server's state: the instance whose push
/// key and subscriptions these are.
#[derive(Clone)]
pub struct PushState {
    /// The instance's paths, under which the key and the subscriptions live.
    pub paths: Arc<Paths>,
}
droppen_http::substate!(PushState);

/// The public key browsers subscribe against, minting the keypair on first ask.
#[api(
    id = "push_vapid_key",
    group = "push",
    summary = "Web Push application server key",
    responses(200 = "The application server key browsers subscribe with"),
    drop_default
)]
pub async fn vapid_key(State(state): State<PushState>) -> Result<Json<VapidKey>, ApiError> {
    let public_key = store::vapid_public(state.paths.as_ref())
        .await
        .map_err(|error| ApiError::internal(format!("failed to read the push key: {error}")))?;
    Ok(Json(VapidKey { public_key }))
}

/// Register a browser for notifications, replacing any earlier one on the same endpoint.
#[api(
    id = "push_subscribe",
    group = "push",
    summary = "Register a push subscription",
    responses(201 = "The subscription is stored"),
    errors(400 = "Malformed endpoint or keys")
)]
pub async fn subscribe(State(state): State<PushState>, ApiJson(body): ApiJson<SubscribeBody>) -> Result<WithStatus<Json<SendResult>, 201>, ApiError> {
    // Refused here rather than at send time: a malformed row would otherwise sit
    // in the file failing every notification, and the browser that sent it would
    // never find out.
    let candidate = store::Subscription {
        endpoint: body.endpoint.clone(),
        p256dh: body.keys.p256dh.clone(),
        auth: body.keys.auth.clone(),
        created_at: String::new(),
        label: None,
    };
    if !endpoint_is_acceptable(&body.endpoint) {
        return Err(ApiError::bad_request(
            "push endpoint must be an https URL (or a loopback http URL where explicitly allowed)",
        ));
    }
    if !candidate.keys_are_well_formed() {
        return Err(ApiError::bad_request("push subscription keys are malformed"));
    }
    store::upsert(
        state.paths.as_ref(),
        body.endpoint,
        body.keys.p256dh,
        body.keys.auth,
        body.label.0.filter(|label| !label.trim().is_empty()),
    )
    .await
    .map_err(|error| ApiError::internal(format!("failed to store the subscription: {error}")))?;
    Ok(WithStatus::new(Json(SendResult { accepted: true })))
}

/// Forget a subscription. Idempotent: unsubscribing twice is not an error.
#[api(
    id = "push_unsubscribe",
    group = "push",
    summary = "Remove a push subscription",
    responses(200 = "The subscription is forgotten"),
    drop_default
)]
pub async fn unsubscribe(State(state): State<PushState>, ApiJson(body): ApiJson<UnsubscribeBody>) -> Result<Json<SendResult>, ApiError> {
    store::remove(state.paths.as_ref(), &body.endpoint)
        .await
        .map_err(|error| ApiError::internal(format!("failed to remove the subscription: {error}")))?;
    Ok(Json(SendResult { accepted: true }))
}

impl PushState {
    /// Register this subsystem's routes.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        PushState: FromRef<S>,
    {
        router
            .get("/api/push/vapid", vapid_key)
            .post("/api/push/subscriptions", subscribe)
            .delete("/api/push/subscriptions", unsubscribe)
    }
}
