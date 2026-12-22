//! Peer listing, cross-session messaging, queue cancellation, and transcript reading.

use std::collections::HashSet;
use std::path::Path;
use std::time::Instant;

use gotcha::axum::http::StatusCode;
use gotcha::{Json, State};

use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath, ApiQuery};
use droppen_provider::QueueOutcome;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::delivery::{PermissionState, QuestionState};
use droppen_sessions::util::ItemKind;
use droppen_sessions::{file_signature, ScopeFilter, SessionActivity, SessionScope, SessionStatus, SessionSummary, Source};

use crate::feed;
use crate::routes::DriveState;

use super::super::bus::{wrap_cross_session_message, ThrottleError};
use super::super::store::{self, AuditAction};
use super::super::token::AgentsCaller;
use super::keyed::fingerprint;
use super::resolve::{
    bus_send_options, can_receive, fallback_self_peer, is_chat, observe_owned_names, parse_rfc3339_filter, preferred_agent_name, resolve_target,
    sender_display_name, to_archived_peer, to_peer, truncate_chars, validate_idempotency_key, AgentRequestCtx, PendingIndex, ResolvedTarget,
};
use super::types::{
    AgentPeer, AgentQueuedMessage, AgentTranscriptItem, CancelQueuedMessageBody, CancelQueuedMessageResponse, ListAgentsQuery, ListAgentsResponse,
    ReadAgentTranscriptByTargetQuery, ReadAgentTranscriptQuery, ReadAgentTranscriptResponse, SendAgentMessageBody, SendAgentMessageResponse,
    SendDeliveryMode, SendDeliveryStatus,
};
use super::{MAX_MESSAGE_BYTES, MAX_REASON_CHARS};

/// Default and ceiling for `list_agents`.
const DEFAULT_LIST_LIMIT: usize = 50;
const MAX_LIST_LIMIT: usize = 200;
/// Default and ceiling for `read_session`.
const DEFAULT_TRANSCRIPT_LIMIT: usize = 10;
const MAX_TRANSCRIPT_LIMIT: usize = 30;
/// Per-item character cap in `read_session`.
const MAX_ITEM_CHARS: usize = 2_000;
/// Overall response text budget in `read_session`.
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024;

