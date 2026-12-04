//! HTTP routes for instance-scoped extra MCP server management
//! (`/api/mcp-servers*`).
//!
//! Security properties enforced here:
//! * **No credential echo**: `GET /api/mcp-servers` and `PUT /api/mcp-servers/{id}`
//!   return [`McpServerInfo`] containing `headerNames`, `envNames`, and
//!   query-masked URLs (`?key=[redacted]`) only. Devices on the cloud bridge
//!   receive `argsCount` instead of raw `args`.
//! * **Primary credentials only**: session notify tokens (`rhn1`), agent-bus
//!   tokens (`rha1`), MCP proxy tokens (`rhm1`), bridged plugin frames
//!   (`X-Rh-Plugin`), and `cloud:agent-sync` are refused with `403`. In
//!   `droppen-agent::bridge::ROUTES`, mutations and checks are classified
//!   `Posture` (admin device + 12 h fresh view) and list is `Use`.
//!   *Note on open mode (`auth.enabled = false`)*: as with `/api/acp/agents`,
//!   open mode disables authentication for unauthenticated loopback callers,
//!   meaning any local process can configure/check `stdio` MCP servers (scoped
//!   token `403` refusals are advisory in open mode).
//! * **HTTP check networking**: `POST /api/mcp-servers/{id}/check` allows
//!   loopback and private network endpoints (so self-hosted MCP servers work;
//!   only primary credentials / `Posture` can invoke it). Plain `http://` to a
//!   non-loopback host sends `Authorization` headers in cleartext.
//! * **Audit logging without secrets**: every create, update, delete, and check
//!   writes a row to `agent_audit_log` in `instance_db` (`mcp_server_create`,
//!   `mcp_server_update`, `mcp_server_delete`, `mcp_server_check`) containing
//!   metadata only (never header values, env values, URL query strings, raw
//!   args, or error text). These entries share `agent_audit_log`'s retention
//!   policy (10,000 rows / 30 days).

use std::sync::Arc;

use gotcha::axum::extract::{FromRef, FromRequestParts};
use gotcha::axum::http::request::Parts;
use gotcha::axum::http::{header, StatusCode};
use gotcha::{api, GotchaRouter, Json, State};

use droppen_auth::{is_scoped_capability_token, Auth};
use droppen_base::text::sha256_hex;
use droppen_base::time::now_ms;
use droppen_http::bridge::PluginCaller;
use droppen_http::error::{ApiError, Hinted};
use droppen_http::extract::{ApiJson, ApiPath};
use droppen_http::identity::{AgentsGrant, AuthIdentity, McpProxyGrant, NotifyGrant};
use droppen_http::SendResult;
use droppen_instance::db::NewAgentAudit;

use crate::Drive;

use super::check::check_server;
use super::redact::Redactor;
use super::store::{
    sanitize_url_for_log, McpServer, McpServerCheck, McpServerCheckState, McpServerInfo, McpServerList,
    McpServerUpdate, McpTransport, StoreError,
};

/// State slice used by `/api/mcp-servers*` routes.
#[derive(Clone)]
pub struct McpState {
    /// Application drive owning paths, auth, redaction host, and MCP store.
    pub drive: Arc<Drive>,
}
droppen_http::substate!(McpState);

/// Request caller metadata extracted for MCP server permission checks and audit
/// attribution. Annotated `#[api(skip)]` so it adds nothing to OpenAPI.
#[derive(Debug, Clone)]
pub struct McpCaller {
    identity: Option<AuthIdentity>,
    has_scoped_grant: bool,
    has_plugin_caller: bool,
    has_scoped_bearer: bool,
}

impl McpCaller {
    /// The primary user, for the tests.
    #[cfg(test)]
    pub(crate) fn primary() -> Self {
        Self {
            identity: Some(AuthIdentity {
                username: "ada".into(),
                token_sha256: Some("tok".into()),
            }),
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for McpCaller {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let identity = parts.extensions.get::<AuthIdentity>().cloned();
        let has_scoped_grant = parts.extensions.get::<AgentsGrant>().is_some()
            || parts.extensions.get::<NotifyGrant>().is_some()
            || parts.extensions.get::<McpProxyGrant>().is_some();
        let has_plugin_caller = parts.extensions.get::<PluginCaller>().is_some();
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
            has_plugin_caller,
            has_scoped_bearer,
        })
    }
}

