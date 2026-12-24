//! HTTP authentication middleware and request identity extractors.
//!
//! [`layer`] and [`guard`] enforce per-request authentication, exemptions,
//! scoped ticket and loopback capability checks, and response security headers;
//! [`Identity`] and [`MaybeIdentity`] extract the resolved identity for route
//! handlers, and [`signed_out_frame`] builds the 4401 close frame for ended
//! logins.

use std::sync::Arc;

use gotcha::axum::extract::{FromRequestParts, Request, State};
use gotcha::axum::http::request::Parts;
use gotcha::axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use gotcha::axum::middleware::{FromFnLayer, Next};
use gotcha::axum::response::{IntoResponse, Response};

use droppen_http::error::ApiError;
use droppen_http::identity::AuthIdentity;

use super::tickets::TicketScope;
use super::{routes, setup, Auth};

/// The paths the server's documentation is on: gotcha's `/openapi.json` and
/// `/scalar`, and `/redoc`, which `app.rs` answers with a redirect to
/// `/scalar`. They sit outside `/api/`, which is what would otherwise sweep
/// them into the static-asset exemption — and they are the last thing that
/// should be readable by someone who cannot call the API they describe.
const DOC_PATHS: [&str; 3] = ["/openapi.json", "/redoc", "/scalar"];

/// The close frame a socket ends with when its login has.
pub fn signed_out_frame() -> gotcha::axum::extract::ws::CloseFrame {
    gotcha::axum::extract::ws::CloseFrame {
        code: 4401,
        reason: "signed out".into(),
    }
}

/// The credentials this guard reads out of a request's headers.
pub(super) trait RequestCredentialsExt {
    /// The identity a request bridged by the cloud agent speaks for: only with
    /// `expected` (this boot's credential) and only from a loopback peer.
    fn bridged_identity(&self, expected: &str, peer: Option<std::net::SocketAddr>) -> Option<AuthIdentity>;

    /// Whether this is really a websocket handshake and not a plain `GET` of
    /// the same path. Without the check, a `?ticket=` would be spendable on any
    /// request to a `/ws` path.
    fn is_websocket_upgrade(&self) -> bool;

    /// The token out of `Authorization: Bearer <token>`.
    ///
    /// A long-lived token is only ever accepted in this header. It is
    /// deliberately not read from a query parameter or a cookie: the first ends
    /// up in proxy logs and browser history, and the second would make every
    /// route forgeable cross-site unless a second anti-CSRF mechanism were
    /// added to carry the weight the `Authorization` header carries for free.
    fn bearer(&self) -> Option<String>;
}

impl RequestCredentialsExt for HeaderMap {
    fn bridged_identity(&self, expected: &str, peer: Option<std::net::SocketAddr>) -> Option<AuthIdentity> {
        let offered = self.get(droppen_http::bridge::CREDENTIAL_HEADER)?.as_bytes();
        if !peer.is_some_and(|p| p.ip().is_loopback()) {
            return None;
        }
        if !bool::from(subtle::ConstantTimeEq::ct_eq(offered, expected.as_bytes())) {
            return None;
        }
        let device = self.get(droppen_http::bridge::DEVICE_HEADER)?.to_str().ok()?;
        let valid = !device.is_empty() && device.len() <= 64 && device.bytes().all(|b| b.is_ascii_graphic());
        valid.then(|| AuthIdentity {
            username: format!("cloud:{device}"),
            token_sha256: None,
        })
    }

