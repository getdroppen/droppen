//! Stateless loopback capability tokens (`rhm1`) for `/api/mcp-proxy/{id}`.
//!
//! # Token Scope
//!
//! Every `rhm1` token is bound to five dimensions:
//! * **Capability domain**: prefix `rhm1` + HMAC domain `"droppen-mcp-proxy:v1"`,
//!   distinct from `rh-notify` (`rhn1` / `"rh-notify:v1"`) and `droppen-agents`
//!   (`rha1` / `"droppen-agents:v1"`). Tokens can never verify across capabilities.
//! * **Droppen instance**: hashed into the HMAC input (never taken from the wire)
//!   so a token minted for one instance never verifies on a sibling instance.
//! * **Session**: `(source, session_id)` identifies the calling session.
//! * **Target server**: `server_id` must match the `{id}` path parameter of
//!   `/api/mcp-proxy/{id}` (mismatch returns `403 mcp_proxy_server_mismatch`).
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
//! # Revocation
//!
//! 1. **Disable or delete server**: `/api/mcp-proxy/{id}` loads the server from
//!    `instance_db` on every request; disabling returns `403`, deleting returns
//!    `404`, and deletion records a server revocation watermark so recreating
//!    the same slug never resurrects pre-deletion tokens (`401`).
//! 2. **Session or server watermark revocation**: [`super::McpServers::revoke_session`]
//!    and [`super::McpServers::revoke_server`] record a monotonic millisecond
//!    watermark; tokens with `iat_ms <= watermark` are rejected with `401`.
//! 3. **Emergency global revocation**: replacing or removing `<config>/notify-secret`
//!    immediately invalidates every outstanding `rhm1` token.

use std::time::Duration;

use gotcha::axum::extract::FromRequestParts;
use gotcha::axum::http::request::Parts;
use gotcha::axum::http::{header, HeaderMap, Method, StatusCode};
use serde::{Deserialize, Serialize};

use droppen_base::time::now_ms;
use droppen_http::error::ApiError;
use droppen_http::identity::McpProxyGrant;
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
    server_id: String,
    iat_ms: u64,
    exp_ms: u64,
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
    server_id: String,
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

    /// Target MCP server slug this token is scoped to.
    pub fn server_id(&self) -> &str {
        &self.server_id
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
            .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized"))
    }
}

/// Whether `(method, path)` targets `/api/mcp-proxy/{id}` with a valid
/// single-segment server slug.
///
/// Checked by `droppen_auth::guard` before touching disk for the signing secret.
pub fn is_mcp_proxy_request(method: &Method, path: &str) -> bool {
    if !matches!(*method, Method::POST | Method::DELETE | Method::GET) {
        return false;
    }
    let Some(id) = path.strip_prefix(MCP_PROXY_PREFIX) else {
        return false;
    };
    !id.contains('/') && validate_server_id(id).is_ok()
}