impl McpCaller {
    /// Enforce that the caller holds a primary user credential (never a scoped
    /// session/agent token, bridged plugin frame, or `cloud:agent-sync`).
    fn require_primary(&self, auth: &Auth) -> Result<(), ApiError> {
        if self.has_scoped_grant || self.has_scoped_bearer {
            return Err(ApiError::refusal(
                StatusCode::FORBIDDEN,
                Hinted {
                    error: "primary_credential_required",
                    hint: "MCP server configuration requires a primary user credential, not a session or agent token",
                },
            ));
        }
        if self.has_plugin_caller {
            return Err(ApiError::refusal(
                StatusCode::FORBIDDEN,
                Hinted {
                    error: "plugin_forbidden",
                    hint: "plugins cannot manage MCP servers",
                },
            ));
        }
        if self.identity.as_ref().is_some_and(|id| id.username == "cloud:agent-sync") {
            return Err(ApiError::refusal(
                StatusCode::FORBIDDEN,
                Hinted {
                    error: "primary_credential_required",
                    hint: "MCP server configuration requires a primary user credential",
                },
            ));
        }
        if !auth.is_off() && self.identity.is_none() {
            return Err(ApiError::refusal(
                StatusCode::FORBIDDEN,
                Hinted {
                    error: "primary_credential_required",
                    hint: "MCP server configuration requires a primary user credential",
                },
            ));
        }
        Ok(())
    }

    /// Whether the caller arrived over the cloud bridge (`cloud:<device>`),
    /// which accesses `GET /api/mcp-servers` under the `Use` route class.
    fn is_cloud(&self) -> bool {
        self.identity
            .as_ref()
            .is_some_and(|id| id.username.starts_with("cloud:"))
    }

    /// Audit attribution string for `agent_audit_log.caller_ref`.
    fn audit_ref(&self) -> String {
        match &self.identity {
            Some(id) if id.username.contains(':') => id.username.clone(),
            Some(id) => format!("user:{}", id.username),
            None => "local:unauthenticated".to_string(),
        }
    }
}

/// Write a secret-free audit record for an MCP server create, update, or delete
/// into `instance_db`'s `agent_audit_log`.
fn record_mcp_audit(drive: &Drive, caller: &McpCaller, action: &str, server: &McpServer) {
    let caller_ref = caller.audit_ref();
    let target_ref = format!("mcp/{}", server.id);
    let header_names: Vec<&str> = server.headers.iter().map(|h| h.name.as_str()).collect();
    let env_names: Vec<&str> = server.env.iter().map(|v| v.key.as_str()).collect();

    let (summary, canonical) = match server.transport {
        McpTransport::Http => {
            let endpoint = sanitize_url_for_log(&server.url);
            let summary = format!(
                "{action} http MCP server {} (enabled={}, headers={}, agents={})",
                server.id,
                server.enabled,
                header_names.len(),
                server.agents.len()
            );
            let canonical = format!(
                "action={action}\nid={}\ntransport=http\nenabled={}\nendpoint={endpoint}\nheader_names={}\nagents={}\ntimeout_secs={:?}",
                server.id,
                server.enabled,
                header_names.join(","),
                server.agents.join(","),
                server.timeout_secs
            );
            (summary, canonical)
        }
        McpTransport::Stdio => {
            let summary = format!(
                "{action} stdio MCP server {} (enabled={}, command={}, args={}, env={}, agents={})",
                server.id,
                server.enabled,
                server.command,
                server.args.len(),
                env_names.len(),
                server.agents.len()
            );
            let canonical = format!(
                "action={action}\nid={}\ntransport=stdio\nenabled={}\ncommand={}\nargs_count={}\nenv_names={}\nagents={}\ntimeout_secs={:?}",
                server.id,
                server.enabled,
                server.command,
                server.args.len(),
                env_names.join(","),
                server.agents.join(","),
                server.timeout_secs
            );
            (summary, canonical)
        }
    };

    let digest = sha256_hex(canonical.as_bytes());
    let created_ms = now_ms();
    droppen_instance::db::at(drive.paths.instance_db()).record_agent_audit(&NewAgentAudit {
        created_ms,
        caller_ref: &caller_ref,
        action,
        target_ref: Some(&target_ref),
        request_id: None,
        summary: &summary,
        reason: None,
        content_sha256: &digest,
    });
    tracing::info!(
        caller = %caller_ref,
        action = %action,
        server_id = %server.id,
        transport = server.transport.as_str(),
        enabled = server.enabled,
        sha256 = %digest,
        "mcp: audit"
    );
}

