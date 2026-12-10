//! `/api/plugins/*`: installation, the plugin switches and the document
//! store, over HTTP.
//!
//! Registered once and generic — nothing here names a plugin — so the OpenAPI
//! document is the same whichever plugins an instance has installed. Every
//! `/api/plugins/{id}/…` call goes through [`super::Plugins::require_enabled`]
//! first, so a plugin that is not on answers `404 plugin_disabled` and never
//! gets a store made for it. The contract is
//! `docs/plugins/storage-protocol.md`.
//!
//! A document name is one path segment: a client sends `events/2026-10` as
//! `events%2F2026-10`, and the router hands the handler the decoded name.
//!
//! # Not to the cloud
//!
//! A request that came over the cloud agent's bridge carries a `cloud:<device>`
//! identity. Every handler here refuses one with `404 plugin_not_found`, so a
//! route the bridge's own allowlist ever lets through by mistake still answers
//! nothing (`docs/plugins/runtime.md` §5). The asset route
//! ([`super::serve`]) does the same.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use gotcha::axum::body::Bytes;
use gotcha::axum::extract::{FromRef, FromRequest, Request};
use gotcha::axum::http::StatusCode;
use gotcha::axum::middleware::{FromFnLayer, Next};
use gotcha::axum::response::{IntoResponse, Response};
use gotcha::oas::{Parameter, RequestBody};
use gotcha::{api, Either, GotchaRouter, Json, ParameterProvider, State, WithStatus};
use serde::de::DeserializeOwned;

use super::install::{InstallError, MAX_TARBALL_BYTES};
use super::store::{StoreError, MAX_REQUEST_BYTES};
use super::wire::{
    PluginBatch, PluginBatchResult, PluginCloudSwitch, PluginCurrentDoc, PluginDoc, PluginDocConflict, PluginDocList, PluginDocQuery,
    PluginFetchHeader, PluginFetchRequest, PluginFetchResponse, PluginInvalidPackage, PluginList, PluginPackage, PluginPutDoc, PluginStatus,
    PluginSwitch, PluginTarballBody, PluginTooLarge,
};
use super::{CloudIdentityExt, DecisionReason, PluginError, Plugins};
use droppen_auth::MaybeIdentity;
use droppen_http::bridge::PluginCaller;
use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath, ApiQuery};
use droppen_plugin_sdk::codes;

/// The plugin list, and where a package is installed.
pub const LIST: &str = "/api/plugins";
const PLUGIN: &str = "/api/plugins/{id}";
const ENABLED: &str = "/api/plugins/{id}/enabled";
const CLOUD: &str = "/api/plugins/{id}/cloud";
const PACKAGE: &str = "/api/plugins/{id}/package";
const FETCH: &str = "/api/plugins/{id}/fetch";
const DOCS: &str = "/api/plugins/{id}/docs";
const DOC: &str = "/api/plugins/{id}/docs/{name}";
const BATCH: &str = "/api/plugins/{id}/batch";

/// Maximum request body size for `POST /api/plugins/{id}/fetch` (covers a
/// base64-encoded 32 MiB payload plus JSON envelope).
const MAX_FETCH_JSON_BYTES: usize = 48 * 1024 * 1024;
/// Maximum decoded request or response body size for `POST /api/plugins/{id}/fetch`.
const MAX_FETCH_BODY_BYTES: usize = 32 * 1024 * 1024;
/// Default outbound fetch timeout (ms).
const DEFAULT_FETCH_TIMEOUT_MS: u64 = 30_000;
/// Maximum outbound fetch timeout (ms).
const MAX_FETCH_TIMEOUT_MS: u64 = 120_000;

/// Request headers stripped before forwarding an outbound plugin fetch.
const STRIPPED_FETCH_REQUEST_HEADERS: &[&str] = &[
    "host",
    "connection",
    "content-length",
    "transfer-encoding",
    "keep-alive",
    "upgrade",
    "proxy-connection",
    "proxy-authenticate",
    "te",
    "trailer",
    "x-rh-agent",
    "x-rh-agent-device",
    "x-rh-plugin",
];

/// Response headers stripped from an outbound plugin fetch.
const STRIPPED_FETCH_RESPONSE_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "transfer-encoding",
    "upgrade",
    "proxy-authenticate",
    "proxy-connection",
    "content-length",
];

fn coded(status: StatusCode, code: &str, message: impl Into<String>) -> ApiError {
    ApiError::coded(status, code, &message.into())
}

impl From<PluginError> for ApiError {
    fn from(error: PluginError) -> Self {
        let message = error.to_string();
        match error {
            PluginError::NotFound(_) => coded(StatusCode::NOT_FOUND, codes::PLUGIN_NOT_FOUND, message),
            PluginError::Disabled { .. } => coded(StatusCode::NOT_FOUND, codes::PLUGIN_DISABLED, message),
            PluginError::Forced(_) => coded(StatusCode::CONFLICT, codes::FORCED_BY_CONFIG, message),
            PluginError::Store(store) => store.into(),
            PluginError::Install(InstallError::NotFound(_)) => coded(StatusCode::NOT_FOUND, codes::PLUGIN_NOT_FOUND, message),
            PluginError::Install(InstallError::TooLarge { message, limit }) => too_large(message, limit),
            PluginError::Install(InstallError::Refused(_)) => coded(StatusCode::BAD_REQUEST, codes::INVALID_PACKAGE, message),
            PluginError::Install(InstallError::Failed(detail)) => {
                // The detail names this instance's directories; the log is
                // where an operator can see it, the body is not.
                tracing::error!(%detail, "a plugin install failed");
                coded(StatusCode::INTERNAL_SERVER_ERROR, "failed", "the install failed; the server log says why")
            }
        }
    }
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        let message = error.to_string();
        match error {
            StoreError::Invalid(_) => coded(StatusCode::BAD_REQUEST, codes::INVALID, message),
            StoreError::DocNotFound(_) => coded(StatusCode::NOT_FOUND, codes::DOC_NOT_FOUND, message),
            StoreError::Conflict { doc, current } => ApiError::with_body(
                StatusCode::CONFLICT,
                serde_json::to_value(PluginDocConflict {
                    error: codes::CONFLICT.to_string(),
                    message,
                    doc,
                    current: current.map(PluginCurrentDoc::from).into(),
                })
                .unwrap_or_default(),
            ),
            StoreError::TooLarge { message, limit } => too_large(message, limit),
            StoreError::NotEmpty(_) => coded(StatusCode::CONFLICT, "not_empty", message),
            StoreError::Rejected(_) | StoreError::Failed(_) => {
                tracing::error!(%message, "a plugin store call failed");
                coded(StatusCode::INTERNAL_SERVER_ERROR, "failed", message)
            }
        }
    }
}