/// Mint a stateless `rhm1` capability token using an explicit `secret`,
/// `issued_at_ms`, and `ttl` (clamped to `[1ms, MAX_TOKEN_TTL]`).
///
/// Returns `None` if `session_id` is empty or `server_id` is not a valid extra
/// MCP server slug.
pub fn mint_token_with_secret_at(
    secret: &[u8],
    instance: &str,
    source: Source,
    session_id: &str,
    server_id: &str,
    issued_at_ms: u64,
    ttl: Duration,
) -> Option<String> {
    if session_id.is_empty() || validate_server_id(server_id).is_err() {
        return None;
    }
    let ttl_ms = u64::try_from(ttl.min(MAX_TOKEN_TTL).as_millis()).ok()?;
    if ttl_ms == 0 {
        return None;
    }
    let exp_ms = issued_at_ms.checked_add(ttl_ms)?;
    let claims = ProxyTokenClaims {
        source: source.as_str().to_string(),
        session_id: session_id.to_string(),
        server_id: server_id.to_string(),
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

/// Mint a stateless `rhm1` capability token with [`DEFAULT_TOKEN_TTL`] at the
/// current wall-clock time.
pub fn mint_token_with_secret(
    secret: &[u8],
    instance: &str,
    source: Source,
    session_id: &str,
    server_id: &str,
) -> Option<String> {
    mint_token_with_secret_at(
        secret,
        instance,
        source,
        session_id,
        server_id,
        u64::try_from(now_ms()).unwrap_or(0),
        DEFAULT_TOKEN_TTL,
    )
}

/// Mint a stateless `rhm1` capability token backed by `paths`' signing secret,
/// creating the `0600` secret file on first use.
pub async fn mint_token(
    paths: &Paths,
    instance: &str,
    source: Source,
    session_id: &str,
    server_id: &str,
) -> Result<String, String> {
    let secret = droppen_notify::notify::store::secret(paths)
        .await
        .map_err(|error| format!("no usable MCP proxy signing secret: {error}"))?;
    mint_token_with_secret(&secret, instance, source, session_id, server_id)
        .ok_or_else(|| "invalid MCP proxy token claims".to_string())
}

/// Verify an `rhm1` capability token against `secret`, `instance`, and wall
/// clock `now_ms`.
///
/// Rejects wrong prefix/domain, bad MAC, wrong instance, malformed JSON,
/// unknown `source`, empty `session_id`, invalid `server_id`, inverted or
/// over-long TTL (`> MAX_TOKEN_TTL`), and expired tokens (`now_ms >= exp_ms`).
pub fn verify_token_with_secret_at(
    secret: &[u8],
    instance: &str,
    token: &str,
    current_ms: u64,
) -> Option<McpProxyCaller> {
    let payload = droppen_notify::notify::token::verify_scoped(secret, TOKEN_PREFIX, TOKEN_DOMAIN, instance, token)?;
    let claims: ProxyTokenClaims = serde_json::from_str(&payload).ok()?;
    let source = Source::parse(&claims.source)?;
    if claims.session_id.is_empty() || validate_server_id(&claims.server_id).is_err() {
        return None;
    }
    let max_ttl_ms = u64::try_from(MAX_TOKEN_TTL.as_millis()).ok()?;
    let lifetime = claims.exp_ms.checked_sub(claims.iat_ms)?;
    if lifetime == 0 || lifetime > max_ttl_ms {
        return None;
    }
    if current_ms >= claims.exp_ms {
        return None;
    }
    Some(McpProxyCaller {
        source,
        session_id: claims.session_id,
        server_id: claims.server_id,
        iat_ms: claims.iat_ms,
        exp_ms: claims.exp_ms,
    })
}

/// Verify an `rhm1` capability token at the current wall-clock time.
pub fn verify_token_with_secret(secret: &[u8], instance: &str, token: &str) -> Option<McpProxyCaller> {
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
/// none exists on disk yet.
pub async fn caller(paths: &Paths, instance: &str, headers: &HeaderMap) -> Option<McpProxyCaller> {
    let offered = bearer(headers)?;
    let secret = droppen_notify::notify::store::read_secret(paths).await?;
    verify_token_with_secret(&secret, instance, offered)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SECRET: &[u8] = b"test-secret-aaaaaaaaaaaaaaaaaaaa";
    const NOW: u64 = 1_700_000_000_000;

    #[test]
    fn a_token_round_trips_and_enforces_expiry_and_isolation() {
        let token = mint_token_with_secret_at(
            TEST_SECRET,
            "default",
            Source::Acp,
            "sess-1",
            "example-memory",
            NOW,
            Duration::from_secs(60),
        )
        .expect("mint");
        assert!(token.starts_with("rhm1."));

        let caller = verify_token_with_secret_at(TEST_SECRET, "default", &token, NOW + 59_999).expect("valid before exp");
        assert_eq!(caller.source(), Source::Acp);
        assert_eq!(caller.session_id(), "sess-1");
        assert_eq!(caller.session_key(), "acp/sess-1");
        assert_eq!(caller.server_id(), "example-memory");
        assert_eq!(caller.iat_ms(), NOW);
        assert_eq!(caller.exp_ms(), NOW + 60_000);

        // Expired at exact exp_ms and after.
        assert_eq!(verify_token_with_secret_at(TEST_SECRET, "default", &token, NOW + 60_000), None);
        assert_eq!(verify_token_with_secret_at(TEST_SECRET, "default", &token, NOW + 120_000), None);

        // Wrong instance or wrong secret fails.
        assert_eq!(verify_token_with_secret_at(TEST_SECRET, "staging", &token, NOW + 1), None);
        assert_eq!(
            verify_token_with_secret_at(b"other-secret-bbbbbbbbbbbbbbbbbbb", "default", &token, NOW + 1),
            None
        );

        // Tampered payload with original MAC fails.
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let forged_payload = r#"{"source":"acp","sessionId":"sess-1","serverId":"other-srv","iatMs":1700000000000,"expMs":1700000060000}"#;
        let forged_b64 = base64_url(forged_payload.as_bytes());
        let forged = format!("rhm1.{forged_b64}.{}", parts[2]);
        assert_eq!(verify_token_with_secret_at(TEST_SECRET, "default", &forged, NOW + 1), None);
    }

    #[test]
    fn rhm1_never_cross_verifies_with_rhn1_or_rha1() {
        let proxy_tok = mint_token_with_secret_at(
            TEST_SECRET,
            "default",
            Source::Acp,
            "sess-1",
            "example-memory",
            NOW,
            Duration::from_secs(60),
        )
        .expect("mint");
        let notify_tok = droppen_notify::notify::token::mint(TEST_SECRET, "default", "acp/sess-1");
        let agents_tok = crate::agents::token::mint_token_with_secret(TEST_SECRET, "default", Source::Acp, "sess-1");

        assert_eq!(verify_token_with_secret_at(TEST_SECRET, "default", &notify_tok, NOW + 1), None);
        assert_eq!(verify_token_with_secret_at(TEST_SECRET, "default", &agents_tok, NOW + 1), None);
        assert_eq!(droppen_notify::notify::token::verify(TEST_SECRET, "default", &proxy_tok), None);
        assert_eq!(crate::agents::token::verify_token_with_secret(TEST_SECRET, "default", &proxy_tok), None);
    }

    #[test]
    fn mint_and_verify_reject_invalid_claims_and_oversized_ttl() {
        assert_eq!(
            mint_token_with_secret_at(TEST_SECRET, "default", Source::Acp, "", "example-memory", NOW, Duration::from_secs(60)),
            None
        );
        assert_eq!(
            mint_token_with_secret_at(TEST_SECRET, "default", Source::Acp, "s1", "droppen-agents", NOW, Duration::from_secs(60)),
            None
        );
        assert_eq!(
            mint_token_with_secret_at(TEST_SECRET, "default", Source::Acp, "s1", "Bad_Slug", NOW, Duration::from_secs(60)),
            None
        );
        assert_eq!(
            mint_token_with_secret_at(TEST_SECRET, "default", Source::Acp, "s1", "example-memory", NOW, Duration::ZERO),
            None
        );

        // Minting clamps ttl > MAX_TOKEN_TTL down to MAX_TOKEN_TTL.
        let clamped = mint_token_with_secret_at(
            TEST_SECRET,
            "default",
            Source::Acp,
            "s1",
            "example-memory",
            NOW,
            Duration::from_secs(365 * 24 * 60 * 60),
        )
        .expect("clamped mint");
        let verified = verify_token_with_secret_at(TEST_SECRET, "default", &clamped, NOW + 1).expect("valid");
        assert_eq!(verified.exp_ms() - verified.iat_ms(), MAX_TOKEN_TTL.as_millis() as u64);

        // Even a token signed directly with an over-long TTL is rejected at verify time.
        let overlong = serde_json::json!({
            "source": "acp",
            "sessionId": "s1",
            "serverId": "example-memory",
            "iatMs": NOW,
            "expMs": NOW + (MAX_TOKEN_TTL.as_millis() as u64) + 1,
        })
        .to_string();
        let raw_overlong =
            droppen_notify::notify::token::mint_scoped(TEST_SECRET, TOKEN_PREFIX, TOKEN_DOMAIN, "default", &overlong);
        assert_eq!(verify_token_with_secret_at(TEST_SECRET, "default", &raw_overlong, NOW + 1), None);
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
