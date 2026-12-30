//! Listing and answering pending permission prompts and user questions across owned sessions.

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use gotcha::axum::http::StatusCode;
use gotcha::{Json, State};

use droppen_accounts::rest::iso_ms;
use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiQuery};
use droppen_provider::questions;
use droppen_provider::{PermissionReply, Reply};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::delivery::{PermissionOptionKind, PermissionState, QuestionState};
use droppen_sessions::{ScopeFilter, SessionSummary, Source};

use crate::routes::{already_settled, permission_already_settled, DriveState};

use super::super::store::{self, AuditAction};
use super::super::token::AgentsCaller;
use super::approvals::{self, Answer, Prompt};
use super::resolve::{
    is_chat, is_chat_path, observe_owned_names, preferred_agent_name, resolve_target, sender_display_name, validate_reason, AgentRequestCtx,
    ResolvedTarget,
};
use super::types::{
    AnswerAgentPermissionBody, AnswerAgentPermissionResponse, AnswerAgentQuestionBody, AnswerAgentQuestionResponse, ListPendingQuery,
    ListPendingResponse, PendingAgentPermission, PendingAgentQuestion,
};

/// `GET /api/agents/pending` — list pending permission prompts and questions across owned sessions.
pub async fn list_pending(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiQuery(query): ApiQuery<ListPendingQuery>,
) -> Result<Json<ListPendingResponse>, ApiError> {
    let drive = &state.drive;
    let AgentRequestCtx {
        scope,
        sessions: owned_sessions,
        ..
    } = AgentRequestCtx::load(drive, &caller, ScopeFilter::Owned).await?;

    let eligible: Vec<&SessionSummary> = owned_sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);

    let resolved_target = match query.target.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(target) => Some(resolve_target(drive, target, scope, &eligible, &all_meta).await?),
        None => None,
    };
    let target_filter = resolved_target.as_ref().map(|resolved| (resolved.source(), resolved.id().to_string()));

    let cwd_prefix = query.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty());

    // Build lookup by session id for all owned non-chat sessions (plus fresh residents in agent-meta).
    struct SessionCtx {
        source: Source,
        id: String,
        agent_name: Option<String>,
        title: String,
        cwd: Option<String>,
    }

    observe_owned_names(drive, &eligible, &all_meta);
    let all_names = droppen_sessions::agent_names::all(&drive.paths);

    let mut by_id: HashMap<String, SessionCtx> = HashMap::new();
    for s in &eligible {
        let k = key_of(s.source, &s.id);
        let meta = all_meta.get(&k);
        by_id.insert(
            s.id.clone(),
            SessionCtx {
                source: s.source,
                id: s.id.clone(),
                agent_name: preferred_agent_name(Some(s), meta, all_names.get(&k)),
                title: s.title.clone(),
                cwd: s.cwd.0.clone().or_else(|| meta.and_then(|m| m.cwd.clone())),
            },
        );
    }
    for (k, meta) in &all_meta {
        let Some(parsed) = AgentsCaller::parse(k) else {
            continue;
        };
        if by_id.contains_key(parsed.id()) {
            continue;
        }
        if meta.cwd.as_deref().is_some_and(|c| is_chat_path(&drive.paths, Path::new(c))) {
            continue;
        }
        if !drive.transcripts.is_archived(&drive.paths, parsed.source(), parsed.id()).await
            && drive.providers.has_resident(parsed.source(), parsed.id())
        {
            by_id.insert(
                parsed.id().to_string(),
                SessionCtx {
                    source: parsed.source(),
                    id: parsed.id().to_string(),
                    agent_name: preferred_agent_name(None, Some(meta), all_names.get(k)),
                    title: k.clone(),
                    cwd: meta.cwd.clone(),
                },
            );
        }
    }

    if let Some(resolved) = &resolved_target {
        if !by_id.contains_key(resolved.id()) {
            let k = resolved.key();
            let meta = all_meta.get(&k);
            let ctx = match resolved {
                ResolvedTarget::Summary(summary) => SessionCtx {
                    source: summary.source,
                    id: summary.id.clone(),
                    agent_name: preferred_agent_name(Some(summary), meta, all_names.get(&k)),
                    title: summary.title.clone(),
                    cwd: summary.cwd.0.clone().or_else(|| meta.and_then(|m| m.cwd.clone())),
                },
                ResolvedTarget::FreshResident {
                    source,
                    id,
                    meta: fresh_meta,
                } => {
                    let meta = fresh_meta.as_ref().or(meta);
                    SessionCtx {
                        source: *source,
                        id: id.clone(),
                        agent_name: preferred_agent_name(None, meta, all_names.get(&k)),
                        title: k.clone(),
                        cwd: meta.and_then(|m| m.cwd.clone()),
                    }
                }
            };
            by_id.insert(ctx.id.clone(), ctx);
        }
    }

    let matches_filters = |ctx: &SessionCtx| -> bool {
        if let Some((wanted_src, ref wanted_id)) = target_filter {
            if ctx.source != wanted_src || ctx.id != *wanted_id {
                return false;
            }
        }
        if let Some(prefix) = cwd_prefix {
            if !ctx.cwd.as_deref().is_some_and(|c| Path::new(c).starts_with(Path::new(prefix))) {
                return false;
            }
        }
        true
    };

    let mut permissions_out: Vec<PendingAgentPermission> = Vec::new();
    for stored in drive.injections.host.permissions().all_pending() {
        let Some(ctx) = by_id.get(&stored.session_id) else {
            continue;
        };
        if !drive.providers.capabilities(ctx.source).permissions || !matches_filters(ctx) {
            continue;
        }
        let is_self = ctx.source == caller.source() && ctx.id == caller.id();
        permissions_out.push(PendingAgentPermission {
            session_ref: key_of(ctx.source, &ctx.id),
            source: ctx.source,
            id: ctx.id.clone(),
            agent_name: ctx.agent_name.clone(),
            session_title: ctx.title.clone(),
            cwd: ctx.cwd.clone(),
            is_self,
            waiting_since: iso_ms(stored.created_ms),
            request_id: stored.request_id,
            tool_name: stored.tool_name,
            title: stored.title,
            reason: stored.reason,
            input: stored.input,
            options: stored.options,
        });
    }

    let mut questions_out: Vec<PendingAgentQuestion> = Vec::new();
    for stored in drive.injections.host.questions().all_pending() {
        let Some(ctx) = by_id.get(&stored.session_id) else {
            continue;
        };
        if !drive.providers.capabilities(ctx.source).questions || !matches_filters(ctx) {
            continue;
        }
        let wire = stored.wire();
        let is_self = ctx.source == caller.source() && ctx.id == caller.id();
        questions_out.push(PendingAgentQuestion {
            session_ref: key_of(ctx.source, &ctx.id),
            source: ctx.source,
            id: ctx.id.clone(),
            agent_name: ctx.agent_name.clone(),
            title: ctx.title.clone(),
            cwd: ctx.cwd.clone(),
            is_self,
            waiting_since: iso_ms(stored.created_ms),
            request_id: wire.request_id,
            questions: wire.questions,
        });
    }

    let total = permissions_out.len() + questions_out.len();
    Ok(Json(ListPendingResponse {
        permissions: permissions_out,
        questions: questions_out,
        total,
    }))
}

