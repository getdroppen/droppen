//! Spawning supervised agent sessions and listing selectable logins.

use std::collections::BTreeMap;

use gotcha::{Json, State};

use droppen_accounts::store::AccountProvider;
use droppen_http::error::ApiError;
use droppen_http::extract::ApiJson;
use droppen_provider::receipts::Kind;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::{ScopeFilter, Source};

use crate::idempotent::{self, Begun, Key};
use crate::routes::{from_answer, to_answer, DriveState};

use super::super::store::{self, AgentAccount};
use super::super::token::AgentsCaller;
use super::approvals;
use super::resolve::{preferred_agent_name, validate_caller, validate_idempotency_key, AgentRequestCtx};
use super::start::{self, ui_default_model};
use super::types::{AgentAccountEntry, ListAgentAccountsResponse, StartAgentSessionBody, StartAgentSessionResponse, StartPermissionSource};

/// `POST /api/agents/sessions` — spawn a new owned session without escalating permissions.
pub async fn start_agent_session(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<StartAgentSessionBody>,
) -> Result<Json<StartAgentSessionResponse>, ApiError> {
    let drive = &state.drive;
    let AgentRequestCtx {
        sessions: owned_sessions,
        caller_summary,
        ..
    } = AgentRequestCtx::load(drive, &caller, ScopeFilter::Owned).await?;

    let source = body.source.unwrap_or_else(|| Source::parse("claude").expect("default claude source"));
    let checked = start::validate(
        drive,
        start::Ask {
            prompt_field: "initialPrompt",
            source,
            cwd: &body.cwd,
            prompt: &body.initial_prompt,
            acp_agent: body.acp_agent.as_deref(),
            title: body.title.as_deref(),
            model: body.model.as_deref(),
            effort: body.effort.as_deref(),
            permission: body.permission.as_deref(),
            account: body.account.as_ref().map(Option::as_deref),
            report_to: body.report_to.as_deref(),
        },
    )
    .await?;
    let caller_ref = caller.key();
    // Before a key is claimed or a slot taken: a refused start leaves nothing.
    approvals::check_start(drive, &caller_ref, &checked).await?;

    let idempotency_key = match body.idempotency_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_idempotency_key(raw)?),
        None => None,
    };
    let status_receipts = body.status_receipts.unwrap_or(true);
    let origin = |qid| start::Origin::Agent {
        caller,
        caller_summary,
        owned_sessions,
        qid,
    };

    let Some(key_raw) = idempotency_key else {
        // On a task of its own, as a start under a key is: an agent can take
        // minutes to start, and the session it starts for a caller that went
        // away meanwhile is started, and its first message run, all the same.
        return tokio::spawn(start::launch(drive.clone(), state.global.clone(), checked, status_receipts, origin(None)))
            .await
            .unwrap_or_else(|_| Err(ApiError::internal("failed to start the agent session")))
            .map(Json);
    };

    let fallback_cwd = checked.cwd.clone();
    let fallback_report_to = checked.report_to.clone().unwrap_or_else(|| caller_ref.clone());
    let fallback_title = checked.title.clone();
    let fallback_model = checked.model.clone();
    let fallback_effort = checked.effort.clone();
    let fallback_permission = checked.permission.clone();
    let namespaced = format!("agent-start:{caller_ref}:{key_raw}");
    let receipts = drive.injections.host.receipts().clone();
    let claim_key = Key {
        id: &namespaced,
        kind: Kind::NewSession,
        source,
        session: None,
    };
    let answer = match idempotent::begin(&receipts, claim_key, |_| false).await? {
        Begun::Replay(answer) => idempotent::duplicate(answer),
        Begun::Owned { qid } => {
            let (drive, global) = (drive.clone(), state.global.clone());
            let work = async move {
                let started = start::launch(drive, global, checked, status_receipts, origin(Some(qid))).await?;
                let id = started.id.clone();
                Ok((to_answer(&started)?, Some(id)))
            };
            idempotent::settle(receipts, namespaced, work).await?
        }
    };
    if let Ok(parsed) = serde_json::from_value::<StartAgentSessionResponse>(answer.clone()) {
        return Ok(Json(parsed));
    }
    // Crash recovery: if a mid-flight process died after the provider launched
    // the session, `idempotent::stranded_answer` replays a minimal
    // `NewSessionResult { id, duplicate }` shape. Reconstruct the full response
    // rather than failing with 500.
    if let Ok(recovered) = serde_json::from_value::<crate::routes::NewSessionResult>(answer.clone()) {
        let meta = store::get_meta(&drive.paths, source, &recovered.id);
        let summary = drive.transcripts.find_summary(&drive.paths, source, &recovered.id).await;
        let session_ref = key_of(source, &recovered.id);
        let title = summary
            .as_ref()
            .map(|s| s.title.clone())
            .filter(|t| !t.trim().is_empty())
            .or(fallback_title);
        let stored_names = droppen_sessions::agent_names::get(&drive.paths, source, &recovered.id);
        return Ok(Json(StartAgentSessionResponse {
            session_ref,
            source,
            id: recovered.id,
            agent_name: preferred_agent_name(summary.as_ref(), meta.as_ref(), stored_names.as_ref()),
            title,
            cwd: summary
                .as_ref()
                .and_then(|s| s.cwd.0.clone())
                .or_else(|| meta.as_ref().and_then(|m| m.cwd.clone()))
                .unwrap_or(fallback_cwd),
            git_branch: summary.and_then(|s| s.git_branch.0),
            account: meta.as_ref().and_then(|m| m.account.clone()),
            model: fallback_model,
            effort: fallback_effort,
            choice_confirmed: false,
            model_confirmed: false,
            permission: meta.as_ref().and_then(|m| m.permission.clone()).or_else(|| fallback_permission.clone()),
            permission_source: StartPermissionSource::from_meta(
                meta.as_ref().and_then(|m| m.permission_source.as_deref()),
                fallback_permission.is_some(),
            ),
            created_by: meta.as_ref().map(|m| m.created_by.clone()).unwrap_or(caller_ref),
            report_to: meta.as_ref().map(|m| m.report_to.clone()).unwrap_or(fallback_report_to),
            duplicate: true,
        }));
    }
    from_answer(answer).map(Json)
}

/// `GET /api/agents/accounts` — the stored logins `start_session` can name, by id and name only.
pub async fn list_agent_accounts(State(state): State<DriveState>, caller: AgentsCaller) -> Result<Json<ListAgentAccountsResponse>, ApiError> {
    let drive = &state.drive;
    validate_caller(drive, &caller, None).await?;
    let stored = drive.accounts.list().await;
    let mut defaults = BTreeMap::new();
    for provider in [AccountProvider::Claude, AccountProvider::Codex, AccountProvider::Agy] {
        let model = ui_default_model(drive, provider.source()).await;
        let start = droppen_accounts::rotation::start_for(&drive.accounts, &drive.quota, provider, model.as_deref()).await;
        if let Some(id) = start.account_id.0 {
            let name = stored
                .iter()
                .find(|account| account.id == id)
                .map_or_else(|| id.clone(), |account| account.label.clone());
            defaults.insert(provider.source().as_str().to_string(), AgentAccount { id: Some(id), name });
        }
    }
    let accounts = stored
        .into_iter()
        .map(|account| AgentAccountEntry {
            id: account.id,
            name: account.label,
            provider: account.provider,
            kind: account.kind,
        })
        .collect();
    Ok(Json(ListAgentAccountsResponse { accounts, defaults }))
}
