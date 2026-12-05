//! Stateless loopback capability tokens (`rhm1`) for `/api/mcp-proxy/{id}`.
//!
//! # Token Scope
//!
//! Every `rhm1` token is bound to:
//! * **Capability domain**: prefix `rhm1` + HMAC domain `"droppen-mcp-proxy:v1"`,
//!   distinct from `rh-notify` (`rhn1` / `"rh-notify:v1"`) and `droppen-agents`
//!   (`rha1` / `"droppen-agents:v1"`). Tokens can never verify across capabilities.
//! * **Droppen instance**: hashed into the HMAC input (never taken from the wire)
//!   so a token minted for one instance never verifies on a sibling instance.
//! * **Session**: `(source, session_id)` identifies the calling session.
//! * **Agent**: the ACP agent id the session runs, checked against the server's
//!   `agents` filter on every request (`403 mcp_proxy_agent_not_allowed`), so
//!   narrowing the filter takes effect at once.
//! * **Process**: `nonce` names the process of the session the token was
//!   issued to ([`super::lease`]); once that process ends, the token is
//!   refused (`401 mcp_proxy_token_revoked`), renewed or not.
//! * **Target server**: `server_id` must match the `{id}` path parameter of
//!   `/api/mcp-proxy/{id}` (mismatch returns `403 mcp_proxy_server_mismatch`),
//!   and `generation` must match the server row's: a server deleted and
//!   created again under the same id has a new one.
//! * **Transport surface**: `droppen_auth::guard` only accepts `rhm1` on direct
//!   loopback requests (`!is_bridged && peer.ip().is_loopback()`) targeting
//!   `/api/mcp-proxy/{id}`; `/api/mcp-proxy/{id}` is classified `RouteClass::Never`
//!   in `droppen-agent::bridge::ROUTES`, so cloud-bridged devices cannot reach it.
//!
//! # Expiry (TTL)
//!
//! Each token embeds `iatMs` and `expMs` (Unix milliseconds) inside the
//! MAC-protected payload. Default and maximum TTL is 24 hours
//! ([`DEFAULT_TOKEN_TTL`] / [`MAX_TOKEN_TTL`]), covering long-running sessions
//! while bounding leaked-token lifetime. Verification checks
//! `now_ms < exp_ms`, `exp_ms > iat_ms`, and `exp_ms - iat_ms <= MAX_TOKEN_TTL`.
//!
//! # Renewal
//!
//! A session can outlive one token: a pinned one stays up for days. Its
//! `droppen mcp-bridge` therefore trades its token, while it still verifies,
//! for a new one on `POST /api/mcp-proxy/{id}/token` once three quarters of
//! its lifetime are gone. The new token has exactly the old one's scope and a
//! fresh lifetime. The trade is checked like a proxied request (signature,
//! expiry, generation, agent filter, the server enabled, the process alive),
//! and is refused for a revoked session. What bounds the renewals is the
//! process: once it ends, so do they. An expired token cannot be renewed;
//! the session's process is started anew before its next turn instead.
//!
//! # Refusals
//!
//! The guard answers a bad token with `401` and a stable `error` code
//! ([`McpProxyRefusal`]): `mcp_proxy_token_invalid` or
//! `mcp_proxy_token_expired`. The proxy adds `mcp_proxy_token_revoked` (`401`)
//! for a revoked session or a server row of another generation.
//!
//! # Revocation
//!
//! 1. **Disable or delete server**: `/api/mcp-proxy/{id}` loads the server from
//!    `instance_db` on every request; disabling returns `403`, deleting returns
//!    `404`, and creating the id again gives the row a new `generation`, which
//!    tokens minted before it do not carry (`401`). Nothing about this lives
//!    in memory, so a restart changes none of it.
//! 2. **Session revocation**: [`super::McpServers::revoke_session`] stores a
//!    millisecond watermark in `instance_db`; the session's tokens with
//!    `iat_ms <= watermark` are refused with `401`. A watermark is pruned once
//!    every token it could refuse has expired anyway ([`MAX_TOKEN_TTL`]).
//! 3. **Emergency global revocation**: the signing secret is the notify
//!    channel's (`notify` rows of the machine-wide `config_db`); replacing it
//!    invalidates every outstanding `rhm1` token, and every `rhn1` and `rha1`
//!    token with them. There is no route that rotates it.

