//! A schedule that sends a message to a session that is there.
//!
//! It goes the way `send_message` goes ([`deliver`]): to the same sessions,
//! refused in the same words, on the target's own login, model and permission
//! mode, with an agent that is not running started for it. What differs is the
//! sender. The envelope is the server's, and names the schedule, its run and
//! who wrote the message; there is no steering and no interrupting, only the
//! end of the target's queue; and the limits are a schedule's own
//! (`agents::bus`).
//!
//! # When it is checked
//!
//! When it is saved, for what will not change by itself: that the session is
//! there, is Droppen's, is no instant chat and is not archived ([`checked`]).
//! And again at each run, when it may have been archived, or be open in a
//! terminal: that run fails and says so, and the next one tries again.
//!
//! # A session that is busy
//!
//! `ifBusy` says whether the message waits its turn there or the run is
//! skipped. Either way a schedule never has two messages waiting with one
//! session: a run skips while the last one it sent there is still queued, and
//! two runs at once send one between them. A message on its way to a session
//! the schedule has since been turned away from holds back nothing.
//!
//! # Once
//!
//! A run is on its way before it is recorded, so a server that stops in
//! between has a run nobody hears of. It is not sent again: twice is worse
//! than not at all, for a start as for a message.
//!
//! [`deliver`]: crate::agents::routes::deliver

use droppen_http::error::ApiError;
use droppen_http::openapi_ext::Optional;

use super::approval::Writer;
use super::launch::{refusal_text, run_ref};
use super::model::{Body, ScheduleAction, ScheduleIfBusy, ScheduleOverlap, ScheduleRun, ScheduleRunStatus, SendMessageAction};
use super::runner::{failed, record, Claim};
use super::store::Run;
use super::{store, ScheduleState};
use crate::agents::routes::deliver::{self, Delivery, ResolvedTarget, Sender};
use crate::agents::routes::start::ScheduleRunRef;
use crate::agents::routes::{busy_reason, start, SendDeliveryMode};

/// Who wrote a person's message, as it is stored and its envelope says it.
const A_PERSON: &str = "user";
/// What the envelope of a message says that has no author on record. Nothing
/// here writes one without, so it is no person's until somebody says so.
const UNKNOWN: &str = "unknown";

/// `action`, checked as `send_message` checks what it is to send, with its
/// session's ref for whatever name it was given.
pub(super) async fn checked(state: &ScheduleState, action: SendMessageAction) -> Result<SendMessageAction, ApiError> {
    let message = start::checked_prompt("message", &action.message)?.to_string();
    Ok(SendMessageAction {
        target: receiver(state, &action.target).await?,
        message,
        if_busy: action.if_busy,
    })
}

/// The ref of `session`, which is to be told when a schedule's runs fail,
/// checked as one a message goes to.
pub(super) async fn receiver(state: &ScheduleState, session: &str) -> Result<String, ApiError> {
    let session = deliver::find(&state.drive, session).await?;
    deliver::check_receives(&state.drive, &session)?;
    Ok(session.key())
}

/// Hold `body`, whose action was just changed or its `overlap` asked to be
/// `overlap`, to what a schedule that sends a message is: it starts no
/// session, so it has none of what is about one.
pub(super) fn settle(body: &mut Body, overlap: Option<ScheduleOverlap>) -> Result<(), ApiError> {
    let Some(ScheduleAction::SendMessage(_)) = body.action() else {
        return Ok(());
    };
    if overlap == Some(ScheduleOverlap::Allow) {
        return Err(ApiError::bad_request(
            "`overlap` is about the sessions a schedule starts; what a message does while its session is busy is the action's `ifBusy`, `queue` or `skip`",
        ));
    }
    body.overlap = Some(ScheduleOverlap::Skip);
    body.legacy_start = false;
    Ok(())
}

/// Note `writer` as who the message of `body` is from, if it changed what it
/// says or whom it goes to; `before` is the action it had. Another time, name
/// or `ifBusy` is no other message, and neither is the same one sent again.
pub(super) fn note_author(body: &mut Body, before: Option<&ScheduleAction>, writer: &Writer) {
    let Some(ScheduleAction::SendMessage(after)) = body.action() else {
        return body.set_written_by(None);
    };
    let same = matches!(before, Some(ScheduleAction::SendMessage(before)) if before.target == after.target && before.message == after.message);
    if !same {
        body.set_written_by(Some(match writer {
            Writer::Person(_) => A_PERSON,
            Writer::Agent(who) => who,
        }));
    }
}