fn too_large(message: String, limit: u64) -> ApiError {
    ApiError::with_body(
        StatusCode::PAYLOAD_TOO_LARGE,
        serde_json::to_value(PluginTooLarge {
            error: codes::TOO_LARGE.to_string(),
            message,
            limit,
        })
        .unwrap_or_default(),
    )
}

/// A JSON body held to [`MAX_REQUEST_BYTES`], whose overflow is the store's own
/// `413 too_large` rather than axum's text, and whose bad JSON is
/// `400 invalid`.
///
/// The limit itself is the route's [`DefaultBodyLimit`](gotcha::axum::extract::DefaultBodyLimit),
/// which [`PluginsState::routes`] raises on these routes only.
pub struct PluginJson<T>(pub T);

impl<T, S> FromRequest<S> for PluginJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = Bytes::from_request(request, state).await.map_err(|rejection| {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                too_large(format!("one request may carry {MAX_REQUEST_BYTES} bytes"), MAX_REQUEST_BYTES)
            } else {
                coded(StatusCode::BAD_REQUEST, codes::INVALID, "failed to read request body")
            }
        })?;
        droppen_http::extract::deserialize_json(&bytes)
            .map(PluginJson)
            .map_err(|error| coded(StatusCode::BAD_REQUEST, codes::INVALID, error.into_message()))
    }
}

impl<T> ParameterProvider for PluginJson<T>
where
    Json<T>: ParameterProvider,
{
    fn generate(url: String) -> Either<Vec<Parameter>, RequestBody> {
        <Json<T> as ParameterProvider>::generate(url)
    }
}

/// The body of `POST /api/plugins`: the package's raw bytes, held to
/// [`MAX_TARBALL_BYTES`], whose overflow is `413 too_large`.
pub struct PluginTarball(pub Bytes);

impl<S> FromRequest<S> for PluginTarball
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        Bytes::from_request(request, state).await.map(PluginTarball).map_err(|rejection| {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                too_large(format!("one install may carry {MAX_TARBALL_BYTES} bytes"), MAX_TARBALL_BYTES as u64)
            } else {
                coded(StatusCode::BAD_REQUEST, codes::INVALID_PACKAGE, rejection.body_text())
            }
        })
    }
}

impl Plugins {
    /// Run a blocking store call off the runtime: a write is an fsync.
    async fn blocking<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&Plugins) -> Result<T, PluginError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let plugins = self.clone();
        tokio::task::spawn_blocking(move || work(&plugins))
            .await
            .map_err(|error| ApiError::internal(error.to_string()))?
            .map_err(ApiError::from)
    }
}

/// What the plugin routes ask of the identity behind a request.
trait PluginCallerExt {
    /// Refuse a request that came over the cloud agent's bridge: a device gets
    /// none of the plugin surface, and the answer is the one an unknown plugin
    /// gets so it learns nothing from the difference.
    fn refuse_cloud(&self) -> Result<(), ApiError>;

    /// The signed-in user behind a request, when there is one.
    fn caller(&self) -> Option<String>;
}

impl PluginCallerExt for MaybeIdentity {
    fn refuse_cloud(&self) -> Result<(), ApiError> {
        if self.is_cloud() {
            return Err(coded(
                StatusCode::NOT_FOUND,
                codes::PLUGIN_NOT_FOUND,
                "no plugin is available to a bridged request",
            ));
        }
        Ok(())
    }

    fn caller(&self) -> Option<String> {
        self.0.as_ref().map(|identity| identity.username.clone())
    }
}

/// Refusal returned to a cloud caller for any plugin that is not installed,
/// enabled and switched on for droppen.app (`404 plugin_not_found`, identical
/// to an unknown plugin id).
fn cloud_not_found() -> ApiError {
    coded(
        StatusCode::NOT_FOUND,
        codes::PLUGIN_NOT_FOUND,
        "no plugin is available to a bridged request",
    )
}

/// Extract the plugin id segment from `/api/plugins/<id>/…`, if present.
fn plugin_id_in_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/api/plugins/")?;
    let id = rest.split('/').next()?;
    (!id.is_empty()).then_some(id)
}

/// Boxed future type for [`cloud_plugin_layer`].
type CloudPluginFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send>>;
/// Function pointer type for [`cloud_plugin_layer`].
type CloudPluginFn = fn(State<Arc<Plugins>>, Request, Next) -> CloudPluginFuture;

