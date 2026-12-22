//! Handing a message to a session that is already there.
//!
//! The one path a message takes, whoever sends it: whether the target takes
//! messages at all ([`check_receives`], [`check_sendable`]), and then
//! [`deliver`] — the rate limit, the envelope, the target's own settings, the
//! input on record for the status receipts, the hand-over to its provider, the
//! audit entry. Who sends decides only what [`Sender`] says it does.

use std::sync::Arc;
use std::time::Instant;

use gotcha::axum::http::StatusCode;

use droppen_http::error::ApiError;
use droppen_provider::QueueOutcome;
use droppen_sessions::{SessionSummary, Source};

use crate::feed::global::GlobalFeed;
use crate::Drive;

use super::super::bus::{wrap_cross_session_message, DeliveryReservation, ThrottleError};
use super::super::store::{self, AgentSessionMeta, AuditAction};
use super::super::token::AgentsCaller;
use super::resolve::{bus_send_options, can_receive, sender_display_name, ResolvedTarget};
use super::types::{QueuePosition, SendAgentMessageResponse, SendDeliveryMode, SendDeliveryStatus};

/// Who a message is from. It decides the ref in the audit log, the envelope,
/// the rate limit, and whose chain of automatic messages it belongs to.
pub(crate) enum Sender {
    /// A session calling `send_message`.
    Session {
        /// The calling session.
        caller: AgentsCaller,
        /// Its row in the session list, for the name the envelope gives it.
        summary: Option<SessionSummary>,
        /// Its lineage, for the same.
        meta: Option<AgentSessionMeta>,
    },
}

impl Sender {
    /// The ref the audit log names.
    fn caller_ref(&self) -> String {
        match self {
            Self::Session { caller, .. } => caller.key(),
        }
    }

    /// Take a place in the sender's rate limit for `target_ref`.
    fn reserve<'a>(&self, drive: &'a Drive, target_ref: &str) -> Result<DeliveryReservation<'a>, ApiError> {
        match self {
            Self::Session { caller, .. } => drive.agents.reserve(&caller.key(), target_ref, Instant::now()).map_err(|err| match err {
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
            }),
        }
    }

    /// `message` in its envelope.
    fn wrap(&self, drive: &Drive, hop: u32, message: &str) -> String {
        match self {
            Self::Session { caller, summary, meta } => {
                let from_name = sender_display_name(&drive.paths, caller, summary.as_ref(), meta.as_ref());
                wrap_cross_session_message(&caller.key(), &from_name, hop, message)
            }
        }
    }

    /// Put the message on record as an input of the target's; its token back.
    fn note_input(&self, drive: &Drive, source: Source, id: &str, qid: &str) -> u64 {
        match self {
            // The message carries the depth of the caller's turn into the
            // target's, and the caller now waits for the target.
            Self::Session { caller, .. } => super::status::note_bus_input(drive, source, id, Some(qid), &caller.key()),
        }
    }
}

/// A message to hand over.
pub(crate) struct Delivery {
    /// Who it is from.
    pub(crate) from: Sender,
    /// The session it goes to, found and checked.
    pub(crate) target: ResolvedTarget,
    /// What it says, trimmed.
    pub(crate) message: String,
    /// What to do when the target is busy.
    pub(crate) mode: SendDeliveryMode,
    /// Which end of the target's queue it waits at; the mode's own if `None`.
    pub(crate) queue_position: Option<QueuePosition>,
    /// Why, for the audit log.
    pub(crate) reason: Option<String>,
}

/// Refuse a target that takes no message from another session, now or later.
pub(crate) fn check_receives(drive: &Drive, target: &ResolvedTarget) -> Result<(), ApiError> {
    match target {
        ResolvedTarget::Summary(target) if !can_receive(drive, target) => Err(ApiError::conflict(
            drive
                .providers
                .send_block(target)
                .unwrap_or_else(|| "target session cannot receive cross-session messages".to_string()),
        )),
        _ => Ok(()),
    }
}

/// Refuse a target that cannot take a message right now.
pub(crate) fn check_sendable(drive: &Drive, target: &ResolvedTarget) -> Result<(), ApiError> {
    let ResolvedTarget::Summary(target) = target else {
        return Ok(());
    };
    let (can_send, reason) = drive.transcripts.sendability(
        target.source,
        target.scope,
        target.status,
        drive.providers.is_running(target.source, &target.id),
        drive.providers.has_resident(target.source, &target.id),
    );
    match can_send {
        true => Ok(()),
        false => Err(ApiError::conflict(
            reason.unwrap_or_else(|| "target session cannot accept input right now".to_string()),
        )),
    }
}

/// Where a message handed over with `sent` stands, having asked for a steer if
/// that is its mode, and why it was not steered.
async fn settle(drive: &Drive, source: Source, id: &str, qid: &str, queued: bool, mode: SendDeliveryMode) -> (SendDeliveryStatus, Option<String>) {
    if !queued {
        return (SendDeliveryStatus::Delivered, None);
    }
    if mode != SendDeliveryMode::Steer {
        return (SendDeliveryStatus::Queued, None);
    }
    match drive.providers.steer_queued_message(source, id, qid).await {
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
}

/// Hand `delivery` over.
///
/// A target whose agent has to start first can take minutes to take it, and
/// its rate slot, hop, input record and audit entry are settled as this ends:
/// whoever may be dropped meanwhile, as a request is, runs it on a task of its
/// own.
pub(crate) async fn deliver(drive: Arc<Drive>, global: Arc<GlobalFeed>, delivery: Delivery) -> Result<SendAgentMessageResponse, ApiError> {
    let drive = &drive;
    let Delivery {
        from,
        target,
        message,
        mode,
        queue_position,
        reason,
    } = delivery;
    let (target_source, target_id) = (target.source(), target.id().to_string());
    let (caller_ref, target_ref) = (from.caller_ref(), target.key());
    let reservation = from.reserve(drive, &target_ref)?;
    let hop = reservation.hop();

    let wrapped = from.wrap(drive, hop, &message);
    let qid = uuid::Uuid::new_v4().to_string();
    let queue_end = queue_position.unwrap_or_else(|| mode.default_queue_position());
    let interrupt = mode == SendDeliveryMode::Interrupt;
    // The target's driver stops its turn in flight as it queues the message
    // (`SendOptions::interrupt`). A session no driver here holds has no queue
    // to jump; a run it inherited from an earlier server is stopped first.
    let mut interrupted =
        interrupt && !drive.providers.has_resident(target_source, &target_id) && drive.providers.interrupt(target_source, &target_id);

    // The target's own account, model and permission mode, untouched; see
    // `bus_send_options`.
    let mut options = bus_send_options(drive, target_source, &target_id, target.file_path()).await;
    options.message_id = Some(qid.clone());
    options.queue_at = queue_end.into();
    options.interrupt = interrupt;
    // On record before it is handed over, so a turn that takes it at once
    // finds it.
    let input = from.note_input(drive, target_source, &target_id, &qid);
    let sent = match drive
        .providers
        .send_to_session(target_source, &target_id, target.cwd(), &wrapped, &options)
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

    let (delivery_status, steer_note) = settle(drive, target_source, &target_id, &qid, sent.queued, mode).await;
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
                mode.as_str(),
                queue_end.as_str(),
                delivery_status.as_str(),
            ),
            reason: reason.as_deref(),
            content: &message,
        },
    );
    global.request_refresh(Some((target_source, &target_id)));
    tracing::info!(
        from = %caller_ref,
        to = %target_ref,
        hop,
        delivery = mode.as_str(),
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
}
