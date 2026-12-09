//! The three route-scoped loopback capabilities ([`droppen_auth::LoopbackCredentials`]),
//! each answered by the subsystem that owns its token.

use std::sync::Arc;

use droppen_instance::paths::Paths;

/// Wire all three route-scoped loopback capabilities into [`droppen_auth::Auth`].
pub(crate) fn loopback_credentials() -> droppen_auth::LoopbackCredentials {
    droppen_auth::LoopbackCredentials {
        notify: Arc::new(NotifyTokens),
        agents: Arc::new(AgentsTokens),
        mcp_proxy: Arc::new(McpProxyTokens),
    }
}

struct NotifyTokens;
impl droppen_auth::CapabilityCredential<Option<droppen_http::identity::NotifyGrant>> for NotifyTokens {
    fn matches(&self, method: &gotcha::axum::http::Method, path: &str) -> bool {
        droppen_notify::notify::is_notify_request(method, path)
    }

    fn verify<'a>(
        &'a self,
        paths: &'a Paths,
        instance: &'a str,
        headers: &'a gotcha::axum::http::HeaderMap,
    ) -> futures_util::future::BoxFuture<'a, Option<droppen_http::identity::NotifyGrant>> {
        Box::pin(async move {
            droppen_notify::notify::caller(paths, instance, headers)
                .await
                .map(droppen_http::identity::NotifyGrant::new)
        })
    }
}

struct AgentsTokens;
impl droppen_auth::CapabilityCredential<Option<droppen_http::identity::AgentsGrant>> for AgentsTokens {
    fn matches(&self, method: &gotcha::axum::http::Method, path: &str) -> bool {
        droppen_drive::agents::is_agents_request(method, path)
    }

    fn verify<'a>(
        &'a self,
        paths: &'a Paths,
        instance: &'a str,
        headers: &'a gotcha::axum::http::HeaderMap,
    ) -> futures_util::future::BoxFuture<'a, Option<droppen_http::identity::AgentsGrant>> {
        Box::pin(async move {
            droppen_drive::agents::caller(paths, instance, headers)
                .await
                .map(droppen_http::identity::AgentsGrant::new)
        })
    }
}

struct McpProxyTokens;
impl droppen_auth::CapabilityCredential<Result<droppen_http::identity::McpProxyGrant, droppen_http::identity::McpProxyRefusal>>
    for McpProxyTokens
{
    fn matches(&self, method: &gotcha::axum::http::Method, path: &str) -> bool {
        droppen_drive::mcp::is_mcp_proxy_request(method, path)
    }

    fn verify<'a>(
        &'a self,
        paths: &'a Paths,
        instance: &'a str,
        headers: &'a gotcha::axum::http::HeaderMap,
    ) -> futures_util::future::BoxFuture<'a, Result<droppen_http::identity::McpProxyGrant, droppen_http::identity::McpProxyRefusal>> {
        Box::pin(async move {
            droppen_drive::mcp::proxy_caller(paths, instance, headers)
                .await
                .map(droppen_http::identity::McpProxyGrant::new)
        })
    }

    fn is_renewal(&self, method: &gotcha::axum::http::Method, path: &str) -> bool {
        droppen_drive::mcp::is_mcp_proxy_renewal(method, path)
    }

    fn verify_renewal<'a>(
        &'a self,
        paths: &'a Paths,
        instance: &'a str,
        headers: &'a gotcha::axum::http::HeaderMap,
    ) -> futures_util::future::BoxFuture<'a, Result<droppen_http::identity::McpProxyGrant, droppen_http::identity::McpProxyRefusal>> {
        Box::pin(async move {
            droppen_drive::mcp::proxy_renewal_caller(paths, instance, headers)
                .await
                .map(droppen_http::identity::McpProxyGrant::new)
        })
    }
}