/// Write a secret-free audit record for an active connectivity check
/// (`mcp_server_check`), recording only `id`, `transport`, and outcome `state`
/// (shared `agent_audit_log` retention: 10,000 rows / 30 days).
fn record_mcp_check_audit(drive: &Drive, caller: &McpCaller, server: &McpServer, check: &McpServerCheck) {
    let caller_ref = caller.audit_ref();
    let target_ref = format!("mcp/{}", server.id);
    let state = check_state_str(check.state);
    let summary = format!(
        "mcp_server_check {} MCP server {} (state={state})",
        server.transport.as_str(),
        server.id
    );
    let canonical = format!(
        "action=mcp_server_check\nid={}\ntransport={}\nstate={state}",
        server.id,
        server.transport.as_str()
    );
    let digest = sha256_hex(canonical.as_bytes());
    let created_ms = now_ms();
    droppen_instance::db::at(drive.paths.instance_db()).record_agent_audit(&NewAgentAudit {
        created_ms,
        caller_ref: &caller_ref,
        action: "mcp_server_check",
        target_ref: Some(&target_ref),
        request_id: None,
        summary: &summary,
        reason: None,
        content_sha256: &digest,
    });
    tracing::info!(
        caller = %caller_ref,
        action = "mcp_server_check",
        server_id = %server.id,
        transport = server.transport.as_str(),
        state = state,
        sha256 = %digest,
        "mcp: check audit"
    );
}

fn check_state_str(state: McpServerCheckState) -> &'static str {
    match state {
        McpServerCheckState::Ready => "ready",
        McpServerCheckState::AuthError => "auth_error",
        McpServerCheckState::Unreachable => "unreachable",
        McpServerCheckState::ProtocolError => "protocol_error",
        McpServerCheckState::Failed => "failed",
    }
}

/// List extra MCP servers configured for this instance. Returns header and
/// environment variable names and query-masked URLs only — never credential
/// values — and omits `lastCheck.error`. A device reaching this over the cloud
/// bridge (a `Use` route there) receives `argsCount` without the raw `args`.
#[api(
    id = "mcp_servers",
    group = "mcp",
    summary = "List extra MCP servers",
    responses(200 = "Configured extra MCP servers for this instance (header/env names and query-masked URLs only, never values)"),
    errors(403 = "Scoped session or agent token refused")
)]
pub async fn list_mcp_servers(
    State(state): State<McpState>,
    #[api(skip)] caller: McpCaller,
) -> Result<Json<McpServerList>, ApiError> {
    if caller.has_scoped_grant || caller.has_scoped_bearer || caller.has_plugin_caller {
        return Err(ApiError::refusal(
            StatusCode::FORBIDDEN,
            Hinted {
                error: "primary_credential_required",
                hint: "MCP server configuration requires a primary user credential, not a session or agent token",
            },
        ));
    }
    let is_cloud = caller.is_cloud();
    let servers = state
        .drive
        .mcp
        .store()
        .list()
        .iter()
        .map(|server| {
            if is_cloud {
                server.info_for_use()
            } else {
                server.info()
            }
        })
        .collect();
    Ok(Json(McpServerList { servers }))
}

/// Create or patch an extra MCP server for this instance.
///
/// Header values, environment values, and URL query values are write-only and
/// never echoed back (URL query values are masked in responses). Explicit
/// `null` on `url`, `headers`, or `env` returns `400`. Configuring `stdio` or
/// `http` MCP servers requires a primary user credential (session and agent
/// tokens receive `403`). In open mode (`auth.enabled = false`) any
/// unauthenticated loopback caller passes, as on `/api/acp/agents`: a local
/// process can then set up a `stdio` server, which runs a command of its
/// choosing as this server's user. A plain `http://` URL to a host other than
/// loopback sends the configured headers in cleartext. Every mutation is
/// recorded in `agent_audit_log` without credentials (retention shared with
/// the agent bus audit: 10,000 rows or 30 days). A device reaching this over
/// the cloud bridge receives `argsCount` without the raw `args`, as from the list.
#[api(
    id = "put_mcp_server",
    group = "mcp",
    summary = "Add or update an extra MCP server",
    responses(200 = "The MCP server as now configured (header/env names and query-masked URL only, never values)"),
    errors(
        400 = "Invalid id, transport, URL, headers, command, arguments, environment block, explicit null on credential fields, or timeout",
        403 = "Primary user credential required (session and agent tokens are refused)",
        409 = "Stored row uses an unrecognized format and cannot be safely overwritten"
    )
)]
pub async fn put_mcp_server(
    State(state): State<McpState>,
    #[api(skip)] caller: McpCaller,
    ApiPath(id): ApiPath<String>,
    ApiJson(body): ApiJson<McpServerUpdate>,
) -> Result<Json<McpServerInfo>, ApiError> {
    caller.require_primary(&state.drive.auth)?;
    // No process of the server starts while it changes ([`super::host`]).
    let _changing = state.drive.mcp.stdio().changing(&id).await;
    let before = state.drive.mcp.store().get(&id);
    let (saved, created) = state.drive.mcp.store().upsert(&id, &body).map_err(|err| match err {
        StoreError::Invalid(msg) => ApiError::bad_request(msg),
        StoreError::Conflict(msg) => ApiError::conflict(msg),
        StoreError::Internal(msg) => ApiError::internal(msg),
    })?;
    let _ = state.drive.mcp.refresh_secrets();
    let action = if created { "mcp_server_create" } else { "mcp_server_update" };
    record_mcp_audit(&state.drive, &caller, action, &saved);
    if let Some(agents) = attachment_change(before.as_ref(), Some(&saved)) {
        renew_in_background(&state, agents);
    }
    // A process started for the server as it was runs it as it was: it is
    // stopped, and its client starts one, as the server is now, when it finds
    // it gone. One that runs the server as it is goes on (a new name).
    if before.as_ref().is_some_and(|before| before.transport == McpTransport::Stdio) {
        let now = (saved.enabled && saved.transport == McpTransport::Stdio).then_some(&saved);
        state.drive.mcp.stdio().stop_server(&id, now);
    }
    Ok(Json(if caller.is_cloud() { saved.info_for_use() } else { saved.info() }))
}