/// `POST /api/agents/permissions/answer` — allow once or deny a pending permission prompt on another session.
pub async fn answer_agent_permission(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<AnswerAgentPermissionBody>,
) -> Result<Json<AnswerAgentPermissionResponse>, ApiError> {
    let drive = &state.drive;
    let AgentRequestCtx {
        scope,
        sessions: owned_sessions,
        caller_summary,
        ..
    } = AgentRequestCtx::load(drive, &caller, ScopeFilter::Owned).await?;

    let reason = validate_reason(&body.reason)?;
    let request_id = body.request_id.trim();
    if request_id.is_empty() {
        return Err(ApiError::bad_request("requestId is required"));
    }

    let decision = match body.decision.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some("allow") => Some(true),
        Some("deny") => Some(false),
        Some(other) => return Err(ApiError::bad_request(format!("invalid decision '{other}'; expected 'allow' or 'deny'"))),
        None => None,
    };
    let option_id = body.option_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    if decision.is_none() && option_id.is_none() {
        return Err(ApiError::bad_request("either decision ('allow'|'deny') or optionId is required"));
    }

    let eligible: Vec<&SessionSummary> = owned_sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, scope, &eligible, &all_meta).await?;
    let target_source = resolved.source();
    let target_id = resolved.id().to_string();
    let target_ref = resolved.key();
    let caller_ref = caller.key();
    approvals::check_answer(
        drive,
        Prompt::Permission,
        &Answer {
            caller_ref: &caller_ref,
            target_ref: &target_ref,
            request_id,
            reason: &reason,
        },
    )?;

    if target_source == caller.source() && target_id == caller.id() {
        return Err(ApiError::bad_request("agents cannot answer permission prompts for their own session"));
    }
    if !drive.providers.capabilities(target_source).permissions {
        return Err(ApiError::not_found("no such permission prompt"));
    }

    let perm_store = drive.injections.host.permissions().clone();
    let stored = perm_store
        .get(request_id)
        .filter(|stored| stored.session_id == target_id)
        .ok_or_else(|| ApiError::not_found("no such permission prompt"))?;
    if stored.state != PermissionState::Pending {
        return Err(permission_already_settled(stored.wire()));
    }

    // Strict guardrail: ONLY AllowOnce, RejectOnce, or Cancel are permitted.
    let (is_allow, selected_option_id): (bool, Option<String>) = if let Some(ref wanted_id) = option_id {
        let Some(opt) = stored.options.iter().find(|opt| opt.id == *wanted_id) else {
            return Err(ApiError::bad_request(format!("unknown permission option: {wanted_id}")));
        };
        match opt.kind {
            PermissionOptionKind::AllowOnce => {
                if decision == Some(false) {
                    return Err(ApiError::bad_request("decision 'deny' conflicts with an allow optionId"));
                }
                (true, Some(opt.id.clone()))
            }
            PermissionOptionKind::RejectOnce => {
                if decision == Some(true) {
                    return Err(ApiError::bad_request("decision 'allow' conflicts with a reject optionId"));
                }
                (false, Some(opt.id.clone()))
            }
            PermissionOptionKind::AllowAlways | PermissionOptionKind::RejectAlways | PermissionOptionKind::Other => {
                return Err(ApiError::bad_request(
                    "agents may only allow once or deny; persistent rules are forbidden",
                ));
            }
        }
    } else if decision == Some(true) {
        let Some(opt) = stored.options.iter().find(|opt| opt.kind == PermissionOptionKind::AllowOnce) else {
            return Err(ApiError::bad_request("no single-use allow option available for this prompt"));
        };
        (true, Some(opt.id.clone()))
    } else {
        let reject_id = stored
            .options
            .iter()
            .find(|opt| opt.kind == PermissionOptionKind::RejectOnce)
            .map(|opt| opt.id.clone());
        (false, reject_id)
    };

    let answer_cap = drive.agents.limits().max_answers_per_minute.unwrap_or(0);
    let reservation = drive.agents.reserve_answer(&caller_ref, Instant::now()).map_err(|_| {
        ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!("agent answer rate limit ({answer_cap}/minute) reached"),
        )
    })?;

    let from_name = sender_display_name(&drive.paths, &caller, caller_summary.as_ref(), all_meta.get(&caller_ref));
    let by = format!("agent:{from_name} ({caller_ref})");

    let reply = if is_allow {
        PermissionReply::Select(selected_option_id.expect("AllowOnce always has an option id"))
    } else {
        let tool = stored.tool_name.as_deref().filter(|t| !t.is_empty()).unwrap_or("this tool");
        let deny_msg = format!("Permission for {tool} denied by agent {from_name} ({caller_ref}): {reason}");
        PermissionReply::DenyWithReason {
            option_id: selected_option_id,
            reason: deny_msg,
        }
    };

    let outcome = drive
        .providers
        .respond_permission(target_source, &target_id, request_id, reply, Some(by.clone()))
        .await;

    let permission = match crate::routes::map_permission_outcome(outcome, &perm_store, request_id) {
        Ok(permission) => {
            reservation.commit();
            super::status::note_bus_input(drive, target_source, &target_id, None, &caller_ref);
            permission
        }
        Err(error) => {
            reservation.rollback();
            return Err(error);
        }
    };

    // Intentionally do NOT call `drive.agents.reset_hops(...)`: only human interaction resets hops.
    drive.injections.host.announce(target_source, &target_id);
    state.global.request_refresh(Some((target_source, &target_id)));

    let action_word = if is_allow { "allow_once" } else { "deny" };
    store::record_audit(
        &drive.paths,
        &AuditAction {
            caller_ref: &caller_ref,
            action: "answer_permission",
            target_ref: Some(&target_ref),
            request_id: Some(request_id),
            summary: &format!(
                "{action_word} permission '{}' (tool: {})",
                stored.title,
                stored.tool_name.as_deref().unwrap_or("-")
            ),
            reason: Some(&reason),
            content: &format!("{action_word}:{request_id}:{reason}"),
        },
    );

    Ok(Json(AnswerAgentPermissionResponse {
        target: target_ref,
        permission,
        answered_by: by,
    }))
}