/// Router-wide middleware mounted right inside `droppen_auth::layer`
/// (`docs/plugins/cloud.md` §4 & §6):
///
/// 1. Any bridged request marked with [`PluginCaller`] (`X-Rh-Plugin: <id>`)
///    is refused with `404 plugin_not_found` unless `<id>` is installed,
///    enabled and switched on for droppen.app — regardless of which `/api/…`
///    route it targets, so switching `cloud` off stops an already-open frame
///    immediately.
/// 2. If a request marked with `PluginCaller(caller)` targets
///    `/api/plugins/<target>/…`, `caller` must equal `target` (a plugin frame
///    cannot reach another plugin's documents, package or fetch proxy).
/// 3. Any bridged (`cloud:`) request targeting `/api/plugins/<id>/…` is
///    checked before body extraction: `cloud:agent-sync` is always refused,
///    and any plugin that is not installed, enabled and `cloud` gets
///    `404 plugin_not_found` before a JSON extractor can answer `400`.
pub fn cloud_plugin_layer(plugins: Arc<Plugins>) -> FromFnLayer<CloudPluginFn, Arc<Plugins>, (State<Arc<Plugins>>, Request)> {
    fn boxed(State(plugins): State<Arc<Plugins>>, request: Request, next: Next) -> CloudPluginFuture {
        Box::pin(enforce_cloud_plugin(plugins, request, next))
    }
    gotcha::axum::middleware::from_fn_with_state(plugins, boxed as CloudPluginFn)
}

async fn enforce_cloud_plugin(plugins: Arc<Plugins>, request: Request, next: Next) -> Response {
    let identity = request.extensions().get::<droppen_http::identity::AuthIdentity>();
    let is_cloud = identity.is_some_and(|id| id.username.starts_with("cloud:"));
    let is_agent_sync = identity.is_some_and(|id| id.username == "cloud:agent-sync");
    let path = request.uri().path();
    let target_plugin = plugin_id_in_path(path);

    if let Some(caller) = request.extensions().get::<PluginCaller>().cloned() {
        if is_agent_sync || !droppen_plugin_sdk::valid_id(&caller.0) {
            return cloud_not_found().into_response();
        }
        if let Some(target) = target_plugin {
            if target != caller.0 {
                return cloud_not_found().into_response();
            }
        }
        if !plugins.is_cloud_enabled_async(caller.0).await {
            return cloud_not_found().into_response();
        }
    } else if is_cloud {
        if let Some(target) = target_plugin {
            if is_agent_sync || !droppen_plugin_sdk::valid_id(target) {
                return cloud_not_found().into_response();
            }
            if !plugins.is_cloud_enabled_async(target.to_string()).await {
                return cloud_not_found().into_response();
            }
        }
    }

    next.run(request).await
}

/// Check that a cloud caller (if any) is allowed to act on plugin `id`.
async fn check_cloud_access(
    plugins: &Arc<Plugins>,
    who: &MaybeIdentity,
    caller: Option<&PluginCaller>,
    id: &str,
) -> Result<(), ApiError> {
    if who.is_agent_sync() {
        return Err(cloud_not_found());
    }
    if let Some(caller) = caller {
        if caller.0 != id {
            return Err(cloud_not_found());
        }
    }
    if who.is_cloud() && !plugins.is_cloud_enabled_async(id.to_string()).await {
        return Err(cloud_not_found());
    }
    Ok(())
}

/// Refuse any bridged (`cloud:`) request on local-only plugin management and
/// asset routes before extractors run.
async fn refuse_cloud_requests(request: Request, next: Next) -> Response {
    if request
        .extensions()
        .get::<droppen_http::identity::AuthIdentity>()
        .is_some_and(|identity| identity.username.starts_with("cloud:"))
    {
        return cloud_not_found().into_response();
    }
    next.run(request).await
}

/// What the plugin routes use of the server's state: the plugin host, and
/// nothing else.
#[derive(Clone)]
pub struct PluginsState {
    /// The plugins installed in this instance, their switches and document
    /// stores.
    pub plugins: Arc<Plugins>,
}
droppen_http::substate!(PluginsState);

/// Every plugin installed in this instance, as this caller sees it:
/// local callers see all installed plugins with their entry URLs; bridged
/// (`cloud:`) callers see only plugins enabled and switched on for droppen.app
/// with `entry: null`; `cloud:agent-sync` sees an empty list.
#[api(
    id = "list_plugins",
    group = "plugins",
    summary = "List plugins",
    responses(200 = "Every plugin visible to this caller"),
    drop_default
)]
pub async fn list_plugins(State(state): State<PluginsState>, #[api(skip)] who: MaybeIdentity) -> Result<Json<PluginList>, ApiError> {
    if who.is_agent_sync() {
        return Ok(Json(PluginList { plugins: Vec::new() }));
    }
    let list = if who.is_cloud() {
        state.plugins.cloud_status_async().await
    } else {
        state.plugins.status_async().await
    };
    Ok(Json(PluginList {
        plugins: list.into_iter().map(PluginStatus::from).collect(),
    }))
}

/// Install a plugin package: a gzip'd tar whose entries are under `package/`.
///
/// Replaces an installed plugin of the same id, atomically, and switches it
/// on; a refused package leaves the previous install as it was. The bytes are
/// the tarball itself, not multipart: `application/gzip` or
/// `application/octet-stream`.
#[api(
    id = "install_plugin",
    group = "plugins",
    summary = "Install a plugin",
    responses(
        200 = "The plugin as installed and switched on",
        response(status = 400, body = "PluginInvalidPackage", description = "`invalid_package`: the package was refused; `message` says why"),
        response(status = 413, body = "PluginTooLarge", description = "`too_large`: the tarball is over 32 MiB")
    ),
    request_body(
        content_type = "application/octet-stream",
        body = "PluginTarballBody",
        description = "The plugin package: a gzip'd tar whose entries are under `package/` (`application/gzip` is the same bytes)"
    ),
    drop_default
)]
pub async fn install_plugin(
    State(state): State<PluginsState>,
    #[api(skip)] who: MaybeIdentity,
    #[api(skip)] PluginTarball(tarball): PluginTarball,
) -> Result<Json<PluginStatus>, ApiError> {
    who.refuse_cloud()?;
    let by = who.caller();
    state.plugins.blocking( move |plugins| plugins.install(&tarball, by.as_deref()))
        .await
        .map(|status| Json(status.into()))
}