    fn is_websocket_upgrade(&self) -> bool {
        self.get(header::UPGRADE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
    }

    fn bearer(&self) -> Option<String> {
        droppen_http::bearer(self).map(str::to_owned)
    }
}

/// The already-boxed future [`layer`] hands to axum.
type GuardFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Response> + Send>>;
/// A plain function pointer, so the layer's type can be written down.
type GuardFn = fn(State<Arc<Auth>>, Request, Next) -> GuardFuture;

/// [`guard`] as a router layer.
///
/// The explicit return type is [`droppen_http::origin::layer`]'s trick and exists for
/// the same reason: `from_fn_with_state` leaves its extractor-tuple parameter to
/// be inferred from the `Service` bound at the call site, which rustc will not do
/// backwards through the impl (`axum-0.8.9/src/middleware/from_fn.rs:259`).
pub fn layer(auth: Arc<Auth>) -> FromFnLayer<GuardFn, Arc<Auth>, (State<Arc<Auth>>, Request)> {
    fn boxed(State(auth): State<Arc<Auth>>, request: Request, next: Next) -> GuardFuture {
        Box::pin(guard(auth, request, next))
    }
    gotcha::axum::middleware::from_fn_with_state(auth, boxed as GuardFn)
}

/// Refuse anything that has not proved who it is, and say so the same way every
/// time.
pub async fn guard(auth: Arc<Auth>, mut request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();

    // A preflight carries no credentials — the browser strips them by
    // specification — so answering it with a `401` would break every
    // cross-origin request before the real one was ever sent. It goes straight
    // through to `droppen_http::origin`, which answers it without routing.
    if method == Method::OPTIONS {
        return next.run(request).await.with_guard_headers(&path);
    }

    // The cloud agent's bridge: honoured only from loopback with this boot's
    // credential, and stripped either way so no handler ever sees it.
    let peer = request
        .extensions()
        .get::<gotcha::axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0);
    let bridged = auth.bridged(request.headers(), peer);
    let plugin_caller = bridged.as_ref().and_then(|_| {
        let value = request.headers().get(droppen_http::bridge::PLUGIN_HEADER)?.to_str().ok()?;
        let valid = !value.is_empty() && value.len() <= 64 && value.bytes().all(|b| b.is_ascii_graphic());
        valid.then(|| droppen_http::bridge::PluginCaller(value.to_string()))
    });
    request.headers_mut().remove(droppen_http::bridge::CREDENTIAL_HEADER);
    request.headers_mut().remove(droppen_http::bridge::DEVICE_HEADER);
    request.headers_mut().remove(droppen_http::bridge::PLUGIN_HEADER);

    let is_exempt = exempt(&method, &path);
    // Resolved wherever it could matter, which is two overlapping sets. Every
    // `/api/` path, exempt or not: `GET /api/auth/status` is exempt and still has
    // to be able to say who you are. And everything *not* exempt, `/api/` or
    // otherwise: `/openapi.json`, `/redoc` and `/scalar` sit outside `/api/` and
    // are guarded, so a token has to be able to open them.
    //
    // What is left out is the case that matters for cost: an exempt static
    // asset, which is most requests a browser makes and now touches neither the
    // session store nor the account file.
    let is_bridged = bridged.is_some();
    let mut identity = if is_bridged {
        bridged
    } else if path.starts_with("/api/") || !is_exempt {
        auth.identify(request.headers()).await
    } else {
        None
    };

    // A ticket is only ever looked at on the two surfaces that cannot carry a
    // header, and only for the scope that surface belongs to. Everywhere else a
    // `?ticket=` in the URL is ignored, which is what keeps it from becoming a
    // general-purpose credential in a query string.
    if identity.is_none() {
        if let Some((ticket, scope)) = ticket_offered(&method, &path, request.uri(), request.headers()) {
            if let Some(redeemed) = auth.tickets.redeem(&ticket, scope) {
                // A ticket is worth no more than the login that minted it: that
                // session still live, and its account still valid. The session
                // goes with the identity, so a long-lived socket opened with it
                // ends with that login (the local gateway, the feeds).
                let live = auth.sessions.alive(&redeemed.session).is_some_and(|owner| owner == redeemed.username);
                if live && auth.still_valid(&redeemed.username).await {
                    identity = Some(AuthIdentity {
                        username: redeemed.username,
                        token_sha256: Some(redeemed.session),
                    });
                }
            }
        }
    }

    // The third credential, and only ever on its own route. Asked after the two
    // above so a logged-in browser calling the same path is simply itself, and
    // gated on the path so no other request pays for the file read.
    let caller = if auth.capabilities.notify.matches(&method, &path) {
        auth.notify_caller(request.headers()).await
    } else {
        None
    };

    // The local agent-bus capability: accepted only on `/api/agents/*` from a
    // direct loopback peer (never over a cloud-bridged channel).
    let agents_caller = if !is_bridged {
        auth.agents_caller(&method, &path, request.headers(), peer).await
    } else {
        None
    };

