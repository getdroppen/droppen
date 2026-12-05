//! Who a request is, as the authentication guard decided it.
//!
//! The type sits in the HTTP kit rather than with the guard (the server's `auth`)
//! because code that may not depend on the guard reads it too: the
//! desktop-window gate (`app_window`) asks whether a request's caller is
//! signed in. [`NotifyGrant`] sits here for the same reason: the guard inserts
//! it and notify reads it back, and neither may name the other.

use std::any::Any;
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

/// What the notify capability proved about a request, which the guard (the
/// server's `auth::guard`) carries to the notify handler in the request
/// extensions.
///
/// The one type the guard inserts for that capability: what it holds is
/// opaque to the guard, so whatever the capability's check proves stays
/// inside it and can never stand in the extensions as an [`AuthIdentity`] or
/// anything else a handler reads. Only code that can name the type it holds
/// reads it back ([`NotifyGrant::get`]).
#[derive(Clone)]
pub struct NotifyGrant(Arc<dyn Any + Send + Sync>);

impl NotifyGrant {
    /// A grant holding what the capability proved.
    pub fn new<T: Any + Send + Sync>(proof: T) -> Self {
        Self(Arc::new(proof))
    }

    /// What the grant holds, if it is a `T`.
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

/// What the local agent-bus capability proved about a request, carried from
/// `droppen_auth::guard` to `/api/agents/*` handlers in the request extensions.
///
/// Distinct from both [`AuthIdentity`] and [`NotifyGrant`] so a peer-messaging
/// token can never satisfy a user login check or a notification check.
#[derive(Clone)]
pub struct AgentsGrant(Arc<dyn Any + Send + Sync>);

impl AgentsGrant {
    /// A grant holding what the agent-bus capability proved.
    pub fn new<T: Any + Send + Sync>(proof: T) -> Self {
        Self(Arc::new(proof))
    }

    /// What the grant holds, if it is a `T`.
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

/// What the loopback MCP proxy capability (`rhm1`) proved about a request,
/// carried from `droppen_auth::guard` to `/api/mcp-proxy/{id}` handlers in the
/// request extensions.
///
/// Distinct from [`AuthIdentity`], [`NotifyGrant`], and [`AgentsGrant`] so an
/// MCP proxy token can never satisfy a user login check, a notification check,
/// or an agent-bus check.
#[derive(Clone)]
pub struct McpProxyGrant(Arc<dyn Any + Send + Sync>);

impl McpProxyGrant {
    /// A grant holding what the MCP proxy capability proved.
    pub fn new<T: Any + Send + Sync>(proof: T) -> Self {
        Self(Arc::new(proof))
    }

    /// What the grant holds, if it is a `T`.
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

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