use std::time::Duration;

use gotcha::axum::extract::FromRequestParts;
use gotcha::axum::http::request::Parts;
use gotcha::axum::http::{header, HeaderMap, Method, StatusCode};
use serde::{Deserialize, Serialize};

use droppen_base::time::now_ms;
use droppen_http::error::{ApiError, Hinted};
use droppen_http::identity::{McpProxyGrant, McpProxyRefusal};
use droppen_instance::paths::Paths;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::Source;

use super::store::validate_server_id;

/// Domain-separated token prefix for loopback MCP proxy capabilities.
pub const TOKEN_PREFIX: &str = "rhm1";
/// HMAC domain separator, distinct from `rh-notify:v1` and `droppen-agents:v1`.
const TOKEN_DOMAIN: &str = "droppen-mcp-proxy:v1";
/// Loopback proxy route template.
pub const MCP_PROXY_PATH: &str = "/api/mcp-proxy/{id}";
/// Loopback proxy path prefix matched by the auth guard.
const MCP_PROXY_PREFIX: &str = "/api/mcp-proxy/";
/// Token renewal route template.
pub const MCP_PROXY_TOKEN_PATH: &str = "/api/mcp-proxy/{id}/token";
/// What a server's proxy path gains for its token renewal route.
pub const MCP_PROXY_TOKEN_SUFFIX: &str = "/token";

