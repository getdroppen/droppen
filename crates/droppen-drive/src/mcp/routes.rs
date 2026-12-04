//! HTTP routes for instance-scoped extra MCP server management
//! (`/api/mcp-servers*`).
//!
//! Security properties enforced here:
//! * **No credential echo**: `GET /api/mcp-servers` and `PUT /api/mcp-servers/{id}`
//!   return [`McpServerInfo`] containing `headerNames` / `envNames` only.
//! * **Primary credentials only**: session notify tokens (`rhn1`), agent-bus
//!   tokens (`rha1`), MCP proxy tokens (`rhm1`), bridged plugin frames
//!   (`X-Rh-Plugin`), and `cloud:agent-sync` are refused with `403`. In
//!   `droppen-agent::bridge::ROUTES`, mutations and checks are classified
//!   `Posture` (admin device + 12 h fresh view) and list is `Use`.
//! * **Audit logging without secrets**: every create, update, and delete writes
//!   a row to `agent_audit_log` in `instance_db` containing metadata only
//!   (never header values, env values, URL query strings, or raw args).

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
use droppen_http::identity::{AgentsGrant, AuthIdentity, NotifyGrant};
use droppen_http::SendResult;
use droppen_instance::db::NewAgentAudit;

use crate::Drive;

use super::check::check_server;
use super::store::{
    sanitize_url_for_log, McpServer, McpServerCheck, McpServerInfo, McpServerList, McpServerUpdate, McpTransport,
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

impl<S: Send + Sync> FromRequestParts<S> for McpCaller {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let identity = parts.extensions.get::<AuthIdentity>().cloned();
        let has_scoped_grant =
            parts.extensions.get::<AgentsGrant>().is_some() || parts.extensions.get::<NotifyGrant>().is_some();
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

/// List extra MCP servers configured for this instance. Returns header and
/// environment variable names only — never values — and omits `lastCheck.error`.
#[api(
    id = "mcp_servers",
    group = "mcp",
    summary = "List extra MCP servers",
    responses(200 = "Configured extra MCP servers for this instance (header and env names only, never values)"),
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
    let servers = state
        .drive
        .mcp
        .store()
        .list()
        .iter()
        .map(McpServer::info)
        .collect();
    Ok(Json(McpServerList { servers }))
}

/// Create or patch an extra MCP server for this instance.
///
/// Header and environment values are write-only and never echoed back.
/// Configuring `stdio` or `http` MCP servers requires a primary user
/// credential (session and agent tokens receive `403`), and every mutation is
/// recorded in the instance audit log without credentials.
#[api(
    id = "put_mcp_server",
    group = "mcp",
    summary = "Add or update an extra MCP server",
    responses(200 = "The MCP server as now configured (header and env names only, never values)"),
    errors(
        400 = "Invalid id, transport, URL, headers, command, arguments, environment block, or timeout",
        403 = "Primary user credential required (session and agent tokens are refused)"
    )
)]
pub async fn put_mcp_server(
    State(state): State<McpState>,
    #[api(skip)] caller: McpCaller,
    ApiPath(id): ApiPath<String>,
    ApiJson(body): ApiJson<McpServerUpdate>,
) -> Result<Json<McpServerInfo>, ApiError> {
    caller.require_primary(&state.drive.auth)?;
    let (saved, created) = state
        .drive
        .mcp
        .store()
        .upsert(&id, &body)
        .map_err(ApiError::bad_request)?;
    let action = if created { "mcp_server_create" } else { "mcp_server_update" };
    record_mcp_audit(&state.drive, &caller, action, &saved);
    Ok(Json(saved.info()))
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
    let removed = state
        .drive
        .mcp
        .store()
        .remove(&id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("no such MCP server"))?;
    record_mcp_audit(&state.drive, &caller, "mcp_server_delete", &removed);
    Ok(Json(SendResult { accepted: true }))
}

/// Run an active read-only connectivity check (`initialize` + `tools/list`)
/// against a configured extra MCP server and record the redacted result.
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
    let host = state.drive.injections.host.clone();
    let extra_secrets = server.secret_values();
    let redact = |text: &str| {
        // Scrub the snapshot of secrets sent during this check first (longest
        // first, including bare bearer tokens), then pass through `host.redact`
        // for all other instance MCP/account credentials and `sk-…` patterns.
        let variants: Vec<&str> = extra_secrets
            .iter()
            .flat_map(|value| droppen_base::process_env::credential_variants(value))
            .collect();
        let after_snapshot = droppen_base::process_env::redact_values(text, variants);
        host.redact(&after_snapshot)
    };
    let result = check_server(state.drive.mcp.http(), &server, redact).await;
    store.record_check(&server, &result);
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
    /// Register `/api/mcp-servers*` routes on `router`.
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppen_auth::{AgentsCredential, Auth, NotifyCredential};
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
}