    // The loopback MCP proxy capability (`rhm1`): accepted only on
    // `/api/mcp-proxy/{id}` from a direct loopback peer (never over the cloud
    // bridge), and never interchangeable with `AuthIdentity`, `NotifyGrant`, or
    // `AgentsGrant`. Nothing else opens the proxy, so a direct request to it
    // without a valid token is refused here, whatever the auth mode, with a
    // code saying whether the token is invalid or expired.
    let mcp_proxy_caller = if is_bridged {
        None
    } else {
        match auth.mcp_proxy_caller(&method, &path, request.headers(), peer).await {
            Some(Ok(grant)) => Some(grant),
            Some(Err(refusal)) => {
                return ApiError::hinted(
                    StatusCode::UNAUTHORIZED,
                    refusal.code(),
                    "the MCP proxy needs a valid, unexpired rhm1 token for this session",
                )
                .into_response()
                .with_guard_headers(&path);
            }
            None => None,
        }
    };

    // Extra MCP server configuration (`/api/mcp-servers*`) may configure local
    // stdio commands and holds upstream credentials: scoped session/agent
    // capability tokens (`rhn1`, `rha1`, `rhm1`) are explicitly refused with
    // `403` rather than accepted (even when `auth.enabled = false`) or treated
    // as anonymous.
    if is_mcp_servers_path(&path) && identity.is_none() && !is_bridged {
        let scoped = auth.notify_caller(request.headers()).await.is_some()
            || auth.capabilities.agents.verify(&auth.paths, &auth.instance, request.headers()).await.is_some()
            || auth.capabilities.mcp_proxy.verify(&auth.paths, &auth.instance, request.headers()).await.is_ok()
            || (auth.is_off() && request.headers().bearer().is_some_and(|token| is_scoped_capability_token(&token)));
        if scoped {
            return ApiError::hinted(
                StatusCode::FORBIDDEN,
                "primary_credential_required",
                "MCP server configuration requires a primary user credential, not a session or agent token",
            )
            .into_response()
            .with_guard_headers(&path);
        }
    }

    if let Some(found) = identity.clone() {
        request.extensions_mut().insert(found);
    }
    if let Some(found) = plugin_caller {
        request.extensions_mut().insert(found);
    }
    if let Some(found) = caller.clone() {
        request.extensions_mut().insert(found);
    }
    if let Some(found) = agents_caller.clone() {
        request.extensions_mut().insert(found);
    }
    if let Some(found) = mcp_proxy_caller.clone() {
        request.extensions_mut().insert(found);
    }

    // Nobody is let through for where they connect from: an identity, the
    // notify, agent-bus, or MCP-proxy capability on its own routes, the exempt
    // surface — or nothing at all asked, with authentication switched off.
    // Everyone else is refused without a word about why; the status route is
    // where a client learns it.
    if identity.is_some() || caller.is_some() || agents_caller.is_some() || mcp_proxy_caller.is_some() || is_exempt || auth.is_off() {
        return next.run(request).await.with_guard_headers(&path);
    }
    ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized").into_response().with_guard_headers(&path)
}

/// The guard's answer headers, on the response they are for.
trait ResponseExt {
    /// `Referrer-Policy: no-referrer`, on everything this server serves.
    ///
    /// Session tokens live in the page's own storage rather than in URLs, so
    /// this is belt and braces — but the page also renders arbitrary text from
    /// transcripts, and a `Referer` header is how a link a model wrote tells a
    /// third party which host and path the person clicked it from.
    ///
    /// And no framing by another site, on everything but an embedded app —
    /// whose proxy (`apps::embed`) answers for itself, since the page
    /// frames it: a page somebody else serves must not be able to lay this
    /// one, signed in, under a transparent frame and have its clicks land here.
    fn with_guard_headers(self, path: &str) -> Response;
}

impl ResponseExt for Response {
    fn with_guard_headers(mut self, path: &str) -> Response {
        let headers = self.headers_mut();
        headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
        if !is_embed(path) {
            headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
            if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
                headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("frame-ancestors 'self'"));
            }
        }
        self
    }
}

/// `POST` here hands back droppen.app's answer from the browser; it is the
/// one route of `cloud` the login guard lets through without a login
/// (`exempt`): the reply is its own credential.
pub const RETURN_ROUTE: &str = "/api/cloud/link/return";

/// Paths that answer without a token.
pub(super) fn exempt(method: &Method, path: &str) -> bool {
    if method == Method::POST && [routes::LOGIN_PATH, setup::SETUP_PATH, routes::LOCAL_OPEN_PATH].contains(&path) {
        return true;
    }
    if method == Method::GET && path == routes::STATUS_PATH {
        return true;
    }
    if method == Method::POST && path == RETURN_ROUTE {
        return true;
    }
    if is_embed(path) {
        return true;
    }
    // The SPA and its assets. An unauthenticated browser must be able to load
    // the shell, or there is nowhere to type a password. `index.html` and the
    // hashed bundles say nothing about the machine they are served from; the
    // three documentation paths do, so they are carved back out.
    (method == Method::GET || method == Method::HEAD) && !path.starts_with("/api/") && !DOC_PATHS.contains(&path)
}