/// Default lifetime for newly minted `rhm1` tokens (24 hours).
pub const DEFAULT_TOKEN_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Hard upper bound on `rhm1` token lifetime enforced at both mint and verify
/// time (24 hours).
pub const MAX_TOKEN_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Wire claims encoded inside `rhm1.<b64(json)>.<b64(mac)>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProxyTokenClaims {
    source: String,
    session_id: String,
    agent_id: String,
    server_id: String,
    generation: String,
    nonce: String,
    iat_ms: u64,
    exp_ms: u64,
}

/// Whom an `rhm1` token is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenScope<'a> {
    /// Which provider owns the session.
    pub source: Source,
    /// The session the token is for.
    pub session_id: &'a str,
    /// The ACP agent id the session runs, checked against the server's
    /// `agents` filter.
    pub agent_id: &'a str,
    /// The extra MCP server the token reaches.
    pub server_id: &'a str,
    /// That server row's generation ([`super::McpServer::generation`]).
    pub generation: &'a str,
    /// The process of the session it is issued to ([`super::lease::Lease`]).
    pub nonce: &'a str,
}

/// The `(session, server_id)` proved by a verified, unexpired `rhm1` bearer token.
///
/// Inserted into request extensions inside [`McpProxyGrant`] by
/// `droppen_auth::guard` on direct loopback requests to `/api/mcp-proxy/{id}`
/// only, and never interchangeable with `AuthIdentity`, `NotifyGrant`, or
/// `AgentsGrant`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpProxyCaller {
    source: Source,
    session_id: String,
    agent_id: String,
    server_id: String,
    generation: String,
    nonce: String,
    iat_ms: u64,
    exp_ms: u64,
}

impl McpProxyCaller {
    /// Which provider owns the calling session.
    pub fn source(&self) -> Source {
        self.source
    }

    /// Calling session id.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Canonical `<source>/<session_id>` session address.
    pub fn session_key(&self) -> String {
        key_of(self.source, &self.session_id)
    }

    /// ACP agent id the calling session runs.
    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    /// Target MCP server slug this token is scoped to.
    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    /// Generation of the server row the token was minted against.
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// The process of the session the token was issued to.
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// Token issue timestamp (Unix milliseconds).
    pub fn iat_ms(&self) -> u64 {
        self.iat_ms
    }

    /// Token expiration timestamp (Unix milliseconds).
    pub fn exp_ms(&self) -> u64 {
        self.exp_ms
    }
}

impl<S: Send + Sync> FromRequestParts<S> for McpProxyCaller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<McpProxyGrant>()
            .and_then(|grant| grant.get::<McpProxyCaller>())
            .cloned()
            .ok_or_else(|| {
                ApiError::refusal(
                    StatusCode::UNAUTHORIZED,
                    Hinted {
                        error: McpProxyRefusal::Invalid.code(),
                        hint: "an MCP proxy route needs a valid rhm1 token",
                    },
                )
            })
    }
}

/// Whether `(method, path)` targets `/api/mcp-proxy/{id}` (or `POST` on its
/// renewal route, `/api/mcp-proxy/{id}/token`) with a valid single-segment
/// server slug.
///
/// Checked by `droppen_auth::guard` before touching disk for the signing secret.
pub fn is_mcp_proxy_request(method: &Method, path: &str) -> bool {
    if !matches!(*method, Method::POST | Method::DELETE | Method::GET) {
        return false;
    }
    let Some(rest) = path.strip_prefix(MCP_PROXY_PREFIX) else {
        return false;
    };
    let id = match rest.strip_suffix(MCP_PROXY_TOKEN_SUFFIX) {
        Some(id) if *method == Method::POST => id,
        _ => rest,
    };
    !id.contains('/') && validate_server_id(id).is_ok()
}

/// `(issued, expires)` in Unix milliseconds of an `rhm1` token, read without
/// verifying it: for the bridge, which holds the token but not the secret, to
/// know when to renew it.
pub fn token_lifetime(token: &str) -> Option<(u64, u64)> {
    let payload = droppen_notify::notify::token::unverified_key(TOKEN_PREFIX, token)?;
    let claims: ProxyTokenClaims = serde_json::from_str(&payload).ok()?;
    (claims.exp_ms > claims.iat_ms).then_some((claims.iat_ms, claims.exp_ms))
}

/// Mint a stateless `rhm1` capability token for `scope` using an explicit
/// `secret`, `issued_at_ms`, and `ttl` (clamped to `[1ms, MAX_TOKEN_TTL]`).
///
/// Returns `None` if `session_id`, `agent_id`, `generation` or `nonce` is
/// empty or `server_id` is not a valid extra MCP server slug.
pub fn mint_token_with_secret_at(
    secret: &[u8],
    instance: &str,
    scope: TokenScope<'_>,
    issued_at_ms: u64,
    ttl: Duration,
) -> Option<String> {
    if scope.session_id.is_empty()
        || scope.agent_id.is_empty()
        || scope.generation.is_empty()
        || scope.nonce.is_empty()
        || validate_server_id(scope.server_id).is_err()
    {
        return None;
    }
    let ttl_ms = u64::try_from(ttl.min(MAX_TOKEN_TTL).as_millis()).ok()?;
    if ttl_ms == 0 {
        return None;
    }
    let exp_ms = issued_at_ms.checked_add(ttl_ms)?;
    let claims = ProxyTokenClaims {
        source: scope.source.as_str().to_string(),
        session_id: scope.session_id.to_string(),
        agent_id: scope.agent_id.to_string(),
        server_id: scope.server_id.to_string(),
        generation: scope.generation.to_string(),
        nonce: scope.nonce.to_string(),
        iat_ms: issued_at_ms,
        exp_ms,
    };
    let payload = serde_json::to_string(&claims).ok()?;
    Some(droppen_notify::notify::token::mint_scoped(
        secret,
        TOKEN_PREFIX,
        TOKEN_DOMAIN,
        instance,
        &payload,
    ))
}

/// Mint a stateless `rhm1` capability token for `scope` with
/// [`DEFAULT_TOKEN_TTL`] at the current wall-clock time.
pub fn mint_token_with_secret(secret: &[u8], instance: &str, scope: TokenScope<'_>) -> Option<String> {
    mint_token_with_secret_at(secret, instance, scope, u64::try_from(now_ms()).unwrap_or(0), DEFAULT_TOKEN_TTL)
}

/// Mint a stateless `rhm1` capability token for `scope`, signed with the
/// notify channel's secret in `config_db` (created on first use).
pub async fn mint_token(paths: &Paths, instance: &str, scope: TokenScope<'_>) -> Result<String, String> {
    let secret = droppen_notify::notify::store::secret(paths)
        .await
        .map_err(|error| format!("no usable MCP proxy signing secret: {error}"))?;
    mint_token_with_secret(&secret, instance, scope).ok_or_else(|| "invalid MCP proxy token claims".to_string())
}

/// Verify an `rhm1` capability token against `secret`, `instance`, and wall
/// clock `now_ms`.
///
/// [`McpProxyRefusal::Expired`] for a genuine token past `exp_ms`;
/// [`McpProxyRefusal::Invalid`] for anything else that does not verify: wrong
/// prefix/domain, bad MAC, wrong instance, malformed JSON, unknown `source`,
/// empty `session_id`, `agent_id`, `generation` or `nonce`, invalid `server_id`, or an
/// inverted or over-long TTL (`> MAX_TOKEN_TTL`).
pub fn verify_token_with_secret_at(
    secret: &[u8],
    instance: &str,
    token: &str,
    current_ms: u64,
) -> Result<McpProxyCaller, McpProxyRefusal> {
    let caller = verified(secret, instance, token)?;
    if current_ms >= caller.exp_ms {
        return Err(McpProxyRefusal::Expired);
    }
    Ok(caller)
}

/// [`verify_token_with_secret_at`] for a renewal (`POST
/// /api/mcp-proxy/{id}/token`) and nothing else: a token past its expiry
/// still verifies while it may be renewed ([`super::lease::renewable_at`]).
pub fn verify_renewal_with_secret_at(
    secret: &[u8],
    instance: &str,
    token: &str,
    current_ms: u64,
) -> Result<McpProxyCaller, McpProxyRefusal> {
    let caller = verified(secret, instance, token)?;
    if !super::lease::renewable_at(&caller, current_ms) {
        return Err(McpProxyRefusal::Expired);
    }
    Ok(caller)
}