/// `GET /api/agents` — list non-chat sessions visible on the local bus with pagination and pending state.
pub async fn list_agents(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiQuery(query): ApiQuery<ListAgentsQuery>,
) -> Result<Json<ListAgentsResponse>, ApiError> {
    let drive = &state.drive;
    let updated_since = parse_rfc3339_filter(query.updated_since.as_deref())?;
    let limit = query.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
    let offset = query.offset.unwrap_or(0);
    let active_only = query.active_only.unwrap_or(false);
    let scope_filter = if query.include_external.unwrap_or(false) {
        ScopeFilter::All
    } else {
        ScopeFilter::Owned
    };

    let AgentRequestCtx {
        bindings,
        sessions,
        caller_summary,
    } = AgentRequestCtx::load(drive, &caller, scope_filter).await?;

    let pending_perms = drive.injections.host.permissions().all_pending();
    let pending_questions = drive.injections.host.questions().all_pending();
    let pending = PendingIndex::from_stores(&pending_perms, &pending_questions);
    let all_meta = store::all_meta(&drive.paths);
    let session_refs: Vec<&SessionSummary> = sessions.iter().collect();
    observe_owned_names(drive, &session_refs, &all_meta);
    let all_names = droppen_sessions::agent_names::all(&drive.paths);

    let caller_ref = caller.key();
    let caller_peer = caller_summary
        .as_ref()
        .map(|s| to_peer(drive, s, &pending, all_meta.get(&caller_ref), all_names.get(&caller_ref)).0)
        .unwrap_or_else(|| fallback_self_peer(drive, &caller, &pending, all_meta.get(&caller_ref), all_names.get(&caller_ref)));

    let created_by_filter =
        query
            .created_by
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|v| if v == "self" { caller_ref.as_str() } else { v });

    let mut rows: Vec<(AgentPeer, Option<i64>)> = sessions
        .iter()
        .filter(|s| !(s.source == caller.source() && s.id == caller.id()))
        .filter(|s| !is_chat(&drive.paths, s))
        .filter(|s| query.source.is_none_or(|wanted| s.source == wanted))
        .filter(|s| {
            query
                .cwd
                .as_deref()
                .filter(|c| !c.is_empty())
                .is_none_or(|prefix| s.cwd.0.as_deref().is_some_and(|cwd| Path::new(cwd).starts_with(Path::new(prefix))))
        })
        .filter(|s| !active_only || s.status != SessionStatus::Idle)
        .filter(|s| query.activity.is_none_or(|wanted| s.activity == wanted))
        .filter(|s| {
            updated_since.is_none_or(|since| {
                chrono::DateTime::parse_from_rfc3339(&s.updated_at)
                    .map(|ts| ts >= since)
                    .unwrap_or_else(|_| s.updated_at.as_str() >= since.to_rfc3339().as_str())
            })
        })
        .map(|s| {
            let k = key_of(s.source, &s.id);
            to_peer(drive, s, &pending, all_meta.get(&k), all_names.get(&k))
        })
        .filter(|(peer, _)| query.needs_user.is_none_or(|wanted| peer.needs_user == wanted))
        .filter(|(peer, _)| created_by_filter.is_none_or(|wanted| peer.created_by.as_deref() == Some(wanted)))
        .collect();

    if query.include_archived.unwrap_or(false) && !active_only {
        let active_keys: HashSet<(Source, String)> = sessions.iter().map(|s| (s.source, s.id.clone())).collect();
        let archived = drive.transcripts.list_archived(&drive.paths, &bindings, query.source, scope_filter).await;
        for s in archived {
            if s.source == caller.source() && s.id == caller.id() {
                continue;
            }
            if active_keys.contains(&(s.source, s.id.clone())) || is_chat(&drive.paths, &s) {
                continue;
            }
            if query
                .cwd
                .as_deref()
                .filter(|c| !c.is_empty())
                .is_some_and(|prefix| !s.cwd.0.as_deref().is_some_and(|cwd| Path::new(cwd).starts_with(Path::new(prefix))))
            {
                continue;
            }
            if query.activity.is_some_and(|wanted| wanted != SessionActivity::Idle) {
                continue;
            }
            if updated_since.is_some_and(|since| {
                !chrono::DateTime::parse_from_rfc3339(&s.updated_at)
                    .map(|ts| ts >= since)
                    .unwrap_or_else(|_| s.updated_at.as_str() >= since.to_rfc3339().as_str())
            }) {
                continue;
            }
            let k = key_of(s.source, &s.id);
            let (peer, wait) = to_archived_peer(&s, all_meta.get(&k), all_names.get(&k));
            if query.needs_user.is_some_and(|wanted| peer.needs_user != wanted) {
                continue;
            }
            if created_by_filter.is_some_and(|wanted| peer.created_by.as_deref() != Some(wanted)) {
                continue;
            }
            rows.push((peer, wait));
        }
    }

    // Sort priority:
    // 0: needs_user (oldest waiting_since first)
    // 1: active (status != Idle or activity != Idle), newest updated_at first
    // 2: idle, newest updated_at first
    // 3: archived, newest updated_at first
    rows.sort_by(|(a, a_wait), (b, b_wait)| {
        let rank = |p: &AgentPeer| -> u8 {
            if p.archived {
                3
            } else if p.needs_user {
                0
            } else if p.status != SessionStatus::Idle || p.activity != SessionActivity::Idle {
                1
            } else {
                2
            }
        };
        let ra = rank(a);
        let rb = rank(b);
        ra.cmp(&rb)
            .then_with(|| if ra == 0 { a_wait.cmp(b_wait) } else { std::cmp::Ordering::Equal })
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.peer_ref.cmp(&b.peer_ref))
    });

    let total = rows.len();
    let agents: Vec<AgentPeer> = rows.into_iter().skip(offset).take(limit).map(|(p, _)| p).collect();
    let has_more = offset.saturating_add(agents.len()) < total;

    Ok(Json(ListAgentsResponse {
        caller: caller_peer,
        agents,
        total,
        offset,
        limit,
        has_more,
    }))
}