/// Give `agents`' sessions their extra MCP servers anew, on a task of its
/// own: it waits for the spawn gate, which a session starting holds, and the
/// change it follows is saved already.
fn renew_in_background(state: &McpState, agents: Vec<String>) {
    let providers = state.drive.providers.clone();
    tokio::spawn(async move { providers.renew_extra_mcp(&agents).await });
}

/// The ACP agents whose sessions are given another set of extra MCP servers
/// once `before` has become `after` (`None`: no server), every agent when the
/// list is empty; `None` when no session's set changes. A changed URL, header
/// or timeout is not a change of set: the proxy reads them on every request.
fn attachment_change(before: Option<&McpServer>, after: Option<&McpServer>) -> Option<Vec<String>> {
    let attached = |server: &&McpServer| super::attach::attached(server);
    match (before.filter(attached), after.filter(attached)) {
        (None, None) => None,
        (Some(only), None) | (None, Some(only)) => Some(only.agents.clone()),
        (Some(before), Some(after)) if before.agents == after.agents => None,
        (Some(before), Some(after)) if before.agents.is_empty() || after.agents.is_empty() => Some(Vec::new()),
        (Some(before), Some(after)) => {
            let mut agents = before.agents.clone();
            agents.extend(after.agents.iter().filter(|agent| !before.agents.contains(agent)).cloned());
            Some(agents)
        }
    }
}

/// Remove an extra MCP server from this instance.
#[api(
    id = "delete_mcp_server",
    group = "mcp",
    summary = "Remove an extra MCP server",
    responses(200 = "The MCP server is removed"),
    errors(
        403 = "Primary user credential required (session and agent tokens are refused)",
        404 = "No such MCP server"
    )
)]
pub async fn delete_mcp_server(
    State(state): State<McpState>,
    #[api(skip)] caller: McpCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<SendResult>, ApiError> {
    caller.require_primary(&state.drive.auth)?;
    let _changing = state.drive.mcp.stdio().changing(&id).await;
    let removed = state
        .drive
        .mcp
        .store()
        .remove(&id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("no such MCP server"))?;
    let _ = state.drive.mcp.refresh_secrets();
    record_mcp_audit(&state.drive, &caller, "mcp_server_delete", &removed);
    if let Some(agents) = attachment_change(Some(&removed), None) {
        renew_in_background(&state, agents);
    }
    state.drive.mcp.stdio().stop_server(&id, None);
    Ok(Json(SendResult { accepted: true }))
}

/// Run an active read-only connectivity check (`initialize` + `tools/list`)
/// against a configured extra MCP server and record the redacted result.
///
/// A `stdio` check runs the configured command as this server's user, for at
/// most 30 seconds, and stops its whole process group afterwards. HTTP checks
/// reach loopback and private hosts too, so self-hosted servers work (only a
/// primary credential or a `Posture` device may call this route); plain
/// `http://` to a host other than loopback sends the configured headers in
/// cleartext. Records a secret-free `mcp_server_check` audit entry (id,
/// transport and state only; retention shared with the agent bus audit:
/// 10,000 rows or 30 days).
#[api(
    id = "check_mcp_server",
    group = "mcp",
    summary = "Check an extra MCP server",
    responses(200 = "Outcome of the check, with any diagnostic error redacted"),
    errors(
        403 = "Primary user credential required (session and agent tokens are refused)",
        404 = "No such MCP server"
    )
)]
pub async fn check_mcp_server(
    State(state): State<McpState>,
    #[api(skip)] caller: McpCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<McpServerCheck>, ApiError> {
    caller.require_primary(&state.drive.auth)?;
    let store = state.drive.mcp.store();
    let server = store
        .get(&id)
        .ok_or_else(|| ApiError::not_found("no such MCP server"))?;
    // Every stored credential once, at the start, this server's own as loaded
    // included: the check redacts many pieces against the one snapshot.
    let redactor = Redactor::of(state.drive.injections.host.known_secrets().into_iter().chain(server.secret_values()));
    let result = check_server(state.drive.mcp.http_for(&server.url), &server, move |text| redactor.redact(text)).await;
    store.record_check(&server, &result);
    record_mcp_check_audit(&state.drive, &caller, &server, &result);
    Ok(Json(result))
}