/// `token`'s claims, if it is a genuine `rhm1` token of `instance` signed with
/// `secret`, whenever it expires.
fn verified(secret: &[u8], instance: &str, token: &str) -> Result<McpProxyCaller, McpProxyRefusal> {
    let invalid = McpProxyRefusal::Invalid;
    let payload =
        droppen_notify::notify::token::verify_scoped(secret, TOKEN_PREFIX, TOKEN_DOMAIN, instance, token).ok_or(invalid)?;
    let claims: ProxyTokenClaims = serde_json::from_str(&payload).map_err(|_| invalid)?;
    let source = Source::parse(&claims.source).ok_or(invalid)?;
    if claims.session_id.is_empty()
        || claims.agent_id.is_empty()
        || claims.generation.is_empty()
        || claims.nonce.is_empty()
        || validate_server_id(&claims.server_id).is_err()
    {
        return Err(invalid);
    }
    let max_ttl_ms = u64::try_from(MAX_TOKEN_TTL.as_millis()).map_err(|_| invalid)?;
    let lifetime = claims.exp_ms.checked_sub(claims.iat_ms).ok_or(invalid)?;
    if lifetime == 0 || lifetime > max_ttl_ms {
        return Err(invalid);
    }
    Ok(McpProxyCaller {
        source,
        session_id: claims.session_id,
        agent_id: claims.agent_id,
        server_id: claims.server_id,
        generation: claims.generation,
        nonce: claims.nonce,
        iat_ms: claims.iat_ms,
        exp_ms: claims.exp_ms,
    })
}