/// `POST /api/agents/send` — deliver a cross-session message to another owned session.
pub async fn send_agent_message(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<SendAgentMessageBody>,
) -> Result<Json<SendAgentMessageResponse>, ApiError> {
    let drive = &state.drive;
    let AgentRequestCtx {
        sessions, caller_summary, ..
    } = AgentRequestCtx::load(drive, &caller, ScopeFilter::Owned).await?;

    let message = body.message.trim();
    if message.is_empty() {
        return Err(ApiError::bad_request("message is empty"));
    }
    if message.len() > MAX_MESSAGE_BYTES {
        return Err(ApiError::bad_request(format!(
            "message exceeds the {} KiB limit",
            MAX_MESSAGE_BYTES / 1024
        )));
    }

    let reason = body.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if let Some(ref r) = reason {
        if r.chars().count() > MAX_REASON_CHARS {
            return Err(ApiError::bad_request(format!("reason exceeds the {MAX_REASON_CHARS} character limit")));
        }
    }
    let idempotency_key = match body.idempotency_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_idempotency_key(raw)?),
        None => None,
    };
    let caller_ref = caller.key();
    // A send made before under the key is answered as it was, whatever has
    // become of its target since: archived, renamed or unable to take
    // messages now. Only a new send is held to what follows.
    let keyed = idempotency_key.map(|key| (format!("{caller_ref}:{key}"), fingerprint(body.target.trim(), message)));
    if let Some((key, what)) = &keyed {
        if let Some(again) = drive.agents.keyed.replay(key, what) {
            return again.await.map(Json);
        }
    }

    let eligible_targets: Vec<&SessionSummary> = sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, &eligible_targets, &all_meta).await?;
    let target_source = resolved.source();
    let target_id = resolved.id().to_string();
    let target_ref = resolved.key();

    if target_source == caller.source() && target_id == caller.id() {
        return Err(ApiError::bad_request("cannot send a message to yourself"));
    }

    if let ResolvedTarget::Summary(ref target) = resolved {
        if !can_receive(drive, target) {
            return Err(ApiError::conflict(
                drive
                    .providers
                    .send_block(target)
                    .unwrap_or_else(|| "target session cannot receive cross-session messages".to_string()),
            ));
        }
        let (can_send, reason) = drive.transcripts.sendability(
            target.source,
            target.scope,
            target.status,
            drive.providers.is_running(target.source, &target.id),
            drive.providers.has_resident(target.source, &target.id),
        );
        if !can_send {
            return Err(ApiError::conflict(
                reason.unwrap_or_else(|| "target session cannot accept input right now".to_string()),
            ));
        }
    }

    // Detached, as an archive is: a target whose agent has to start first
    // can take minutes to take the message, and a message handed over is
    // delivered whatever becomes of the caller's connection. Its rate slot,
    // hop, input record and audit entry are settled as the delivery ends,
    // not dropped with the request. A send made again under its key waits
    // for this one, and is answered as it is ([`super::keyed`]).
    let keys = state.drive.clone();
    let delivery = async move {
        let drive = &state.drive;
        let message = body.message.trim();
        let reservation = drive.agents.reserve(&caller_ref, &target_ref, Instant::now()).map_err(|err| match err {
            ThrottleError::RateLimited => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "cross-session rate limit reached for this target; wait before sending again",
            ),
            // Other calls' quotas: `reserve` refuses only on the pair's rate.
            // Named rather than `_`, so a new refusal has to be placed here.
            ThrottleError::StartRateLimited
            | ThrottleError::ActiveSpawnLimitExceeded
            | ThrottleError::AnswerRateLimited
            | ThrottleError::ScheduledStartRateLimited => ApiError::new(StatusCode::TOO_MANY_REQUESTS, "agent bus rate limit reached"),
        })?;
        let hop = reservation.hop();

        let from_name = sender_display_name(&drive.paths, &caller, caller_summary.as_ref(), all_meta.get(&caller_ref));
        let wrapped = wrap_cross_session_message(&caller_ref, &from_name, hop, message);
        let qid = uuid::Uuid::new_v4().to_string();
        let queue_end = body.queue_position.unwrap_or_else(|| body.delivery.default_queue_position());
        let interrupt = body.delivery == SendDeliveryMode::Interrupt;
        // The target's driver stops its turn in flight as it queues the message
        // (`SendOptions::interrupt`). A session no driver here holds has no queue
        // to jump; a run it inherited from an earlier server is stopped first.
        let mut interrupted =
            interrupt && !drive.providers.has_resident(target_source, &target_id) && drive.providers.interrupt(target_source, &target_id);

        // The target's own account, model and permission mode, untouched; see
        // `bus_send_options`.
        let mut options = bus_send_options(drive, target_source, &target_id, resolved.file_path()).await;
        options.message_id = Some(qid.clone());
        options.queue_at = queue_end.into();
        options.interrupt = interrupt;
        // On record before it is handed over, so a turn that takes it at once
        // finds it: the message carries the depth of the caller's turn into the
        // target's.
        let input = super::status::note_bus_input(drive, target_source, &target_id, Some(&qid), &caller_ref);
        let sent = match drive
            .providers
            .send_to_session(target_source, &target_id, resolved.cwd(), &wrapped, &options)
            .await
        {
            Ok(sent) => {
                reservation.commit();
                interrupted |= sent.interrupted;
                sent
            }
            Err(error) => {
                reservation.rollback();
                drive.agent_status.forget_token(target_source, &target_id, input);
                return Err(ApiError::conflict(error.client_message("failed to deliver cross-session message")));
            }
        };

        let (delivery_status, steer_note) = if !sent.queued {
            (SendDeliveryStatus::Delivered, None)
        } else if body.delivery == SendDeliveryMode::Steer {
            match drive.providers.steer_queued_message(target_source, &target_id, &qid).await {
                QueueOutcome::Done | QueueOutcome::AlreadySteered => (SendDeliveryStatus::Steered, None),
                QueueOutcome::Unknown => (SendDeliveryStatus::Delivered, None),
                QueueOutcome::Refused { reason } => (
                    SendDeliveryStatus::Queued,
                    Some(format!(
                        "{reason}; message remains queued (use delivery='interrupt' to cancel the active turn first)"
                    )),
                ),
                QueueOutcome::NeedsRestart { .. } => (
                    SendDeliveryStatus::Queued,
                    Some("session requires a restart before steering; message remains queued".to_string()),
                ),
                QueueOutcome::NoResident | QueueOutcome::Unreachable => (
                    SendDeliveryStatus::Queued,
                    Some("target session resident is unavailable for steering; message remains queued".to_string()),
                ),
            }
        } else {
            (SendDeliveryStatus::Queued, None)
        };
        let queued = delivery_status == SendDeliveryStatus::Queued;
        // Where the driver put it, as it put it there; the queue as it stands now
        // for a provider that does not say.
        let queue_position = if queued {
            sent.position.or_else(|| {
                drive
                    .providers
                    .resident_info(target_source, &target_id)
                    .and_then(|info| info.queued_messages.iter().position(|msg| msg.id == qid).map(|idx| idx + 1))
            })
        } else {
            None
        };

        store::record_audit(
            &drive.paths,
            &AuditAction {
                caller_ref: &caller_ref,
                action: "send_message",
                target_ref: Some(&target_ref),
                request_id: Some(&qid),
                summary: &format!(
                    "sent cross-session message (delivery={}, queue={}, status={}, hop={hop}, interrupted={interrupted})",
                    body.delivery.as_str(),
                    queue_end.as_str(),
                    delivery_status.as_str(),
                ),
                reason: reason.as_deref(),
                content: message,
            },
        );
        state.global.request_refresh(Some((target_source, &target_id)));
        tracing::info!(
            from = %caller_ref,
            to = %target_ref,
            hop,
            delivery = body.delivery.as_str(),
            queue = queue_end.as_str(),
            delivery_status = delivery_status.as_str(),
            queue_position,
            interrupted,
            qid = %qid,
            "agents: delivered cross-session message"
        );

        Ok(SendAgentMessageResponse {
            accepted: true,
            queued,
            delivery_status,
            qid,
            queue_position,
            queue_end: queued.then_some(queue_end),
            interrupted,
            steer_note,
            target: target_ref,
            hop,
            duplicate: None,
        })
    };
    let answer = match keyed {
        Some((key, what)) => keys.agents.keyed.send(key, what, delivery).await,
        None => tokio::spawn(delivery)
            .await
            .unwrap_or_else(|_| Err(ApiError::internal("failed to deliver cross-session message"))),
    };
    answer.map(Json)
}