/// Whether `path` targets the instance MCP server configuration surface.
fn is_mcp_servers_path(path: &str) -> bool {
    path == "/api/mcp-servers" || path.starts_with("/api/mcp-servers/")
}

/// Whether `token` carries one of Droppen's per-session / agent capability
/// token prefixes (`rhn1.`, `rha1.`, `rhm1.`).
pub fn is_scoped_capability_token(token: &str) -> bool {
    token.starts_with("rhn1.") || token.starts_with("rha1.") || token.starts_with("rhm1.")
}

/// The `/embed/{id}` prefix, matched exactly as
/// `apps::embed` matches it, so the exemption and the proxy cannot
/// disagree about what an embed path is.
pub(super) fn is_embed(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/embed/") else { return false };
    let id = rest.split('/').next().unwrap_or_default();
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The ticket in this request's query string, and the scope it would have to be
/// in — or `None` when this is not a path that takes tickets.
pub(super) fn ticket_offered(method: &Method, path: &str, uri: &Uri, headers: &HeaderMap) -> Option<(String, TicketScope)> {
    let scope = if method == Method::GET && path == "/api/fs/download" {
        TicketScope::Download
    } else if method == Method::GET && is_websocket_path(path) && headers.is_websocket_upgrade() {
        TicketScope::Ws
    } else {
        return None;
    };
    Some((uri.query_param("ticket")?, scope))
}

/// The websocket routes, by path: the three of the app, and the local gateway
/// (`/api/agg/ws`).
///
/// Written out rather than derived, because "ends in `/ws`" is a rule a future
/// route could satisfy by accident, and this list is a security boundary.
pub(super) fn is_websocket_path(path: &str) -> bool {
    path == "/api/events"
        || path == "/api/agg/ws"
        || (path.starts_with("/api/sessions/") && path.ends_with("/ws"))
        || (path.starts_with("/api/terminals/") && path.ends_with("/ws"))
}

/// The ticket query, read from the URI that carries it.
pub(super) trait TicketQueryExt {
    /// One query parameter, undecoded.
    ///
    /// Both tickets are base64url, whose alphabet needs no percent-encoding, so
    /// a decoder would only be a way for an encoded ticket to match a stored
    /// one that is not byte-identical.
    fn query_param(&self, name: &str) -> Option<String>;
}

impl TicketQueryExt for Uri {
    fn query_param(&self, name: &str) -> Option<String> {
        self.query()?
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.to_string())
    }
}


/// The caller, for a route that requires one.
///
/// Reads what [`guard`] put in the extensions. The `401` it rejects with is only
/// reachable on a server where authentication is *off* — with it on, the guard
/// has already refused — which is exactly right: `POST /api/auth/password` has
/// nothing to change the password of when nobody is logged in.
///
/// Annotate the parameter `#[api(skip)]` so gotcha does not ask it for an
/// OpenAPI contribution it has none of (`gotcha_macro-0.4.1/src/route.rs:76`).
#[derive(Debug, Clone)]
pub struct Identity(pub AuthIdentity);

impl<S: Send + Sync> FromRequestParts<S> for Identity {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<AuthIdentity>()
            .cloned()
            .map(Identity)
            .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized"))
    }
}

/// The caller, for a route that answers either way.
#[derive(Debug, Clone)]
pub struct MaybeIdentity(pub Option<AuthIdentity>);

impl<S: Send + Sync> FromRequestParts<S> for MaybeIdentity {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(MaybeIdentity(parts.extensions.get::<AuthIdentity>().cloned()))
    }
}

impl MaybeIdentity {
    /// The login behind a request, for a socket to watch: `(account, digest of
    /// its session)`. `None` for a request no login opened — authentication
    /// off, or a device bridged through Droppen, whose channel the agent ends
    /// itself.
    pub fn login(&self) -> Option<(String, String)> {
        self.0
            .as_ref()
            .and_then(|identity| identity.token_sha256.clone().map(|digest| (identity.username.clone(), digest)))
    }
}