/// Uninstall a plugin. Its documents and its switches stay, for a later
/// install.
#[api(
    id = "uninstall_plugin",
    group = "plugins",
    summary = "Uninstall a plugin",
    responses(204 = "The plugin is uninstalled; its documents and its switches are kept"),
    errors(404 = "`plugin_not_found`: no plugin of that id is installed")
)]
pub async fn uninstall_plugin(
    State(state): State<PluginsState>,
    ApiPath(id): ApiPath<String>,
    #[api(skip)] who: MaybeIdentity,
) -> Result<WithStatus<(), 204>, ApiError> {
    who.refuse_cloud()?;
    state.plugins.blocking( move |plugins| plugins.uninstall(&id)).await?;
    Ok(WithStatus::new(()))
}

/// Turn a plugin on or off for this instance. Any signed-in user may.
#[api(
    id = "set_plugin_enabled",
    group = "plugins",
    summary = "Switch a plugin",
    responses(200 = "The plugin's status after the switch"),
    errors(
        404 = "`plugin_not_found`: no plugin of that id is installed",
        409 = "`forced_by_config`: the configuration pins it; the switch is read-only"
    )
)]
pub async fn set_plugin_enabled(
    State(state): State<PluginsState>,
    ApiPath(id): ApiPath<String>,
    #[api(skip)] who: MaybeIdentity,
    ApiJson(body): ApiJson<PluginSwitch>,
) -> Result<Json<PluginStatus>, ApiError> {
    who.refuse_cloud()?;
    let by = who.caller();
    state.plugins.blocking( move |plugins| {
        plugins.set_enabled(&id, body.enabled, by.as_deref(), DecisionReason::Settings)
    })
    .await
    .map(|status| Json(status.into()))
}

/// Let droppen.app show a plugin for this instance, or stop it. Any
/// signed-in user here may; a bridged (`cloud:`) request never can. The
/// configuration does not pin this switch.
#[api(
    id = "set_plugin_cloud",
    group = "plugins",
    summary = "Show a plugin on droppen.app",
    responses(200 = "The plugin's status after the switch"),
    errors(404 = "`plugin_not_found`: no plugin of that id is installed")
)]
pub async fn set_plugin_cloud(
    State(state): State<PluginsState>,
    ApiPath(id): ApiPath<String>,
    #[api(skip)] who: MaybeIdentity,
    ApiJson(body): ApiJson<PluginCloudSwitch>,
) -> Result<Json<PluginStatus>, ApiError> {
    who.refuse_cloud()?;
    let by = who.caller();
    state.plugins.blocking( move |plugins| {
        plugins.set_cloud(&id, body.cloud, by.as_deref(), DecisionReason::Settings)
    })
    .await
    .map(|status| Json(status.into()))
}

/// Every file of an installed plugin's current build, for a sandboxed cloud
/// frame (`docs/plugins/cloud.md` §3).
#[api(
    id = "get_plugin_package",
    group = "plugins",
    summary = "Download a plugin package bundle",
    responses(
        200 = "The plugin package's files at its current build",
        response(status = 413, body = "PluginTooLarge", description = "`too_large`: the package exceeds the bundle limit")
    ),
    errors(404 = "`plugin_disabled` or `plugin_not_found`")
)]
pub async fn get_plugin_package(
    State(state): State<PluginsState>,
    ApiPath(id): ApiPath<String>,
    #[api(skip)] who: MaybeIdentity,
    #[api(skip)] caller: Option<gotcha::axum::Extension<PluginCaller>>,
) -> Result<Json<PluginPackage>, ApiError> {
    check_cloud_access(&state.plugins, &who, caller.as_ref().map(|c| &c.0), &id).await?;
    let require_cloud = who.is_cloud();
    state
        .plugins
        .blocking(move |plugins| plugins.package_bundle(&id, require_cloud))
        .await
        .map(|bundle| Json(bundle.into()))
}