/// Send the message `claim` is for, and record what came of it.
///
/// On a task of its own, as `send_message` is: a person's "run now" may be
/// gone before an agent has started, and what was sent is recorded all the
/// same.
pub(super) async fn send(state: &ScheduleState, claim: &Claim, action: SendMessageAction) -> Option<ScheduleRun> {
    let (state, claim) = (state.clone(), claim.clone());
    let sent = tokio::spawn(async move { send_now(&state, &claim, action).await });
    sent.await.unwrap_or_else(|error| {
        tracing::error!(%error, "a schedule's message could not be sent");
        None
    })
}

async fn send_now(state: &ScheduleState, claim: &Claim, action: SendMessageAction) -> Option<ScheduleRun> {
    let run = run_ref(claim);
    let Some(sending) = state.drive.agents.sending(&run.schedule_ref()) else {
        return skipped(state, claim, "another run of this schedule is sending its message just now".to_string()).await;
    };
    let why = match hand_over(state, claim, run, action).await {
        // Recorded before `sending` goes: that is what the next run looks at.
        Ok(done) => return record(state, claim, done).await,
        Err(why) => why,
    };
    // Nothing is on its way. Telling a phone of it takes as long as it takes,
    // and whoever puts it right meanwhile can run the schedule again.
    drop(sending);
    match why {
        NotSent::HeldBack(why) => skipped(state, claim, why).await,
        NotSent::Refused(refusal) => failed(state, claim, refusal_text(&refusal)).await,
    }
}

/// Why a run sent nothing.
enum NotSent {
    /// It is not its turn: its session is busy, or its last message waits.
    HeldBack(String),
    /// It could not.
    Refused(ApiError),
}

impl From<ApiError> for NotSent {
    fn from(refusal: ApiError) -> Self {
        Self::Refused(refusal)
    }
}

/// Hand the message of `run`, which `claim` made, to its session; the run to
/// record for it.
async fn hand_over(state: &ScheduleState, claim: &Claim, run: ScheduleRunRef, action: SendMessageAction) -> Result<Run, NotSent> {
    let target = find(state, &action.target).await?;
    if let Some(why) = held_back(state, claim, &action, &target) {
        return Err(NotSent::HeldBack(why));
    }
    let delivery = Delivery {
        from: Sender::Schedule {
            run,
            written_by: claim.written_by.clone().unwrap_or_else(|| UNKNOWN.to_string()),
        },
        target,
        message: action.message,
        mode: SendDeliveryMode::Queue,
        queue_position: None,
        reason: None,
    };
    let sent = deliver::deliver(state.drive.clone(), state.global.clone(), delivery).await?;
    tracing::info!(schedule = %claim.name, session = %sent.target, queued = sent.queued, "a schedule sent its message");
    let status = match sent.queued {
        true => ScheduleRunStatus::Queued,
        false => ScheduleRunStatus::Delivered,
    };
    let mut done = claim.run(status, Some(sent.target), None);
    done.set_qid(sent.qid);
    Ok(done)
}

/// The session `target` is, if it can take a message now.
pub(super) async fn find(state: &ScheduleState, target: &str) -> Result<ResolvedTarget, ApiError> {
    let target = deliver::find(&state.drive, target).await?;
    deliver::check_receives(&state.drive, &target)?;
    deliver::check_sendable(&state.drive, &target)?;
    Ok(target)
}

/// Why this run sends nothing, if it does not.
fn held_back(state: &ScheduleState, claim: &Claim, action: &SendMessageAction, target: &ResolvedTarget) -> Option<String> {
    let last = store::db(&state.paths)
        .schedules_read(|s| store::newest_message(s, &claim.schedule_id, &target.key()))
        .unwrap_or_else(|error| {
            tracing::warn!(schedule = %claim.name, %error, "cannot read a schedule's last message");
            None
        });
    let waits = |qid: &str| state.drive.providers.holds_queued(target.source(), target.id(), qid);
    if last.and_then(|run| run.body().qid.clone()).is_some_and(|qid| waits(&qid)) {
        return Some(format!("its last message to {} is still in that session's queue", target.key()));
    }
    match action.if_busy {
        Optional(Some(ScheduleIfBusy::Skip)) => busy_reason(&state.drive, target),
        Optional(Some(ScheduleIfBusy::Queue) | None) => None,
    }
}

/// Record a run that sent nothing because of `why`.
async fn skipped(state: &ScheduleState, claim: &Claim, why: String) -> Option<ScheduleRun> {
    tracing::info!(schedule = %claim.name, reason = %why, "a schedule does not send its message this time");
    let mut run = claim.run(ScheduleRunStatus::SkippedBusy, None, None);
    run.set_warning(Some(why));
    record(state, claim, run).await
}