/// Read the last connectivity check of a configured extra MCP server in full,
/// including its redacted diagnostic error when not ready.
#[api(
    id = "last_mcp_server_check",
    group = "mcp",
    summary = "The last check of an extra MCP server",
    responses(200 = "The server's last check, redacted error included"),
    errors(
        403 = "Primary user credential required (session and agent tokens are refused)",
        404 = "No such MCP server, or it has not been checked"
    )
)]
pub async fn last_mcp_server_check(
    State(state): State<McpState>,
    #[api(skip)] caller: McpCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<McpServerCheck>, ApiError> {
    caller.require_primary(&state.drive.auth)?;
    let server = state
        .drive
        .mcp
        .store()
        .get(&id)
        .ok_or_else(|| ApiError::not_found("no such MCP server"))?;
    server
        .last_check
        .map(Json)
        .ok_or_else(|| ApiError::not_found("this MCP server has not been checked"))
}

impl McpState {
    /// Register `/api/mcp-servers*` management routes and the
    /// `/api/mcp-proxy/{id}` loopback proxy routes on `router`. The proxy's
    /// handlers carry no `#[api]`, so like `/api/agents/*` they stay out of
    /// the OpenAPI document.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        McpState: FromRef<S>,
    {
        router
            .get("/api/mcp-servers", list_mcp_servers)
            .put("/api/mcp-servers/{id}", put_mcp_server)
            .delete("/api/mcp-servers/{id}", delete_mcp_server)
            .post("/api/mcp-servers/{id}/check", check_mcp_server)
            .get("/api/mcp-servers/{id}/check", last_mcp_server_check)
            .route(
                "/api/mcp-proxy/{id}",
                gotcha::post(super::proxy::proxy_post)
                    .layer(gotcha::axum::extract::DefaultBodyLimit::max(super::proxy::MAX_PROXY_REQUEST_BYTES)),
            )
            .delete("/api/mcp-proxy/{id}", super::proxy::proxy_delete)
            .get("/api/mcp-proxy/{id}", super::proxy::proxy_get)
            .post("/api/mcp-proxy/{id}/token", super::proxy::renew_token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppen_auth::{AgentsCredential, Auth, McpProxyCredential, NotifyCredential};
    use droppen_http::identity::McpProxyRefusal;
    use droppen_http::config::AuthSettings;
    use droppen_instance::instance::InstanceDirs;
    use droppen_instance::paths::Paths;
    use gotcha::axum::http::{HeaderMap, Method};

    struct NoNotify;
    impl NotifyCredential for NoNotify {
        fn is_notify_request(&self, _: &Method, _: &str) -> bool {
            false
        }
        fn caller<'a>(
            &'a self,
            _: &'a Paths,
            _: &'a str,
            _: &'a HeaderMap,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<NotifyGrant>> + Send + 'a>> {
            Box::pin(async { None })
        }
    }

    struct NoAgents;
    impl AgentsCredential for NoAgents {
        fn is_agents_request(&self, _: &Method, _: &str) -> bool {
            false
        }
        fn caller<'a>(
            &'a self,
            _: &'a Paths,
            _: &'a str,
            _: &'a HeaderMap,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<AgentsGrant>> + Send + 'a>> {
            Box::pin(async { None })
        }
    }

    struct NoMcpProxy;
    impl McpProxyCredential for NoMcpProxy {
        fn is_mcp_proxy_request(&self, _: &Method, _: &str) -> bool {
            false
        }
        fn caller<'a>(
            &'a self,
            _: &'a Paths,
            _: &'a str,
            _: &'a HeaderMap,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<McpProxyGrant, McpProxyRefusal>> + Send + 'a>> {
            Box::pin(async { Err(McpProxyRefusal::Invalid) })
        }
    }

    fn auth(disabled: bool) -> (tempfile::TempDir, Arc<Auth>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(dir.path().to_path_buf(), "unittest");
        let instance = InstanceDirs::new(&paths.data_dir(), "unittest").expect("instance");
        let auth = Auth::new(
            &paths,
            &instance,
            &AuthSettings::default(),
            disabled,
            Arc::new(NoNotify),
            Arc::new(NoAgents),
            Arc::new(NoMcpProxy),
        );
        (dir, auth)
    }

    #[test]
    fn require_primary_refuses_scoped_grants_plugins_agent_sync_and_missing_identity() {
        let (_dir, guarded) = auth(false);
        let (_dir2, open) = auth(true);

        let user = McpCaller {
            identity: Some(AuthIdentity {
                username: "ada".into(),
                token_sha256: Some("abc".into()),
            }),
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };
        assert!(user.require_primary(&guarded).is_ok());
        assert_eq!(user.audit_ref(), "user:ada");

        let owner = McpCaller {
            identity: Some(AuthIdentity {
                username: droppen_auth::LOCAL_OWNER.into(),
                token_sha256: Some("def".into()),
            }),
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };
        assert!(owner.require_primary(&guarded).is_ok());
        assert_eq!(owner.audit_ref(), "local:owner");

        let scoped_grant = McpCaller {
            identity: None,
            has_scoped_grant: true,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };
        assert_eq!(scoped_grant.require_primary(&guarded).unwrap_err().status(), StatusCode::FORBIDDEN);
        assert_eq!(scoped_grant.require_primary(&open).unwrap_err().status(), StatusCode::FORBIDDEN);

        let scoped_bearer = McpCaller {
            identity: None,
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: true,
        };
        assert_eq!(scoped_bearer.require_primary(&guarded).unwrap_err().status(), StatusCode::FORBIDDEN);
        assert_eq!(scoped_bearer.require_primary(&open).unwrap_err().status(), StatusCode::FORBIDDEN);

        let plugin = McpCaller {
            identity: Some(AuthIdentity {
                username: "cloud:d-1".into(),
                token_sha256: None,
            }),
            has_scoped_grant: false,
            has_plugin_caller: true,
            has_scoped_bearer: false,
        };
        assert_eq!(plugin.require_primary(&guarded).unwrap_err().status(), StatusCode::FORBIDDEN);
        assert_eq!(plugin.require_primary(&open).unwrap_err().status(), StatusCode::FORBIDDEN);

        let agent_sync = McpCaller {
            identity: Some(AuthIdentity {
                username: "cloud:agent-sync".into(),
                token_sha256: None,
            }),
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };
        assert_eq!(agent_sync.require_primary(&guarded).unwrap_err().status(), StatusCode::FORBIDDEN);

        let anon = McpCaller {
            identity: None,
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };
        assert_eq!(anon.require_primary(&guarded).unwrap_err().status(), StatusCode::FORBIDDEN);
        assert!(anon.require_primary(&open).is_ok());
    }

    /// Direct handler-level defense-in-depth test (bypassing `droppen_auth::guard`):
    /// every mutation/check handler refuses scoped grants, scoped bearers,
    /// plugins, `cloud:agent-sync`, and missing identity with `403`, and
    /// `list_mcp_servers` strips `args` (keeping `argsCount`) for `cloud:` callers.
    #[tokio::test]
    async fn handlers_enforce_primary_credentials_directly_without_guard_and_filter_use_args() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: drive.clone() };

        let primary = McpCaller {
            identity: Some(AuthIdentity {
                username: "ada".into(),
                token_sha256: Some("tok".into()),
            }),
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };
        let scoped = McpCaller {
            identity: None,
            has_scoped_grant: true,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };
        let cloud_use = McpCaller {
            identity: Some(AuthIdentity {
                username: "cloud:dev-1".into(),
                token_sha256: None,
            }),
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };
        let agent_sync = McpCaller {
            identity: Some(AuthIdentity {
                username: "cloud:agent-sync".into(),
                token_sha256: None,
            }),
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };

        // Primary creates a stdio server with args.
        let body = McpServerUpdate {
            transport: Some(McpTransport::Stdio).into(),
            command: Some("example-bin".into()).into(),
            args: Some(vec!["--token".into(), "example-arg-aaaaaaaa".into()]).into(),
            ..Default::default()
        };
        let created = put_mcp_server(
            State(state.clone()),
            primary.clone(),
            ApiPath("example-stdio".into()),
            ApiJson(body.clone()),
        )
        .await
        .expect("primary put ok")
        .0;
        assert_eq!(created.args.0.as_ref().map(Vec::len), Some(2));
        assert_eq!(created.args_count.0, Some(2));

        // Scoped caller directly invoking EVERY handler gets 403 even without guard.
        assert_eq!(
            list_mcp_servers(State(state.clone()), scoped.clone()).await.unwrap_err().status(),
            StatusCode::FORBIDDEN
        );
        for bad in [scoped.clone(), agent_sync.clone()] {
            assert_eq!(
                put_mcp_server(State(state.clone()), bad.clone(), ApiPath("example-stdio".into()), ApiJson(body.clone()))
                    .await
                    .unwrap_err()
                    .status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                delete_mcp_server(State(state.clone()), bad.clone(), ApiPath("example-stdio".into()))
                    .await
                    .unwrap_err()
                    .status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                check_mcp_server(State(state.clone()), bad.clone(), ApiPath("example-stdio".into()))
                    .await
                    .unwrap_err()
                    .status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                last_mcp_server_check(State(state.clone()), bad, ApiPath("example-stdio".into()))
                    .await
                    .unwrap_err()
                    .status(),
                StatusCode::FORBIDDEN
            );
        }

        // Primary list keeps args + argsCount; Use-class cloud caller gets argsCount only (args omitted).
        let primary_list = list_mcp_servers(State(state.clone()), primary).await.expect("primary list").0;
        assert_eq!(primary_list.servers[0].args.0.as_ref().map(Vec::len), Some(2));
        assert_eq!(primary_list.servers[0].args_count.0, Some(2));

        let cloud_list = list_mcp_servers(State(state.clone()), cloud_use.clone()).await.expect("cloud list").0;
        assert_eq!(cloud_list.servers[0].args.0, None, "cloud Use device must not receive raw args");
        assert_eq!(cloud_list.servers[0].args_count.0, Some(2));

        // L-c: nor does a cloud device's own PUT echo them.
        let cloud_put = put_mcp_server(State(state), cloud_use, ApiPath("example-stdio".into()), ApiJson(body))
            .await
            .expect("cloud put ok")
            .0;
        assert_eq!(cloud_put.args.0, None, "a PUT over the cloud bridge must not echo raw args");
        assert_eq!(cloud_put.args_count.0, Some(2));
    }