/// Execute an outbound HTTP request from this machine on behalf of a plugin
/// running in a cloud sandbox frame (`docs/plugins/cloud.md` §4).
#[api(
    id = "plugin_fetch",
    group = "plugins",
    summary = "Proxy an outbound HTTP request for a plugin",
    responses(
        200 = "The remote response's status, headers and base64-encoded body",
        response(status = 413, body = "PluginTooLarge", description = "`too_large`: the request or response body is over 32 MiB")
    ),
    errors(
        400 = "`invalid`: bad URL, scheme, method, header or base64 body",
        404 = "`plugin_disabled` or `plugin_not_found`",
        502 = "`fetch_failed`: the outbound request failed or timed out"
    )
)]
pub async fn plugin_fetch(
    State(state): State<PluginsState>,
    ApiPath(id): ApiPath<String>,
    #[api(skip)] who: MaybeIdentity,
    #[api(skip)] caller: Option<gotcha::axum::Extension<PluginCaller>>,
    ApiJson(body): ApiJson<PluginFetchRequest>,
) -> Result<Json<PluginFetchResponse>, ApiError> {
    check_cloud_access(&state.plugins, &who, caller.as_ref().map(|c| &c.0), &id).await?;
    let require_cloud = who.is_cloud();
    let check_id = id.clone();
    state
        .plugins
        .blocking(move |plugins| {
            if require_cloud {
                plugins.require_cloud_enabled(&check_id).map(|_| ())
            } else {
                plugins.require_enabled(&check_id).map(|_| ())
            }
        })
        .await?;

    let parsed = reqwest::Url::parse(&body.url)
        .map_err(|error| coded(StatusCode::BAD_REQUEST, codes::INVALID, format!("invalid URL: {error}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(coded(
            StatusCode::BAD_REQUEST,
            codes::INVALID,
            "only http:// and https:// URLs are supported",
        ));
    }
    let method_str = body.method.as_deref().unwrap_or("GET");
    let method = reqwest::Method::from_bytes(method_str.as_bytes())
        .map_err(|_| coded(StatusCode::BAD_REQUEST, codes::INVALID, format!("invalid HTTP method {method_str:?}")))?;
    let request_bytes = match body.body_base64.as_deref() {
        Some(encoded) if !encoded.is_empty() => {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|error| coded(StatusCode::BAD_REQUEST, codes::INVALID, format!("invalid base64 body: {error}")))?;
            if decoded.len() > MAX_FETCH_BODY_BYTES {
                return Err(too_large(
                    format!("request body exceeds {MAX_FETCH_BODY_BYTES} bytes"),
                    MAX_FETCH_BODY_BYTES as u64,
                ));
            }
            Some(decoded)
        }
        _ => None,
    };
    let timeout_ms = body
        .timeout_ms
        .unwrap_or(DEFAULT_FETCH_TIMEOUT_MS)
        .clamp(1, MAX_FETCH_TIMEOUT_MS);

    droppen_base::outbound::ensure_tls_provider();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .map_err(|error| coded(StatusCode::BAD_GATEWAY, "fetch_failed", error.to_string()))?;
    let mut req = client.request(method, parsed);
    if let Some(headers) = body.headers {
        for header in headers {
            let lower = header.name.to_ascii_lowercase();
            if STRIPPED_FETCH_REQUEST_HEADERS.contains(&lower.as_str()) {
                continue;
            }
            let name = reqwest::header::HeaderName::from_bytes(header.name.as_bytes()).map_err(|_| {
                coded(
                    StatusCode::BAD_REQUEST,
                    codes::INVALID,
                    format!("invalid header name {:?}", header.name),
                )
            })?;
            let value = reqwest::header::HeaderValue::from_str(&header.value).map_err(|_| {
                coded(
                    StatusCode::BAD_REQUEST,
                    codes::INVALID,
                    format!("invalid header value for {:?}", header.name),
                )
            })?;
            req = req.header(name, value);
        }
    }
    if let Some(bytes) = request_bytes {
        req = req.body(bytes);
    }

    let mut response = req
        .send()
        .await
        .map_err(|error| coded(StatusCode::BAD_GATEWAY, "fetch_failed", error.to_string()))?;
    let status = response.status();
    let final_url = response.url().to_string();
    let resp_headers: Vec<PluginFetchHeader> = response
        .headers()
        .iter()
        .filter(|(name, _)| !STRIPPED_FETCH_RESPONSE_HEADERS.contains(&name.as_str()))
        .filter_map(|(name, value)| {
            Some(PluginFetchHeader {
                name: name.as_str().to_string(),
                value: value.to_str().ok()?.to_string(),
            })
        })
        .collect();

    let mut resp_bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| coded(StatusCode::BAD_GATEWAY, "fetch_failed", error.to_string()))?
    {
        if resp_bytes.len().saturating_add(chunk.len()) > MAX_FETCH_BODY_BYTES {
            return Err(too_large(
                format!("response body exceeds {MAX_FETCH_BODY_BYTES} bytes"),
                MAX_FETCH_BODY_BYTES as u64,
            ));
        }
        resp_bytes.extend_from_slice(&chunk);
    }

    Ok(Json(PluginFetchResponse {
        status: status.as_u16(),
        status_text: status.canonical_reason().unwrap_or("").to_string(),
        url: final_url,
        headers: resp_headers,
        body_base64: base64::engine::general_purpose::STANDARD.encode(&resp_bytes),
    }))
}

/// A plugin's documents, without values, by name.
#[api(
    id = "list_plugin_docs",
    group = "plugins",
    summary = "List a plugin's documents",
    responses(200 = "The plugin's documents under `prefix`, without values, by name"),
    errors(404 = "`plugin_disabled`: installed but not on here (or incompatible); `plugin_not_found`: not installed")
)]
pub async fn list_plugin_docs(
    State(state): State<PluginsState>,
    ApiPath(id): ApiPath<String>,
    ApiQuery(query): ApiQuery<PluginDocQuery>,
    #[api(skip)] who: MaybeIdentity,
    #[api(skip)] caller: Option<gotcha::axum::Extension<PluginCaller>>,
) -> Result<Json<PluginDocList>, ApiError> {
    check_cloud_access(&state.plugins, &who, caller.as_ref().map(|c| &c.0), &id).await?;
    let prefix = query.prefix.unwrap_or_default();
    state.plugins.blocking(move |plugins| plugins.list(&id, &prefix)).await.map(|docs| {
        Json(PluginDocList {
            docs: docs.into_iter().map(Into::into).collect(),
        })
    })
}

/// One document.
#[api(
    id = "get_plugin_doc",
    group = "plugins",
    summary = "Read a plugin document",
    responses(200 = "The document"),
    errors(400 = "`invalid`: not a document name", 404 = "`doc_not_found`, `plugin_disabled` or `plugin_not_found`")
)]
pub async fn get_plugin_doc(
    State(state): State<PluginsState>,
    ApiPath((id, name)): ApiPath<(String, String)>,
    #[api(skip)] who: MaybeIdentity,
    #[api(skip)] caller: Option<gotcha::axum::Extension<PluginCaller>>,
) -> Result<Json<PluginDoc>, ApiError> {
    check_cloud_access(&state.plugins, &who, caller.as_ref().map(|c| &c.0), &id).await?;
    state.plugins.blocking(move |plugins| plugins.get(&id, &name))
        .await
        .map(|doc| Json(doc.into()))
}