/// `POST /api/agents/questions/answer` — answer a pending `AskUserQuestion` on another session.
pub async fn answer_agent_question(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<AnswerAgentQuestionBody>,
) -> Result<Json<AnswerAgentQuestionResponse>, ApiError> {
    let drive = &state.drive;
    let AgentRequestCtx {
        scope,
        sessions: owned_sessions,
        caller_summary,
        ..
    } = AgentRequestCtx::load(drive, &caller, ScopeFilter::Owned).await?;

    let reason = validate_reason(&body.reason)?;
    let request_id = body.request_id.trim();
    if request_id.is_empty() {
        return Err(ApiError::bad_request("requestId is required"));
    }

    let raw_answer = crate::routes::build_answer(body.answers.unwrap_or_default(), body.notes.unwrap_or_default(), body.response);
    questions::check_answer_size(&raw_answer).map_err(ApiError::bad_request)?;

    let eligible: Vec<&SessionSummary> = owned_sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, scope, &eligible, &all_meta).await?;
    let target_source = resolved.source();
    let target_id = resolved.id().to_string();
    let target_ref = resolved.key();
    let caller_ref = caller.key();
    approvals::check_answer(
        drive,
        Prompt::Question,
        &Answer {
            caller_ref: &caller_ref,
            target_ref: &target_ref,
            request_id,
            reason: &reason,
        },
    )?;

    if target_source == caller.source() && target_id == caller.id() {
        return Err(ApiError::bad_request("agents cannot answer questions for their own session"));
    }
    if !drive.providers.capabilities(target_source).questions {
        return Err(ApiError::not_found("no such question"));
    }

    let q_store = drive.injections.host.questions().clone();
    let stored = q_store
        .get(request_id)
        .filter(|stored| stored.session_id == target_id)
        .ok_or_else(|| ApiError::not_found("no such question"))?;
    // Validate the caller's own answer BEFORE injecting the attribution line so
    // an empty answer cannot pass solely on the attribution text.
    questions::check_answer(&stored.questions, &raw_answer).map_err(ApiError::bad_request)?;
    if stored.state != QuestionState::Pending {
        return Err(already_settled(stored.wire()));
    }

    let from_name = sender_display_name(&drive.paths, &caller, caller_summary.as_ref(), all_meta.get(&caller_ref));
    let attribution = format!("[由 {from_name} ({caller_ref}) 代答：{reason}]");
    let mut delivered_answer = raw_answer;
    delivered_answer.response = Some(match delivered_answer.response {
        Some(existing) => format!("{existing}\n{attribution}"),
        None => attribution,
    });
    questions::check_answer_size(&delivered_answer).map_err(ApiError::bad_request)?;

    let answer_cap = drive.agents.limits().max_answers_per_minute.unwrap_or(0);
    let reservation = drive.agents.reserve_answer(&caller_ref, Instant::now()).map_err(|_| {
        ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!("agent answer rate limit ({answer_cap}/minute) reached"),
        )
    })?;

    let by = format!("agent:{from_name} ({caller_ref})");
    let outcome = drive
        .providers
        .answer_question(
            target_source,
            &target_id,
            request_id,
            Reply::Answer(delivered_answer.clone()),
            Some(by.clone()),
        )
        .await;

    let question = match crate::routes::map_live_question_outcome(outcome, &q_store, request_id) {
        Ok(Some(question)) => {
            reservation.commit();
            super::status::note_bus_input(drive, target_source, &target_id, None, &caller_ref);
            question
        }
        Ok(None) => {
            reservation.rollback();
            return match q_store.get(request_id) {
                Some(current) => Err(already_settled(current.wire())),
                None => Err(ApiError::not_found("no such question")),
            };
        }
        Err(error) => {
            reservation.rollback();
            return Err(error);
        }
    };

    // Intentionally do NOT call `drive.agents.reset_hops(...)`: only human interaction resets hops.
    drive.injections.host.announce(target_source, &target_id);
    state.global.request_refresh(Some((target_source, &target_id)));

    let content_payload = serde_json::to_string(&delivered_answer).unwrap_or_default();
    store::record_audit(
        &drive.paths,
        &AuditAction {
            caller_ref: &caller_ref,
            action: "answer_question",
            target_ref: Some(&target_ref),
            request_id: Some(request_id),
            summary: &format!("answered question '{}'", questions::headline(&stored.questions)),
            reason: Some(&reason),
            content: &content_payload,
        },
    );

    Ok(Json(AnswerAgentQuestionResponse {
        target: target_ref,
        question,
        answered_by: by,
    }))
}