/// Verify an `rhm1` capability token at the current wall-clock time.
pub fn verify_token_with_secret(secret: &[u8], instance: &str, token: &str) -> Result<McpProxyCaller, McpProxyRefusal> {
    verify_token_with_secret_at(secret, instance, token, u64::try_from(now_ms()).unwrap_or(0))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

/// Verify `Authorization: Bearer rhm1...` without creating a signing secret if
/// none exists yet. No bearer, or no secret to check it with, is
/// [`McpProxyRefusal::Invalid`].
pub async fn caller(paths: &Paths, instance: &str, headers: &HeaderMap) -> Result<McpProxyCaller, McpProxyRefusal> {
    let offered = bearer(headers).ok_or(McpProxyRefusal::Invalid)?;
    let secret = droppen_notify::notify::store::read_secret(paths)
        .await
        .ok_or(McpProxyRefusal::Invalid)?;
    verify_token_with_secret(&secret, instance, offered)
}

/// Whether a request is a token's renewal (`POST /api/mcp-proxy/{id}/token`),
/// the one route a token past its expiry is taken on ([`renewal_caller`]).
pub fn is_renewal(method: &Method, path: &str) -> bool {
    *method == Method::POST
        && path
            .strip_prefix(MCP_PROXY_PREFIX)
            .and_then(|rest| rest.strip_suffix(MCP_PROXY_TOKEN_SUFFIX))
            .is_some_and(|id| !id.contains('/') && validate_server_id(id).is_ok())
}

/// [`caller`] for a renewal ([`is_renewal`]): a token past its expiry still
/// proves its scope while it may be renewed ([`verify_renewal_with_secret_at`]).
pub async fn renewal_caller(paths: &Paths, instance: &str, headers: &HeaderMap) -> Result<McpProxyCaller, McpProxyRefusal> {
    let offered = bearer(headers).ok_or(McpProxyRefusal::Invalid)?;
    let secret = droppen_notify::notify::store::read_secret(paths)
        .await
        .ok_or(McpProxyRefusal::Invalid)?;
    verify_renewal_with_secret_at(&secret, instance, offered, u64::try_from(now_ms()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SECRET: &[u8] = b"test-secret-aaaaaaaaaaaaaaaaaaaa";
    const NOW: u64 = 1_700_000_000_000;

    fn scope(server_id: &str) -> TokenScope<'_> {
        TokenScope {
            source: Source::Acp,
            session_id: "sess-1",
            agent_id: "example-agent",
            server_id,
            generation: "gen-1",
            nonce: "nonce-1",
        }
    }

    #[test]
    fn a_token_round_trips_and_enforces_expiry_and_isolation() {
        let token = mint_token_with_secret_at(TEST_SECRET, "default", scope("example-memory"), NOW, Duration::from_secs(60))
            .expect("mint");
        assert!(token.starts_with("rhm1."));

        let caller = verify_token_with_secret_at(TEST_SECRET, "default", &token, NOW + 59_999).expect("valid before exp");
        assert_eq!(caller.source(), Source::Acp);
        assert_eq!(caller.session_id(), "sess-1");
        assert_eq!(caller.session_key(), "acp/sess-1");
        assert_eq!(caller.agent_id(), "example-agent");
        assert_eq!(caller.server_id(), "example-memory");
        assert_eq!(caller.generation(), "gen-1");
        assert_eq!(caller.iat_ms(), NOW);
        assert_eq!(caller.exp_ms(), NOW + 60_000);

        // Expired at exact exp_ms and after: told apart from an invalid token.
        assert_eq!(
            verify_token_with_secret_at(TEST_SECRET, "default", &token, NOW + 60_000),
            Err(McpProxyRefusal::Expired)
        );
        assert_eq!(
            verify_token_with_secret_at(TEST_SECRET, "default", &token, NOW + 120_000),
            Err(McpProxyRefusal::Expired)
        );

        // Wrong instance or wrong secret fails as invalid, even when expired too.
        assert_eq!(
            verify_token_with_secret_at(TEST_SECRET, "staging", &token, NOW + 1),
            Err(McpProxyRefusal::Invalid)
        );
        assert_eq!(
            verify_token_with_secret_at(b"other-secret-bbbbbbbbbbbbbbbbbbb", "default", &token, NOW + 120_000),
            Err(McpProxyRefusal::Invalid)
        );

        // Tampered payload with original MAC fails.
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let forged_payload = r#"{"source":"acp","sessionId":"sess-1","agentId":"example-agent","serverId":"other-srv","generation":"gen-1","iatMs":1700000000000,"expMs":1700000060000}"#;
        let forged_b64 = base64_url(forged_payload.as_bytes());
        let forged = format!("rhm1.{forged_b64}.{}", parts[2]);
        assert_eq!(
            verify_token_with_secret_at(TEST_SECRET, "default", &forged, NOW + 1),
            Err(McpProxyRefusal::Invalid)
        );
    }

    #[test]
    fn rhm1_never_cross_verifies_with_rhn1_or_rha1() {
        let proxy_tok = mint_token_with_secret_at(TEST_SECRET, "default", scope("example-memory"), NOW, Duration::from_secs(60))
            .expect("mint");
        let notify_tok = droppen_notify::notify::token::mint(TEST_SECRET, "default", "acp/sess-1");
        let agents_tok = crate::agents::token::mint_token_with_secret(TEST_SECRET, "default", Source::Acp, "sess-1");

        assert!(verify_token_with_secret_at(TEST_SECRET, "default", &notify_tok, NOW + 1).is_err());
        assert!(verify_token_with_secret_at(TEST_SECRET, "default", &agents_tok, NOW + 1).is_err());
        assert_eq!(droppen_notify::notify::token::verify(TEST_SECRET, "default", &proxy_tok), None);
        assert_eq!(crate::agents::token::verify_token_with_secret(TEST_SECRET, "default", &proxy_tok), None);
    }

    #[test]
    fn mint_and_verify_reject_invalid_claims_and_oversized_ttl() {
        let mint = |scope: TokenScope<'_>, ttl| mint_token_with_secret_at(TEST_SECRET, "default", scope, NOW, ttl);
        let minute = Duration::from_secs(60);
        assert_eq!(mint(TokenScope { session_id: "", ..scope("example-memory") }, minute), None);
        assert_eq!(mint(TokenScope { agent_id: "", ..scope("example-memory") }, minute), None);
        assert_eq!(mint(TokenScope { generation: "", ..scope("example-memory") }, minute), None);
        assert_eq!(mint(scope("droppen-agents"), minute), None);
        assert_eq!(mint(scope("Bad_Slug"), minute), None);
        assert_eq!(mint(scope("example-memory"), Duration::ZERO), None);

        // Minting clamps ttl > MAX_TOKEN_TTL down to MAX_TOKEN_TTL.
        let clamped = mint(scope("example-memory"), Duration::from_secs(365 * 24 * 60 * 60)).expect("clamped mint");
        let verified = verify_token_with_secret_at(TEST_SECRET, "default", &clamped, NOW + 1).expect("valid");
        assert_eq!(verified.exp_ms() - verified.iat_ms(), MAX_TOKEN_TTL.as_millis() as u64);

        // Even a token signed directly with an over-long TTL is rejected at verify time.
        let overlong = serde_json::json!({
            "source": "acp",
            "sessionId": "s1",
            "agentId": "example-agent",
            "serverId": "example-memory",
            "generation": "gen-1",
            "iatMs": NOW,
            "expMs": NOW + (MAX_TOKEN_TTL.as_millis() as u64) + 1,
        })
        .to_string();
        let raw_overlong =
            droppen_notify::notify::token::mint_scoped(TEST_SECRET, TOKEN_PREFIX, TOKEN_DOMAIN, "default", &overlong);
        assert_eq!(
            verify_token_with_secret_at(TEST_SECRET, "default", &raw_overlong, NOW + 1),
            Err(McpProxyRefusal::Invalid)
        );

        // A token of the format before agent ids and generations does not verify.
        let older = serde_json::json!({
            "source": "acp",
            "sessionId": "s1",
            "serverId": "example-memory",
            "iatMs": NOW,
            "expMs": NOW + 60_000,
        })
        .to_string();
        let raw_older = droppen_notify::notify::token::mint_scoped(TEST_SECRET, TOKEN_PREFIX, TOKEN_DOMAIN, "default", &older);
        assert_eq!(
            verify_token_with_secret_at(TEST_SECRET, "default", &raw_older, NOW + 1),
            Err(McpProxyRefusal::Invalid)
        );
    }

    #[test]
    fn route_matcher_admits_only_valid_proxy_paths_and_methods() {
        assert!(is_mcp_proxy_request(&Method::POST, "/api/mcp-proxy/example-memory"));
        assert!(is_mcp_proxy_request(&Method::DELETE, "/api/mcp-proxy/example-memory"));
        assert!(is_mcp_proxy_request(&Method::GET, "/api/mcp-proxy/example-memory"));

        assert!(!is_mcp_proxy_request(&Method::PUT, "/api/mcp-proxy/example-memory"));
        assert!(!is_mcp_proxy_request(&Method::POST, "/api/mcp-proxy/"));
        assert!(!is_mcp_proxy_request(&Method::POST, "/api/mcp-proxy/droppen-agents"));
        assert!(!is_mcp_proxy_request(&Method::POST, "/api/mcp-proxy/a/b"));
        assert!(!is_mcp_proxy_request(&Method::POST, "/api/mcp-proxy/Bad_Name"));
        assert!(!is_mcp_proxy_request(&Method::POST, "/api/mcp-servers/example-memory"));

        // A server's renewal route takes a POST only.
        assert!(is_mcp_proxy_request(&Method::POST, "/api/mcp-proxy/example-memory/token"));
        assert!(!is_mcp_proxy_request(&Method::GET, "/api/mcp-proxy/example-memory/token"));
        assert!(!is_mcp_proxy_request(&Method::DELETE, "/api/mcp-proxy/example-memory/token"));
        assert!(!is_mcp_proxy_request(&Method::POST, "/api/mcp-proxy//token"));
        assert!(!is_mcp_proxy_request(&Method::POST, "/api/mcp-proxy/a/b/token"));
        assert!(is_mcp_proxy_request(&Method::POST, "/api/mcp-proxy/token"), "a server may be named token");
    }

    #[test]
    fn a_holder_reads_its_token_lifetime_without_the_secret() {
        let token = mint_token_with_secret_at(TEST_SECRET, "default", scope("example-memory"), NOW, Duration::from_secs(60))
            .expect("mint");
        assert_eq!(token_lifetime(&token), Some((NOW, NOW + 60_000)));
        assert_eq!(token_lifetime("rhm1.e30.x"), None, "no claims");
        assert_eq!(token_lifetime("rhn1.x.y"), None);
    }

    fn base64_url(bytes: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = *chunk.get(1).unwrap_or(&0) as u32;
            let b2 = *chunk.get(2).unwrap_or(&0) as u32;
            let triple = (b0 << 16) | (b1 << 8) | b2;
            out.push(ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
            out.push(ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
            if chunk.len() > 1 {
                out.push(ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
            }
            if chunk.len() > 2 {
                out.push(ALPHABET[(triple & 0x3f) as usize] as char);
            }
        }
        out
    }
}