/// `POST /api/agents/queue/cancel` — cancel an unsteered queued message on another owned session.
pub async fn cancel_agent_queued_message(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<CancelQueuedMessageBody>,
) -> Result<Json<CancelQueuedMessageResponse>, ApiError> {
    let drive = &state.drive;
    let AgentRequestCtx { sessions, .. } = AgentRequestCtx::load(drive, &caller, ScopeFilter::Owned).await?;

    let qid = body.qid.trim();
    if qid.is_empty() {
        return Err(ApiError::bad_request("qid is required"));
    }

    let reason = body.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if let Some(ref r) = reason {
        if r.chars().count() > MAX_REASON_CHARS {
            return Err(ApiError::bad_request(format!("reason exceeds the {MAX_REASON_CHARS} character limit")));
        }
    }

    let eligible_targets: Vec<&SessionSummary> = sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, &eligible_targets, &all_meta).await?;
    let target_source = resolved.source();
    let target_id = resolved.id().to_string();
    let target_ref = resolved.key();
    let caller_ref = caller.key();

    if target_source == caller.source() && target_id == caller.id() {
        return Err(ApiError::bad_request("cannot cancel queued messages on your own session"));
    }

    match drive.providers.drop_queued_message(target_source, &target_id, qid).await {
        QueueOutcome::Done => drive.agent_status.forget_input(&target_ref, qid),
        QueueOutcome::NoResident => {
            return Err(ApiError::not_found("this server holds no queue for that session"));
        }
        QueueOutcome::Unknown => {
            return Err(ApiError::not_found("no such queued message; it may already have started"));
        }
        QueueOutcome::AlreadySteered => {
            return Err(ApiError::conflict(
                "that message was already steered into the running session and cannot be cancelled",
            ));
        }
        QueueOutcome::Refused { reason } => return Err(ApiError::conflict(reason)),
        QueueOutcome::NeedsRestart { .. } => {
            return Err(ApiError::conflict("target session requires a restart before modifying its queue"));
        }
        QueueOutcome::Unreachable => {
            return Err(ApiError::conflict("target session is temporarily unreachable; retry shortly"));
        }
    }

    store::record_audit(
        &drive.paths,
        &AuditAction {
            caller_ref: &caller_ref,
            action: "cancel_queued_message",
            target_ref: Some(&target_ref),
            request_id: Some(qid),
            summary: "cancelled queued cross-session message",
            reason: reason.as_deref(),
            content: qid,
        },
    );
    state.global.request_refresh(Some((target_source, &target_id)));
    tracing::info!(
        caller = %caller_ref,
        target = %target_ref,
        qid = %qid,
        "agents: cancelled queued message"
    );

    Ok(Json(CancelQueuedMessageResponse {
        cancelled: true,
        target: target_ref,
        qid: qid.to_string(),
    }))
}

