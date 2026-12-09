//! Who a request is, as the authentication guard decided it.
//!
//! The type sits in the HTTP kit rather than with the guard (the server's `auth`)
//! because code that may not depend on the guard reads it too: the
//! desktop-window gate (`app_window`) asks whether a request's caller is
//! signed in. [`NotifyGrant`] sits here for the same reason: the guard inserts
//! it and notify reads it back, and neither may name the other.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;

/// Who a request is, once the guard has decided.
///
/// Put in the request extensions by the guard (the server's `auth::guard`) and read
/// back out by its `Identity` extractor, so a handler never parses a header
/// itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthIdentity {
    /// The account name.
    pub username: String,
    /// The digest of the session token this request carried, when it carried
    /// one — or, for a request authorized by a ticket, of the session that
    /// minted the ticket (`None` for a ticket no session minted).
    pub token_sha256: Option<String>,
}

/// An opaque capability proof carried from `droppen_auth::guard` to a
/// subsystem's handlers in request extensions.
///
/// Parameterized by a zero-sized marker `M` so each capability's grant has a
/// distinct Rust type in Axum's `Extensions` map and can never satisfy
/// [`AuthIdentity`] or another capability's extractor. Only code that can name
/// the inner proof type `T` reads it back via [`CapabilityGrant::get`].
pub struct CapabilityGrant<M> {
    proof: Arc<dyn Any + Send + Sync>,
    _marker: PhantomData<fn() -> M>,
}

impl<M> Clone for CapabilityGrant<M> {
    fn clone(&self) -> Self {
        Self {
            proof: Arc::clone(&self.proof),
            _marker: PhantomData,
        }
    }
}

impl<M> CapabilityGrant<M> {
    /// Wrap what the capability check proved.
    pub fn new<T: Any + Send + Sync>(proof: T) -> Self {
        Self {
            proof: Arc::new(proof),
            _marker: PhantomData,
        }
    }

    /// Borrow the inner proof, if it has type `T`.
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.proof.downcast_ref()
    }
}

/// Type marker distinguishing [`NotifyGrant`] in request extensions.
pub struct NotifyMarker;
/// Type marker distinguishing [`AgentsGrant`] in request extensions.
pub struct AgentsMarker;
/// Type marker distinguishing [`McpProxyGrant`] in request extensions.
pub struct McpProxyMarker;

/// What the notify capability proved about a request, carried from
/// `droppen_auth::guard` to notify handlers in request extensions.
pub type NotifyGrant = CapabilityGrant<NotifyMarker>;

/// What the local agent-bus capability proved about a request, carried from
/// `droppen_auth::guard` to `/api/agents/*` handlers in request extensions.
pub type AgentsGrant = CapabilityGrant<AgentsMarker>;

/// What the loopback MCP proxy capability (`rhm1`) proved about a request,
/// carried from `droppen_auth::guard` to `/api/mcp-proxy/{id}` handlers in
/// request extensions.
pub type McpProxyGrant = CapabilityGrant<McpProxyMarker>;

/// Why `droppen_auth::guard` refused a loopback MCP proxy capability (`rhm1`):
/// the stable `error` code of the `401` it answers with, so a client can tell
/// a token to replace from an upstream that refused its own credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpProxyRefusal {
    /// Missing, malformed, forged, or minted for another instance or capability.
    Invalid,
    /// Past its expiry.
    Expired,
}

impl McpProxyRefusal {
    /// The `error` code of the refusal.
    pub fn code(self) -> &'static str {
        match self {
            Self::Invalid => "mcp_proxy_token_invalid",
            Self::Expired => "mcp_proxy_token_expired",
        }
    }
}