/// Write one document by compare-and-set.
#[api(
    id = "put_plugin_doc",
    group = "plugins",
    summary = "Write a plugin document",
    responses(
        200 = "The document as written",
        response(status = 409, body = "PluginDocConflict", description = "`conflict`: the document is not at `expectedRevision`; nothing was written"),
        response(
            status = 413,
            body = "PluginTooLarge",
            description = "`too_large`: the document, the request or the plugin's store is over its limit"
        )
    ),
    errors(
        400 = "`invalid`: not a document name, or not a JSON body",
        404 = "`plugin_disabled`: installed but not on here (or incompatible); `plugin_not_found`: not installed"
    )
)]
pub async fn put_plugin_doc(
    State(state): State<PluginsState>,
    ApiPath((id, name)): ApiPath<(String, String)>,
    #[api(skip)] who: MaybeIdentity,
    #[api(skip)] caller: Option<gotcha::axum::Extension<PluginCaller>>,
    PluginJson(body): PluginJson<PluginPutDoc>,
) -> Result<Json<PluginDoc>, ApiError> {
    check_cloud_access(&state.plugins, &who, caller.as_ref().map(|c| &c.0), &id).await?;
    let by = who.caller();
    state.plugins.blocking(move |plugins| plugins.put(&id, &name, body.into(), by.as_deref()))
        .await
        .map(|doc| Json(doc.into()))
}

/// Write several documents, all or none.
#[api(
    id = "plugin_batch",
    group = "plugins",
    summary = "Write plugin documents together",
    responses(
        200 = "Every document as written, in the order of the writes",
        response(
            status = 409,
            body = "PluginDocConflict",
            description = "`conflict`: the first write whose revision did not hold; nothing was written"
        ),
        response(
            status = 413,
            body = "PluginTooLarge",
            description = "`too_large`: a document, the request or the plugin's store is over its limit"
        )
    ),
    errors(
        400 = "`invalid`: a bad name, a name twice, or not a JSON body",
        404 = "`plugin_disabled`: installed but not on here (or incompatible); `plugin_not_found`: not installed"
    )
)]
pub async fn plugin_batch(
    State(state): State<PluginsState>,
    ApiPath(id): ApiPath<String>,
    #[api(skip)] who: MaybeIdentity,
    #[api(skip)] caller: Option<gotcha::axum::Extension<PluginCaller>>,
    PluginJson(body): PluginJson<PluginBatch>,
) -> Result<Json<PluginBatchResult>, ApiError> {
    check_cloud_access(&state.plugins, &who, caller.as_ref().map(|c| &c.0), &id).await?;
    let by = who.caller();
    let writes = body.writes.into_iter().map(Into::into).collect();
    state.plugins.blocking(move |plugins| plugins.batch(&id, writes, by.as_deref()))
        .await
        .map(|docs| {
            Json(PluginBatchResult {
                docs: docs.into_iter().map(Into::into).collect(),
            })
        })
}

impl PluginsState {
    /// Register the routes.
    ///
    /// Local-only management and asset routes (`POST /api/plugins`,
    /// `DELETE /api/plugins/{id}`, `PUT …/enabled`, `PUT …/cloud`, and
    /// `/plugins/…`) sit behind [`refuse_cloud_requests`] so a bridged device
    /// is turned away before any extractor runs. Cloud-capable routes
    /// (`GET /api/plugins`, `GET …/package`, `POST …/fetch`, docs and batch)
    /// are gated per-plugin by [`cloud_plugin_layer`] and inside each handler.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        PluginsState: FromRef<S>,
    {
        let request_limit = gotcha::axum::extract::DefaultBodyLimit::max(MAX_REQUEST_BYTES as usize);
        let local_only = GotchaRouter::<S>::default()
            .delete(PLUGIN, uninstall_plugin)
            .put(ENABLED, set_plugin_enabled)
            .put(CLOUD, set_plugin_cloud)
            .route(LIST, gotcha::post(install_plugin).layer(gotcha::axum::extract::DefaultBodyLimit::max(MAX_TARBALL_BYTES)))
            .get(super::serve::ASSET_PATH, super::serve::serve_asset)
            .head(super::serve::ASSET_PATH, super::serve::serve_asset)
            .layer(gotcha::axum::middleware::from_fn(refuse_cloud_requests));
        let cloud_capable = GotchaRouter::<S>::default()
            .get(LIST, list_plugins)
            .get(PACKAGE, get_plugin_package)
            .route(
                FETCH,
                gotcha::post(plugin_fetch).layer(gotcha::axum::extract::DefaultBodyLimit::max(MAX_FETCH_JSON_BYTES)),
            )
            .get(DOCS, list_plugin_docs)
            .route(DOC, gotcha::get(get_plugin_doc).layer(request_limit))
            .route(DOC, gotcha::put(put_plugin_doc).layer(request_limit))
            .route(BATCH, gotcha::post(plugin_batch).layer(request_limit));
        router.merge(local_only).merge(cloud_capable)
    }
}