    /// #785 r6: the check route checks a server on this computer by the
    /// client with no proxy, though the environment names one, as its client
    /// would not reach it and would hand the proxy its credentials.
    #[tokio::test]
    async fn the_check_route_reaches_a_server_on_this_computer_without_the_proxy() {
        use crate::mcp::behind_a_proxy;
        use crate::mcp::store::McpHeaderInput;
        if let Some(seen) = behind_a_proxy::rerun("mcp::routes::tests::the_check_route_reaches_a_server_on_this_computer_without_the_proxy") {
            assert!(
                seen.iter().all(|request| !request.contains("127.0.0.1") && !request.contains("eeeeeeee")),
                "nothing for this computer reached the proxy: {seen:?}"
            );
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: drive.clone() };
        let primary = McpCaller {
            identity: Some(AuthIdentity {
                username: "ada".into(),
                token_sha256: Some("tok".into()),
            }),
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };
        let body = McpServerUpdate {
            transport: Some(McpTransport::Http).into(),
            url: Some(behind_a_proxy::example_server().await).into(),
            headers: Some(vec![McpHeaderInput {
                name: "Authorization".into(),
                value: "Bearer example-route-eeeeeeee".into(),
            }])
            .into(),
            ..Default::default()
        };
        put_mcp_server(State(state.clone()), primary.clone(), ApiPath("example-memory".into()), ApiJson(body))
            .await
            .expect("stored");
        let checked = check_mcp_server(State(state), primary, ApiPath("example-memory".into())).await.expect("checked").0;
        assert_eq!(checked.state, McpServerCheckState::Ready, "{checked:?}");
        behind_a_proxy::done();
    }