/// `GET /api/agents/{source}/{id}/transcript` — legacy path-addressed read endpoint.
pub async fn read_agent_transcript(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiPath((source, id)): ApiPath<(Source, String)>,
    ApiQuery(query): ApiQuery<ReadAgentTranscriptQuery>,
) -> Result<Json<ReadAgentTranscriptResponse>, ApiError> {
    read_transcript_common(state, caller, key_of(source, &id), query.limit, query.include_tools).await
}

/// `GET /api/agents/transcript?target=...` — unified target-addressed read endpoint.
pub async fn read_agent_transcript_by_target(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiQuery(query): ApiQuery<ReadAgentTranscriptByTargetQuery>,
) -> Result<Json<ReadAgentTranscriptResponse>, ApiError> {
    read_transcript_common(state, caller, query.target, query.limit, query.include_tools).await
}

async fn read_transcript_common(
    state: DriveState,
    caller: AgentsCaller,
    target: String,
    limit: Option<usize>,
    include_tools: Option<bool>,
) -> Result<Json<ReadAgentTranscriptResponse>, ApiError> {
    let drive = &state.drive;
    // Read-only access admits non-chat external sessions as well as owned sessions.
    let AgentRequestCtx { sessions, .. } = AgentRequestCtx::load(drive, &caller, ScopeFilter::All).await?;

    let limit = limit.unwrap_or(DEFAULT_TRANSCRIPT_LIMIT).clamp(1, MAX_TRANSCRIPT_LIMIT);
    let include_tools = include_tools.unwrap_or(false);

    let eligible: Vec<&SessionSummary> = sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &target, &eligible, &all_meta).await?;
    let source = resolved.source();
    let id = resolved.id().to_string();
    let target_ref = key_of(source, &id);
    let meta = all_meta.get(&target_ref);

    let not_found = || ApiError::not_found("session not found");

    let state_now = feed::load_session_state(drive, source, &id).await;
    let Some(state_now) = state_now else {
        // Freshly spawned session whose first transcript line has not landed yet.
        if let ResolvedTarget::FreshResident { meta: fresh_meta, .. } = resolved {
            let meta = fresh_meta.as_ref().or(meta);
            let resident = drive.providers.resident_info(source, &id);
            let activity = resident
                .as_ref()
                .map(droppen_sessions::ResidentInfo::activity)
                .unwrap_or(SessionActivity::Working);
            let status = if matches!(activity, SessionActivity::Working | SessionActivity::Queued) {
                SessionStatus::Running
            } else {
                SessionStatus::Idle
            };
            let caps = drive.providers.capabilities(source);
            let pending_permission_count = if caps.permissions {
                drive.injections.host.permissions().pending_for(&id).len()
            } else {
                0
            };
            let pending_question_count = if caps.questions {
                drive.injections.host.questions().pending_for(&id).len()
            } else {
                0
            };
            let queued_messages = queued_messages_from(resident.as_ref());
            let title = drive
                .titles
                .read()
                .await
                .get(&droppen_sessions::reference::title_key(source, &id))
                .cloned()
                .unwrap_or_else(|| target_ref.clone());
            let stored_names = droppen_sessions::agent_names::get(&drive.paths, source, &id);
            return Ok(Json(ReadAgentTranscriptResponse {
                target: target_ref,
                source,
                id,
                scope: SessionScope::Owned,
                agent_name: preferred_agent_name(None, meta, stored_names.as_ref()),
                title,
                cwd: meta.and_then(|m| m.cwd.clone()),
                git_branch: None,
                status,
                activity,
                created_by: meta.map(|m| m.created_by.clone()),
                report_to: meta.map(|m| m.report_to.clone()),
                pending_permission: pending_permission_count > 0,
                pending_question: pending_question_count > 0,
                pending_permission_count,
                pending_question_count,
                queued_messages,
                items: Vec::new(),
            }));
        }
        return Err(not_found());
    };

    if is_chat(&drive.paths, &state_now.summary) {
        return Err(not_found());
    }

    let kept_rev = match file_signature(Path::new(&state_now.summary.file_path)).await {
        Some(sig) => {
            let transcript = drive
                .transcripts
                .load(&drive.paths, source, Path::new(&state_now.summary.file_path), &sig)
                .await;
            let mut filtered: Vec<AgentTranscriptItem> = transcript
                .items
                .iter()
                .filter(|item| match item.kind {
                    ItemKind::Text | ItemKind::Compact | ItemKind::Command => true,
                    ItemKind::ToolUse => include_tools,
                    ItemKind::Thinking | ItemKind::ToolResult => false,
                })
                .map(|item| AgentTranscriptItem {
                    role: item.role,
                    kind: item.kind,
                    text: truncate_chars(&item.text, MAX_ITEM_CHARS),
                    tool_name: (item.kind == ItemKind::ToolUse).then(|| item.tool_name.0.clone()).flatten(),
                    is_error: item.is_error,
                    timestamp: item.timestamp.0.clone(),
                })
                .collect();

            if filtered.len() > limit {
                filtered = filtered.split_off(filtered.len() - limit);
            }

            let mut kept_rev = Vec::with_capacity(filtered.len());
            let mut used = 0usize;
            for item in filtered.into_iter().rev() {
                let len = item.text.len() + 64;
                if !kept_rev.is_empty() && used + len > MAX_TRANSCRIPT_BYTES {
                    break;
                }
                used += len;
                kept_rev.push(item);
            }
            kept_rev.reverse();
            kept_rev
        }
        None if drive.providers.has_resident(source, &id) => Vec::new(),
        None => return Err(not_found()),
    };

    let pending_permission_count = state_now.permissions.iter().filter(|p| p.state == PermissionState::Pending).count();
    let pending_question_count = state_now.questions.iter().filter(|q| q.state == QuestionState::Pending).count();
    let resident = drive.providers.resident_info(source, &id);
    let queued_messages = queued_messages_from(resident.as_ref());

    let stored_names = droppen_sessions::agent_names::get(&drive.paths, source, &id);
    Ok(Json(ReadAgentTranscriptResponse {
        target: target_ref,
        source,
        id,
        scope: state_now.summary.scope,
        agent_name: preferred_agent_name(Some(&state_now.summary), meta, stored_names.as_ref()),
        title: state_now.summary.title,
        cwd: state_now.summary.cwd.0.or_else(|| meta.and_then(|m| m.cwd.clone())),
        git_branch: state_now.summary.git_branch.0,
        status: state_now.summary.status,
        activity: state_now.summary.activity,
        created_by: meta.map(|m| m.created_by.clone()),
        report_to: meta.map(|m| m.report_to.clone()),
        pending_permission: pending_permission_count > 0,
        pending_question: pending_question_count > 0,
        pending_permission_count,
        pending_question_count,
        queued_messages,
        items: kept_rev,
    }))
}

fn queued_messages_from(resident: Option<&droppen_sessions::ResidentInfo>) -> Vec<AgentQueuedMessage> {
    let Some(info) = resident else {
        return Vec::new();
    };
    info.queued_messages
        .iter()
        .enumerate()
        .map(|(idx, msg)| AgentQueuedMessage {
            qid: msg.id.clone(),
            position: idx + 1,
            text: truncate_chars(&msg.text, MAX_ITEM_CHARS),
            steered: msg.steered,
        })
        .collect()
}