#[cfg(test)]
mod tests {
    /// A coded refusal's body, byte for byte.
    #[test]
    fn a_coded_refusal_is_a_code_and_a_message() {
        let refused = super::coded(StatusCode::NOT_FOUND, "plugin_not_found", "no plugin \"x\"");
        assert_eq!(refused.body().to_string(), r#"{"error":"plugin_not_found","message":"no plugin \"x\""}"#);
    }

    use super::*;
    use gotcha::axum::body::Body;
    use serde_json::json;
    use gotcha::axum::http::Request;
    use tower_service::Service;

    async fn call(router: &mut gotcha::axum::Router, uri: &str) -> (StatusCode, String) {
        let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
        std::future::poll_fn(|cx| <gotcha::axum::Router as Service<Request<Body>>>::poll_ready(router, cx))
            .await
            .unwrap();
        let response = router.call(request).await.unwrap();
        let status = response.status();
        let body = gotcha::axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    /// The selectors the router matches on the request as sent, and decodes
    /// for the handler: `%2F` is one segment going in and a `/` coming out,
    /// which is how a client names `events/2026-10`.
    #[tokio::test]
    async fn a_percent_encoded_name_is_one_segment_and_arrives_decoded() {
        use gotcha::axum::routing::get;
        let echo = |ApiPath((id, name)): ApiPath<(String, String)>| async move { format!("{id}|{name}") };
        let mut router = gotcha::axum::Router::new().route(DOC, get(echo));
        assert_eq!(
            call(&mut router, "/api/plugins/tasks/docs/events%2F2026-10").await,
            (StatusCode::OK, "tasks|events/2026-10".to_string())
        );
        assert_eq!(
            call(&mut router, "/api/plugins/tasks/docs/state").await,
            (StatusCode::OK, "tasks|state".to_string())
        );
        let (status, _) = call(&mut router, "/api/plugins/tasks/docs/events/2026-10").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "an unencoded slash is two segments, and no route");
    }

    #[test]
    fn every_refusal_carries_the_protocol_code() {
        let code = |error: ApiError| (error.status(), error.body()["error"].as_str().unwrap_or_default().to_string());
        assert_eq!(
            code(PluginError::NotFound("x".into()).into()),
            (StatusCode::NOT_FOUND, "plugin_not_found".into())
        );
        assert_eq!(
            code(
                PluginError::Disabled {
                    id: "x".into(),
                    reason: None
                }
                .into()
            ),
            (StatusCode::NOT_FOUND, "plugin_disabled".into())
        );
        assert_eq!(
            code(PluginError::Forced("x".into()).into()),
            (StatusCode::CONFLICT, "forced_by_config".into())
        );
        assert_eq!(
            code(StoreError::DocNotFound("state".into()).into()),
            (StatusCode::NOT_FOUND, "doc_not_found".into())
        );
        assert_eq!(
            code(StoreError::Invalid("bad".into()).into()),
            (StatusCode::BAD_REQUEST, "invalid".into())
        );
        assert_eq!(
            code(PluginError::Install(InstallError::Refused("no droppen".into())).into()),
            (StatusCode::BAD_REQUEST, "invalid_package".into())
        );
        assert_eq!(
            code(PluginError::Install(InstallError::NotFound("tasks".into())).into()),
            (StatusCode::NOT_FOUND, "plugin_not_found".into())
        );
        let large: ApiError = PluginError::Install(InstallError::TooLarge {
            message: "too big".into(),
            limit: 7,
        })
        .into();
        assert_eq!(large.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(large.body()["limit"], json!(7));
        let conflict: ApiError = StoreError::Conflict {
            doc: "state".into(),
            current: None,
        }
        .into();
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        assert_eq!(conflict.body()["doc"], json!("state"));
        assert_eq!(conflict.body()["current"], json!(null), "null, present, when the document does not exist");
        let large: ApiError = StoreError::TooLarge {
            message: "big".into(),
            limit: 7,
        }
        .into();
        assert_eq!(large.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(large.body(), &json!({"error": "too_large", "message": "big", "limit": 7}));
    }

    /// A failed install's `500` names no instance directory: the detail goes
    /// to the log, where an operator can see it.
    #[test]
    fn a_failed_install_does_not_put_instance_paths_in_its_body() {
        let error: ApiError = PluginError::Install(InstallError::Failed(
            "/home/someone/.local/share/remote-hand/instances/t/plugin-packages/.tmp-1: disk full".into(),
        ))
        .into();
        assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(error.body()["error"], json!("failed"));
        let message = error.body()["message"].as_str().unwrap_or_default();
        assert!(!message.contains('/'), "{message:?}");
        assert!(!message.contains(".local"), "{message:?}");
    }

    #[tokio::test]
    async fn an_oversized_body_is_the_stores_413_and_bad_json_is_invalid() {
        let accept = |PluginJson(body): PluginJson<PluginPutDoc>| async move { body.value.to_string() };
        let mut router = gotcha::axum::Router::new()
            .route("/put", gotcha::axum::routing::put(accept))
            .layer(gotcha::axum::extract::DefaultBodyLimit::max(64));
        let mut send = |body: String| {
            let request = Request::builder()
                .method("PUT")
                .uri("/put")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap();
            let fut = router.call(request);
            async move {
                let response = fut.await.unwrap();
                let status = response.status();
                let body = gotcha::axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
                (status, serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default())
            }
        };
        let (status, body) = send(r#"{"expectedRevision":null,"value":1}"#.into()).await;
        assert_eq!((status, body), (StatusCode::OK, json!(1)), "the handler echoed the value back");
        let (status, body) = send(format!(r#"{{"expectedRevision":null,"value":"{}"}}"#, "x".repeat(100))).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(body["error"], json!("too_large"));
        assert_eq!(body["limit"], json!(MAX_REQUEST_BYTES));
        let (status, body) = send("{".into()).await;
        assert_eq!((status, body["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid")));
    }

    #[tokio::test]
    async fn plugin_json_redacts_secrets_from_400_errors() {
        const SECRET: &str = "sk-secret-sentinel-998877";
        const ALPHA_SECRET: &str = "ghp_secret_sentinel_998877";

        #[derive(Debug, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct StrictDoc {
            count: u32,
            #[serde(default)]
            headers: std::collections::HashMap<String, u32>,
        }

        let put_doc = |PluginJson(body): PluginJson<PluginPutDoc>| async move { body.value.to_string() };
        let put_strict = |PluginJson(doc): PluginJson<StrictDoc>| async move { format!("{}:{}", doc.count, doc.headers.len()) };
        let mut router = gotcha::axum::Router::new()
            .route("/put", gotcha::axum::routing::put(put_doc))
            .route("/strict", gotcha::axum::routing::put(put_strict));

        let mut send = |uri: &'static str, payload: String| {
            let request = Request::builder()
                .method("PUT")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(payload))
                .unwrap();
            let fut = router.call(request);
            async move {
                let response = fut.await.unwrap();
                let status = response.status();
                let raw = gotcha::axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
                let text = String::from_utf8(raw.to_vec()).unwrap();
                let parsed = serde_json::from_str::<serde_json::Value>(&text).unwrap_or_default();
                (status, text, parsed)
            }
        };

        let (status, raw, body) = send("/put", format!(r#"{{"expectedRevision":"{SECRET}","value":1}}"#)).await;
        assert_eq!((status, body["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid")));
        assert_eq!(body["message"], json!("expectedRevision: invalid type"));
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let (status, raw, body) = send("/strict", format!(r#"{{"{ALPHA_SECRET}":1}}"#)).await;
        assert_eq!((status, body["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid")));
        assert_eq!(body["message"], json!("invalid JSON body: unknown field"));
        assert!(!raw.contains(ALPHA_SECRET), "leaked alpha secret: {raw}");

        let (status, raw, body) = send("/strict", format!(r#"{{"count":1,"headers":{{"{SECRET}":"bad"}}}}"#)).await;
        assert_eq!((status, body["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid")));
        assert_eq!(body["message"], json!("headers.<key>: invalid type"));
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");

        let pat_secret = ["ghp", "_", "0123456789abcdef0123456789abcdef0123"].concat();
        let (status, raw, body) = send("/strict", format!(r#"{{"count":1,"headers":{{"{pat_secret}":"bad"}}}}"#)).await;
        assert_eq!((status, body["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid")));
        assert_eq!(body["message"], json!("headers.<key>: invalid type"));
        assert!(!raw.contains(&pat_secret), "leaked pat secret: {raw}");

        let (status, raw, body) = send("/put", format!(r#"{{"expectedRevision":null,"value":1}} {SECRET}"#)).await;
        assert_eq!((status, body["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid")));
        assert!(
            body["message"].as_str().unwrap_or_default().starts_with("invalid JSON syntax (at line "),
            "unexpected message: {body}"
        );
        assert!(!raw.contains(SECRET), "leaked secret: {raw}");
    }

    /// The handler-level check is the second lock on the same door: the
    /// server's router test (`api::plugins_routes`) holds the first, the
    /// layer that refuses a bridged request before its body is read.
    #[test]
    fn a_cloud_identity_is_refused_by_the_handler_check() {
        let cloud = MaybeIdentity(Some(droppen_http::identity::AuthIdentity {
            username: "cloud:device-1".into(),
            token_sha256: None,
        }));
        let refused = cloud.refuse_cloud().expect_err("a bridged identity is refused");
        assert_eq!((refused.status(), refused.body()["error"].clone()), (StatusCode::NOT_FOUND, json!("plugin_not_found")));
        assert!(MaybeIdentity(None).refuse_cloud().is_ok());
    }

    /// The layer itself, in the crate: a bridged request is refused before
    /// its body is parsed (a malformed body still gets `404 plugin_not_found`,
    /// not `400`), and a local one goes on to the handler. That it is on every
    /// plugin route is the server's router test (`api::plugins_routes`).
    #[tokio::test]
    async fn the_refusal_layer_answers_a_bridged_request_before_its_body_is_parsed() {
        let accept = |PluginJson(body): PluginJson<PluginPutDoc>| async move { body.value.to_string() };
        let mut router = gotcha::axum::Router::new()
            .route("/put", gotcha::axum::routing::put(accept))
            .layer(gotcha::axum::middleware::from_fn(refuse_cloud_requests));
        let mut send = |username: Option<&str>, body: &'static str| {
            let mut request = Request::builder()
                .method("PUT")
                .uri("/put")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap();
            if let Some(username) = username {
                request.extensions_mut().insert(droppen_http::identity::AuthIdentity {
                    username: username.into(),
                    token_sha256: None,
                });
            }
            let fut = router.call(request);
            async move {
                let response = fut.await.unwrap();
                let status = response.status();
                let body = gotcha::axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
                (status, serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default())
            }
        };
        let (status, body) = send(Some("cloud:device-1"), "{").await;
        assert_eq!((status, body["error"].clone()), (StatusCode::NOT_FOUND, json!("plugin_not_found")));
        let (status, body) = send(Some("cloud:device-1"), r#"{"expectedRevision":null,"value":1}"#).await;
        assert_eq!((status, body["error"].clone()), (StatusCode::NOT_FOUND, json!("plugin_not_found")));
        let (status, body) = send(Some("ada"), "{").await;
        assert_eq!((status, body["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid")), "a local caller reaches the extractor");
        let (status, body) = send(None, r#"{"expectedRevision":null,"value":1}"#).await;
        assert_eq!((status, body), (StatusCode::OK, json!(1)), "and the handler");
    }
}
