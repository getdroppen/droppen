//! What the settings that hold third-party credentials share: the extra MCP
//! servers (`crate::mcp`) and the speech-to-text providers (`crate::voice`).
//!
//! * [`PrimaryCaller`]: only a primary user credential may read or change
//!   them. Session notify tokens (`rhn1`), agent-bus tokens (`rha1`), MCP
//!   proxy tokens (`rhm1`), bridged plugin frames (`X-Rh-Plugin`) and
//!   `cloud:agent-sync` are refused with `403`, each setting in its own words
//!   ([`PrimaryWords`]).
//! * [`valid_slug`]: the ids they are stored under.
//! * [`deserialize_non_null_optional`]: a write-only patch field refuses
//!   `null`, so nobody believes `null` cleared a stored secret it kept.

use gotcha::axum::extract::FromRequestParts;
use gotcha::axum::http::request::Parts;
use gotcha::axum::http::{StatusCode, header};
use serde::Deserialize;

use droppen_auth::{Auth, is_scoped_capability_token};
use droppen_http::bridge::PluginCaller;
use droppen_http::error::ApiError;
use droppen_http::identity::{AgentsGrant, AuthIdentity, McpProxyGrant, NotifyGrant};
use droppen_http::openapi_ext::Optional;

/// The caller of a credential settings route: who it is, for audit
/// attribution, and whether it holds anything short of a primary user
/// credential. Annotated `#[api(skip)]` so it adds nothing to OpenAPI.
#[derive(Debug, Clone)]
pub struct PrimaryCaller {
    pub(crate) identity: Option<AuthIdentity>,
    pub(crate) has_scoped_grant: bool,
    /// The plugin whose frame asked, by its id. The identity is then the
    /// device the frame runs on, which is a person's and did not ask.
    pub(crate) plugin: Option<String>,
    pub(crate) has_scoped_bearer: bool,
}

/// What the refusals of [`PrimaryCaller::require_primary_for`] say, for one
/// setting.
pub(crate) struct PrimaryWords {
    /// A session or agent token asked.
    pub scoped: &'static str,
    /// A bridged plugin frame asked.
    pub plugin: &'static str,
    /// Nobody, or `cloud:agent-sync`, asked.
    pub primary: &'static str,
}

impl PrimaryCaller {
    /// The primary user, for the tests.
    #[cfg(test)]
    pub(crate) fn primary() -> Self {
        Self {
            identity: Some(AuthIdentity {
                username: "ada".into(),
                token_sha256: Some("tok".into()),
            }),
            has_scoped_grant: false,
            plugin: None,
            has_scoped_bearer: false,
        }
    }

    /// Enforce that the caller holds a primary user credential (never a
    /// scoped session/agent token, bridged plugin frame, or
    /// `cloud:agent-sync`), refusing in `words`.
    pub(crate) fn require_primary_for(&self, auth: &Auth, words: &PrimaryWords) -> Result<(), ApiError> {
        if self.has_scoped_grant || self.has_scoped_bearer {
            return Err(ApiError::hinted(StatusCode::FORBIDDEN, "primary_credential_required", words.scoped));
        }
        if self.plugin.is_some() {
            return Err(ApiError::hinted(StatusCode::FORBIDDEN, "plugin_forbidden", words.plugin));
        }
        if self.identity.as_ref().is_some_and(|id| id.username == "cloud:agent-sync") || (!auth.is_off() && self.identity.is_none()) {
            return Err(ApiError::hinted(StatusCode::FORBIDDEN, "primary_credential_required", words.primary));
        }
        Ok(())
    }

    /// Whether this is a person's own login, on this machine or over the
    /// cloud: nothing narrower, no plugin frame and not `cloud:agent-sync`.
    /// With authentication off nobody can be told apart, and it is.
    pub(crate) fn is_primary(&self) -> bool {
        !self.has_scoped_grant
            && !self.has_scoped_bearer
            && self.plugin.is_none()
            && self.identity.as_ref().is_none_or(|id| id.username != "cloud:agent-sync")
    }

    /// Whether the caller arrived over the cloud bridge (`cloud:<device>`).
    pub(crate) fn is_cloud(&self) -> bool {
        self.identity.as_ref().is_some_and(|id| id.username.starts_with("cloud:"))
    }

    /// Who asked, as `agent_audit_log.caller_ref` and a schedule say it:
    /// `plugin:<id>` for a plugin's frame, whichever device it runs on.
    pub(crate) fn audit_ref(&self) -> String {
        if let Some(plugin) = &self.plugin {
            return format!("plugin:{plugin}");
        }
        match &self.identity {
            Some(id) if id.username.contains(':') => id.username.clone(),
            Some(id) => format!("user:{}", id.username),
            None => "local:unauthenticated".to_string(),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for PrimaryCaller {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let identity = parts.extensions.get::<AuthIdentity>().cloned();
        let has_scoped_grant = parts.extensions.get::<AgentsGrant>().is_some()
            || parts.extensions.get::<NotifyGrant>().is_some()
            || parts.extensions.get::<McpProxyGrant>().is_some();
        let plugin = parts.extensions.get::<PluginCaller>().map(|PluginCaller(id)| id.clone());
        let has_scoped_bearer = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                let (scheme, token) = value.split_once(' ')?;
                scheme
                    .eq_ignore_ascii_case("bearer")
                    .then_some(token.trim())
                    .filter(|token| !token.is_empty())
            })
            .is_some_and(is_scoped_capability_token);
        Ok(Self {
            identity,
            has_scoped_grant,
            plugin,
            has_scoped_bearer,
        })
    }
}

/// Whether `id` is a slug of at most `max_len` bytes (`[a-z0-9][a-z0-9-]*`).
pub(crate) fn valid_slug(id: &str, max_len: usize) -> bool {
    !id.is_empty()
        && id.len() <= max_len
        && id
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Reject an explicit JSON `null` on a credential patch field so callers cannot
/// accidentally believe `null` clears a stored secret when it would have been
/// silently kept. Absent keys still hit `#[serde(default)]` -> `Optional(None)`.
pub(crate) fn deserialize_non_null_optional<'de, D, T>(deserializer: D) -> Result<Optional<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    match Option::<T>::deserialize(deserializer)? {
        Some(value) => Ok(Optional(Some(value))),
        None => Err(serde::de::Error::custom(
            "must not be null; omit the field to keep the stored value or pass an empty value to clear it",
        )),
    }
}
