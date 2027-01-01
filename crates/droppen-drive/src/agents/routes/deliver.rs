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
use droppen_sessions::{ScopeFilter, SessionSummary, Source};

use crate::feed::global::GlobalFeed;
use crate::Drive;

use super::super::bus::{
    wrap_cross_session_message, wrap_schedule_failure, wrap_scheduled_message, DeliveryReservation, ScheduledMessageReservation, ThrottleError,
};
use super::super::store::{self, AgentSessionMeta, AuditAction};
use super::super::token::AgentsCaller;
use super::resolve::{bus_send_options, can_receive, is_chat, listed, resolve_target, sender_display_name};
use super::start::ScheduleRunRef;
use super::types::{QueuePosition, SendAgentMessageResponse, SendDeliveryMode, SendDeliveryStatus};

pub(crate) use super::resolve::ResolvedTarget;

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
    /// A schedule whose time came.
    Schedule {
        /// The run.
        run: ScheduleRunRef,
        /// Who wrote the message, as its envelope says it.
        written_by: String,
    },
    /// A schedule that is to tell the target what is wrong with a run of its:
    /// the message is that reason.
    ScheduleFailure {
        /// The run.
        run: ScheduleRunRef,
        /// Whether it did what it is for all the same.
        started: bool,
    },
}

/// The place a message takes in its sender's rate limits.
enum Place<'a> {
    /// A session's: the pair's minute, and a hop of its chain.
    Session(DeliveryReservation<'a>),
    /// A schedule's: the pair's minute and the target's hour.
    Schedule(ScheduledMessageReservation<'a>),
}

impl Place<'_> {
    /// The hop the message is; a timer's is none.
    fn hop(&self) -> u32 {
        match self {
            Self::Session(place) => place.hop(),
            Self::Schedule(_) => 0,
        }
    }

    /// Keep it: the message was handed over.
    fn commit(self) {
        match self {
            Self::Session(place) => place.commit(),
            Self::Schedule(place) => place.commit(),
        }
    }

    /// Give it back: the message was not handed over.
    fn rollback(self) {
        match self {
            Self::Session(place) => place.rollback(),
            Self::Schedule(place) => place.rollback(),
        }
    }
}

/// How a message was handed over, for the audit log.
struct Handed {
    mode: SendDeliveryMode,
    queue_end: QueuePosition,
    status: SendDeliveryStatus,
    hop: u32,
    interrupted: bool,
}

impl Sender {
    /// The ref the audit log names.
    fn caller_ref(&self) -> String {
        match self {
            Self::Session { caller, .. } => caller.key(),
            Self::Schedule { run, .. } | Self::ScheduleFailure { run, .. } => run.schedule_ref(),
        }
    }

    /// Take a place in the sender's rate limit for `target_ref`.
    fn reserve<'a>(&self, drive: &'a Drive, target_ref: &str) -> Result<Place<'a>, ApiError> {
        let (bus, now) = (&drive.agents, Instant::now());
        let place = match self {
            Self::Session { caller, .. } => bus.reserve(&caller.key(), target_ref, now).map(Place::Session),
            Self::Schedule { run, .. } | Self::ScheduleFailure { run, .. } => {
                bus.reserve_scheduled_message(&run.schedule_ref(), target_ref, now).map(Place::Schedule)
            }
        };
        place.map_err(|err| {
            let why = match (err, self) {
                (ThrottleError::RateLimited, Self::Session { .. }) => {
                    "cross-session rate limit reached for this target; wait before sending again".to_string()
                }
                (ThrottleError::RateLimited, Self::Schedule { .. } | Self::ScheduleFailure { .. }) => {
                    "this schedule has sent its session as many messages as a minute takes; wait before running it again".to_string()
                }
                (ThrottleError::ScheduledMessageRateLimited, _) => format!(
                    "the hourly limit on messages schedules send to one session ({}/hour) is reached for {target_ref}",
                    bus.limits().max_scheduled_messages_per_hour.unwrap_or(0)
                ),
                // Other calls' quotas. Named rather than `_`, so a new refusal
                // has to be placed here.
                (
                    ThrottleError::StartRateLimited
                    | ThrottleError::ActiveSpawnLimitExceeded
                    | ThrottleError::AnswerRateLimited
                    | ThrottleError::ScheduledStartRateLimited,
                    _,
                ) => "agent bus rate limit reached".to_string(),
            };
            ApiError::new(StatusCode::TOO_MANY_REQUESTS, why)
        })
    }

    /// `message` in its envelope.
    fn wrap(&self, drive: &Drive, hop: u32, message: &str) -> String {
        match self {
            Self::Session { caller, summary, meta } => {
                let from_name = sender_display_name(&drive.paths, caller, summary.as_ref(), meta.as_ref());
                wrap_cross_session_message(&caller.key(), &from_name, hop, message)
            }
            Self::Schedule { run, written_by } => wrap_scheduled_message(&run.named(), written_by, message),
            Self::ScheduleFailure { run, started } => wrap_schedule_failure(&run.named(), *started, message),
        }
    }

    /// Put the message on record as an input of the target's; its token back.
    fn note_input(&self, drive: &Drive, source: Source, id: &str, qid: &str) -> u64 {
        match self {
            // The message carries the depth of the caller's turn into the
            // target's, and the caller now waits for the target.
            Self::Session { caller, .. } => super::status::note_bus_input(drive, source, id, Some(qid), &caller.key()),
            // Nobody waits for the target, and no person spoke: the chain it
            // is in goes on where it is, neither longer nor started over.
            Self::Schedule { .. } | Self::ScheduleFailure { .. } => drive.agent_status.note_plugin_input(source, id, Some(qid)),
        }
    }

    /// What the audit log says of the message.
    fn summary(&self, handed: &Handed) -> String {
        let status = handed.status.as_str();
        match self {
            Self::Session { .. } => format!(
                "sent cross-session message (delivery={}, queue={}, status={status}, hop={}, interrupted={})",
                handed.mode.as_str(),
                handed.queue_end.as_str(),
                handed.hop,
                handed.interrupted
            ),
            Self::Schedule { run, written_by } => format!(
                "sent a schedule's message (status={status}, run={}, trigger={}, written-by={written_by})",
                run.run_id, run.trigger
            ),
            Self::ScheduleFailure { run, .. } => {
                format!(
                    "sent a schedule's failure notice (status={status}, run={}, trigger={})",
                    run.run_id, run.trigger
                )
            }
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

/// The session `target` names, by its ref or its agent name, for a sender that
/// is no session itself. An archived one is refused as that: a schedule may
/// have been set for it long before.
pub(crate) async fn find(drive: &Drive, target: &str) -> Result<ResolvedTarget, ApiError> {
    if let Some(session) = AgentsCaller::parse(target.trim()) {
        if drive.transcripts.is_archived(&drive.paths, session.source(), session.id()).await {
            return Err(ApiError::conflict(format!("the session {} is archived", session.key())));
        }
    }
    let scope = ScopeFilter::Owned;
    let (_, sessions) = listed(drive, scope).await;
    let eligible: Vec<&SessionSummary> = sessions.iter().filter(|session| !is_chat(&drive.paths, session)).collect();
    resolve_target(drive, target, scope, &eligible, &store::all_meta(&drive.paths)).await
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
            summary: &from.summary(&Handed {
                mode,
                queue_end,
                status: delivery_status,
                hop,
                interrupted,
            }),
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