    #[test]
    fn only_a_change_of_what_sessions_are_given_renews_them() {
        let server = |enabled: bool, transport: McpTransport, agents: &[&str]| McpServer {
            id: "example-memory".into(),
            name: "example-memory".into(),
            enabled,
            transport,
            agents: agents.iter().map(|agent| (*agent).to_string()).collect(),
            url: "https://mcp.example.test/mcp".into(),
            headers: Vec::new(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            timeout_secs: None,
            last_check: None,
            generation: "gen-1".into(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let on = server(true, McpTransport::Http, &[]);
        let off = server(false, McpTransport::Http, &[]);
        let only_a = server(true, McpTransport::Http, &["agent-a"]);
        let only_b = server(true, McpTransport::Http, &["agent-b"]);
        let local = server(true, McpTransport::Stdio, &[]);

        assert_eq!(attachment_change(None, Some(&on)), Some(vec![]), "created: every agent");
        assert_eq!(attachment_change(Some(&on), None), Some(vec![]), "deleted: every agent");
        assert_eq!(attachment_change(Some(&on), Some(&off)), Some(vec![]), "disabled");
        assert_eq!(attachment_change(Some(&off), Some(&off)), None);
        assert_eq!(attachment_change(None, Some(&only_a)), Some(vec!["agent-a".to_string()]));
        assert_eq!(
            attachment_change(Some(&only_a), Some(&only_b)),
            Some(vec!["agent-a".to_string(), "agent-b".to_string()]),
            "both the agent that loses it and the one that gains it"
        );
        assert_eq!(attachment_change(Some(&only_a), Some(&on)), Some(vec![]));
        let mut moved = on.clone();
        moved.url = "https://other.example.test/mcp".into();
        assert_eq!(attachment_change(Some(&on), Some(&moved)), None, "a new URL is picked up by the proxy");
        assert_eq!(attachment_change(None, Some(&local)), Some(vec![]), "a stdio server is attached too");
        assert_eq!(
            attachment_change(Some(&local), Some(&on)),
            None,
            "the same bridge reaches it over either transport: the proxy follows"
        );
    }

    /// r1 M4: a change or a removal of a server waits while a process of it
    /// starts (which holds the server, as here), so the start reads the
    /// server either before the change or after it, never in between.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_change_waits_for_a_start_in_progress() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: drive.clone() };
        let script = crate::mcp::host::test_server::write(dir.path());
        let create = McpServerUpdate {
            transport: Some(McpTransport::Stdio).into(),
            command: Some(script.to_string_lossy().into_owned()).into(),
            ..Default::default()
        };
        put_mcp_server(State(state.clone()), McpCaller::primary(), ApiPath("example-local".into()), ApiJson(create)).await.expect("created");
        let name = drive.mcp.store().get("example-local").expect("server").name;

        let starting = drive.mcp.stdio().changing("example-local").await;
        let rename = McpServerUpdate { name: Some("Renamed".into()).into(), ..Default::default() };
        let change = tokio::spawn(put_mcp_server(State(state.clone()), McpCaller::primary(), ApiPath("example-local".into()), ApiJson(rename)));
        let removal = tokio::spawn(delete_mcp_server(State(state.clone()), McpCaller::primary(), ApiPath("example-local".into())));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!change.is_finished() && !removal.is_finished(), "both wait");
        assert_eq!(drive.mcp.store().get("example-local").expect("server").name, name, "nothing changed yet");
        drop(starting);
        change.await.expect("joined").expect("changed");
        removal.await.expect("joined").expect("removed");
        assert!(drive.mcp.store().get("example-local").is_none());
    }

    /// A hosted process runs the server as it was started: a change of what
    /// it runs (command, arguments, environment), disabling it or removing it
    /// ends its processes; a new name does not.
    #[cfg(unix)]
    #[tokio::test]
    async fn changing_what_a_stdio_server_runs_ends_its_processes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_paths, drive) = crate::fake::drive(dir.path());
        let state = McpState { drive: drive.clone() };
        let primary = McpCaller {
            identity: Some(AuthIdentity {
                username: "ada".into(),
                token_sha256: Some("tok".into()),
            }),
            has_scoped_grant: false,
            has_plugin_caller: false,
            has_scoped_bearer: false,
        };
        let script = crate::mcp::host::test_server::write(dir.path());
        let put = |body: McpServerUpdate| put_mcp_server(State(state.clone()), primary.clone(), ApiPath("example-local".into()), ApiJson(body));
        put(McpServerUpdate {
            transport: Some(McpTransport::Stdio).into(),
            command: Some(script.to_string_lossy().into_owned()).into(),
            env: Some("EXAMPLE_TOKEN=example-route-aaaaaaaa".into()).into(),
            ..Default::default()
        })
        .await
        .expect("created");
        let lease = crate::mcp::lease::Lease::new(&drive.paths, droppen_sessions::Source::Acp, "sess-1");
        let hosts = drive.mcp.stdio();
        let start = || async {
            let server = drive.mcp.store().get("example-local").expect("server");
            hosts.start(&server, || drive.mcp.store().get("example-local"), "acp/sess-1", lease.nonce()).await.expect("started")
        };
        // Stopped at once for its clients; gone once its group is.
        let ended = |one: std::sync::Arc<crate::mcp::host::Hosted>| async move {
            assert!(hosts.get(one.sid()).is_none(), "stopped");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while hosts.len() > 0 {
                assert!(std::time::Instant::now() < deadline, "its group to go");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };

        let one = start().await;
        put(McpServerUpdate { name: Some("Renamed".into()).into(), ..Default::default() }).await.expect("renamed");
        assert!(hosts.get(one.sid()).is_some(), "a new name runs the same");
        put(McpServerUpdate { env: Some("EXAMPLE_TOKEN=example-route-bbbbbbbb".into()).into(), ..Default::default() })
            .await
            .expect("new environment");
        ended(one).await;

        let one = start().await;
        put(McpServerUpdate { enabled: Some(false).into(), ..Default::default() }).await.expect("disabled");
        ended(one).await;

        put(McpServerUpdate { enabled: Some(true).into(), ..Default::default() }).await.expect("enabled");
        let one = start().await;
        delete_mcp_server(State(state.clone()), primary.clone(), ApiPath("example-local".into())).await.expect("removed");
        ended(one).await;
    }
}
