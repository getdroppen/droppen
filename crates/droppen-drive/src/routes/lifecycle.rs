//! Session lifecycle and queue-control routes: interrupt, stop background
//! task, queue drop/steer, pin, rename, and archive.

#[cfg(test)]
use std::path::{Path, PathBuf};

use gotcha::{api, Json, Schematic, State};
use serde::{Deserialize, Serialize};

use super::{writable_session, DriveState, QueuePath, SessionRename, TaskPath};
use droppen_http::error::{ApiError, Hinted};
use droppen_http::extract::{ApiJson, ApiPath};
use droppen_http::SendResult;
use droppen_sessions::Source;

/// Kill the CLI run remote-hand started for this session.
#[api(
    id = "interrupt_session",
    group = "sessions",
    summary = "Interrupt a run",
    responses(200 = "The CLI run remote-hand started for this session was killed"),
    errors(409 = "No remote-hand message is running for this session")
)]
pub async fn interrupt_session(
    State(state): State<DriveState>,
    ApiPath((source, id)): ApiPath<(Source, String)>,
) -> Result<Json<SendResult>, ApiError> {
    if !state.drive.providers.interrupt(source, &id) {
        return Err(ApiError::conflict("no running message to interrupt"));
    }
    Ok(Json(SendResult { accepted: true }))
}

/// Ask claude to stop one background task, leaving the turn in flight alone.
///
/// Separate from [`interrupt_session`] because they are separate verbs. Stop
/// ends the turn and leaves every background task running; this ends one task
/// and leaves the turn — and the other tasks — running. Neither substitutes for
/// the other, and the panel draws them in different places for that reason.
///
/// `accepted` means the request went to claude, not that the task is dead. The
/// CLI reports that by publishing its task list again without the task in it,
/// which reaches the client over the session stream it is already reading — so
/// the row disappearing is the confirmation, and a row that stays is a stop that
/// did not take.
#[api(id = "stop_background_task", group = "sessions", summary = "Stop one background task")]
pub async fn stop_background_task(
    State(state): State<DriveState>,
    ApiPath(TaskPath { source, id, task_id }): ApiPath<TaskPath>,
) -> Result<Json<SendResult>, ApiError> {
    match state.drive.providers.stop_background_task(source, &id, &task_id) {
        droppen_provider::StopTaskOutcome::Asked => Ok(Json(SendResult { accepted: true })),
        // 404 rather than 409: the task is not there to act on, most often
        // because it finished while the button was being pressed.
        droppen_provider::StopTaskOutcome::NoSuchTask => Err(ApiError::not_found("no such background task")),
        // Only a session this server is driving has a channel to ask down.
        droppen_provider::StopTaskOutcome::NoResident => Err(ApiError::conflict("this session has no live process to ask")),
    }
}

/// What the queue routes answer, out of what the driver did.
///
/// Every refusal is something the person who pressed the button has to be told,
/// and the two statuses say which kind it is: a `404` means the message is not
/// there to act on — usually because the turn in front of it ended while the
/// request was in flight — and a `409` means it is there and cannot be moved.
pub(super) fn queue_result(outcome: droppen_provider::QueueOutcome) -> Result<Json<SendResult>, ApiError> {
    use droppen_provider::QueueOutcome;
    match outcome {
        QueueOutcome::Refused { reason } => Err(ApiError::conflict(reason)),
        QueueOutcome::Done => Ok(Json(SendResult { accepted: true })),
        QueueOutcome::NoResident => Err(ApiError::not_found("this server holds no queue for that session")),
        QueueOutcome::Unknown => Err(ApiError::not_found("no such queued message; it may already have started")),
        QueueOutcome::AlreadySteered => Err(ApiError::conflict(
            "that message has already been handed to the CLI and cannot be taken back",
        )),
        // The one refusal a user cannot act on without knowing *which* setting
        // is in the way, so the driver's own comparison is carried through as
        // the hint. `error` keeps its exact sentence: it is what the schema
        // describes and what older clients display.
        QueueOutcome::NeedsRestart { differences } => Err(ApiError::refusal(
            gotcha::axum::http::StatusCode::CONFLICT,
            Hinted {
                error: "that message asks for different settings, so it needs a new process rather than a place in this one's queue",
                hint: &format!(
                    "it wants {differences}, and a process is only replaced between turns. \
                     The session will restart for it when the turn in flight ends — or press Stop, and it will start sooner."
                ),
            },
        )),
        QueueOutcome::Unreachable => Err(ApiError::conflict(
            "CLI delivery could not be confirmed; the message is retained in the queue",
        )),
    }
}

/// Take a message out of a session's queue before it is sent.
#[api(
    id = "drop_queued_message",
    group = "sessions",
    summary = "Drop a queued message",
    responses(200 = "The queued message was withdrawn before it reached the CLI"),
    errors(
        404 = "No queue for this session, or no message with that id: it may already have started",
        409 = "The message has already been steered into the CLI and cannot be taken back"
    )
)]
pub async fn drop_queued_message(
    State(state): State<DriveState>,
    ApiPath(QueuePath { source, id, qid }): ApiPath<QueuePath>,
) -> Result<Json<SendResult>, ApiError> {
    queue_result(state.drive.providers.drop_queued_message(source, &id, &qid).await)
}

/// Hand a queued message to claude now, ahead of the turn in flight.
///
/// Not an interrupt: the turn in flight is left alone and the message is
/// written into claude's stdin, where the CLI holds it and runs it as the next
/// turn — before anything else still queued. What it is for is the case a queue
/// cannot serve at all: an agent that has gone the wrong way, and a correction
/// that is worth nothing twenty minutes from now.
#[api(
    id = "steer_queued_message",
    group = "sessions",
    summary = "Steer a queued message",
    responses(200 = "The queued message was written to the CLI ahead of the turn in flight; it runs next"),
    errors(
        404 = "No queue for this session, or no message with that id: it may already have started",
        409 = "Already steered, or the message needs settings the running process was not started with"
    )
)]
pub async fn steer_queued_message(
    State(state): State<DriveState>,
    ApiPath(QueuePath { source, id, qid }): ApiPath<QueuePath>,
) -> Result<Json<SendResult>, ApiError> {
    queue_result(state.drive.providers.steer_queued_message(source, &id, &qid).await)
}

/// What applying a session's settings to its live process did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub enum SettingsApplied {
    /// The message parked waiting for the new settings went to a process
    /// started under them: it runs now. The process it replaced, its
    /// background tasks and its session-only scheduled tasks are gone.
    Restarted,
    /// The process has exited, and its background and scheduled tasks with it:
    /// the session's next message starts one under the settings it carries.
    Retired,
    /// Nothing needed doing: no process holds the session, or its CLI takes
    /// the settings with the next turn by itself (Codex, ACP agents).
    NotNeeded,
}

/// The answer to `POST /api/sessions/{source}/{id}/settings/apply`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ApplySettingsResult {
    /// What was done.
    pub applied: SettingsApplied,
}

/// Have a session's live process take the session's settings now.
///
/// A Claude Code process takes its model, effort and permission mode on its
/// command line, so a changed setting otherwise waits for the next message —
/// and for any background work the process is minding. This is the explicit
/// "apply now": a message parked for the new settings is restarted for, and
/// an idle process is retired so the next message starts one under them.
/// Either ends the process' background and session-only scheduled tasks
/// (`resident.background`, `resident.scheduled`); asking the user first is
/// the client's part. Answered once done: the replacement has the message, or
/// the retired process has exited.
#[api(
    id = "apply_session_settings",
    group = "sessions",
    summary = "Apply a session's settings now",
    responses(200 = "What was done: restarted for the parked message, retired the idle process, or nothing needed"),
    errors(409 = "Not now: a turn is running, a question or permission prompt is waiting, or the process could not be replaced; the error says which")
)]
pub async fn apply_session_settings(
    State(state): State<DriveState>,
    ApiPath((source, id)): ApiPath<(Source, String)>,
) -> Result<Json<ApplySettingsResult>, ApiError> {
    use droppen_provider::ApplyOutcome;
    let applied = match state.drive.providers.apply_settings(source, &id).await {
        ApplyOutcome::Restarted => SettingsApplied::Restarted,
        ApplyOutcome::Retired => SettingsApplied::Retired,
        ApplyOutcome::NotNeeded => SettingsApplied::NotNeeded,
        ApplyOutcome::Refused(reason) => return Err(ApiError::conflict(reason)),
    };
    if applied != SettingsApplied::NotNeeded {
        // The row's `resident` changed under it: say so now rather than at
        // the list's next poll.
        state.global.request_refresh(Some((source, &id)));
    }
    Ok(Json(ApplySettingsResult { applied }))
}

/// Desired sidebar pin state; PUT is idempotent.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct SessionPin {
    /// Whether this session should appear above unpinned sessions.
    pub pinned: bool,
}

/// Pin or unpin an owned session in this instance's sidebar.
#[api(
    id = "pin_session",
    group = "sessions",
    summary = "Pin a session",
    responses(200 = "The stored pin state"),
    errors(
        400 = "Invalid pin state or source",
        404 = "Session not found",
        409 = "The session belongs to another server (`external_session`)",
        500 = "Could not persist pin state"
    )
)]
pub async fn pin_session(
    State(state): State<DriveState>,
    ApiPath((source, id)): ApiPath<(Source, String)>,
    ApiJson(body): ApiJson<SessionPin>,
) -> Result<Json<SessionPin>, ApiError> {
    writable_session(&state.drive, source, &id).await?;
    droppen_sessions::pins::set(&state.paths, source, &id, body.pinned).map_err(|error| ApiError::internal(error.to_string()))?;
    state.global.request_refresh(Some((source, &id)));
    Ok(Json(body))
}

/// Set a session's display title.
#[api(
    id = "rename_session",
    group = "sessions",
    summary = "Rename a session",
    responses(200 = "The effective custom title (empty when reset to the derived one)"),
    errors(404 = "Session not found", 409 = "The session belongs to another server (`external_session`); titles are shared config")
)]
pub async fn rename_session(
    State(state): State<DriveState>,
    ApiPath((source, id)): ApiPath<(Source, String)>,
    ApiJson(body): ApiJson<SessionRename>,
) -> Result<Json<SessionRename>, ApiError> {
    let drive = &state.drive;
    if body.title.chars().count() > 200 {
        return Err(ApiError::bad_request("title is too long"));
    }
    // `titles.json` is shared by every instance, so a rename here is a rename
    // everywhere — including in the sidebar of the server that actually owns
    // this session.
    writable_session(drive, source, &id).await?;
    let trimmed = body.title.trim().to_string();
    drive
        .titles
        .set(source, &id, &trimmed)
        .await
        .map_err(|error| ApiError::not_found(error.to_string()))?;
    state.global.request_refresh(Some((source, &id)));
    Ok(Json(SessionRename { title: trimmed }))
}

/// Result of archiving a session.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveResult {
    /// Always `true` on HTTP 200.
    pub accepted: bool,
    /// Session-only scheduled tasks cancelled when the resident exited on archive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cancelled_scheduled_tasks: Vec<String>,
    /// Non-MCP child processes (`"pid N: <name>"`) confirmed stopped when the
    /// resident exited on archive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminated_children: Vec<String>,
    /// Non-MCP child processes (`"pid N: <name>"`) still running after the
    /// resident exited and `SIGTERM` grace elapsed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surviving_children: Vec<String>,
    /// Main resident process (`"pid N: <name>"`, basename only) force-killed
    /// with `SIGKILL` on explicit archive after ignoring `SIGTERM` during idle
    /// retirement (`TimedOut` exception only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_killed: Option<String>,
}

#[cfg(test)]
type ArchiveTaskDoneWaiters = std::sync::Mutex<std::collections::HashMap<(PathBuf, String), tokio::sync::oneshot::Sender<()>>>;

#[cfg(test)]
static ARCHIVE_TASK_DONE_WAITERS: std::sync::OnceLock<ArchiveTaskDoneWaiters> = std::sync::OnceLock::new();

#[cfg(test)]
pub(super) fn register_archive_task_done_waiter(home: &Path, target_ref: &str) -> tokio::sync::oneshot::Receiver<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    ARCHIVE_TASK_DONE_WAITERS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert((home.to_path_buf(), target_ref.to_string()), tx);
    rx
}

#[cfg(test)]
struct ArchiveTaskDoneGuard {
    home: PathBuf,
    target_ref: String,
}

#[cfg(test)]
impl Drop for ArchiveTaskDoneGuard {
    fn drop(&mut self) {
        if let Some(map) = ARCHIVE_TASK_DONE_WAITERS.get() {
            if let Ok(mut guard) = map.lock() {
                if let Some(tx) = guard.remove(&(self.home.clone(), self.target_ref.clone())) {
                    let _ = tx.send(());
                }
            }
        }
    }
}

/// Hide a session from the list.
#[api(
    id = "archive_session",
    group = "sessions",
    summary = "Archive a session",
    responses(200 = "Session archived (codex via the official CLI, claude via remote-hand's hidden list)"),
    errors(404 = "Session not found", 409 = "Archive failed, or the session belongs to another server (`external_session`)")
)]
pub async fn archive_session(
    State(state): State<DriveState>,
    ApiPath((source, id)): ApiPath<(Source, String)>,
) -> Result<Json<ArchiveResult>, ApiError> {
    // Both arms leave this server: claude's `archived.json` is shared config, and
    // codex's updates the user's own state through its App Server or CLI. Neither is this
    // server's to do for a session it did not make.
    writable_session(&state.drive, source, &id).await?;
    let log_id = id.clone();

    // Detach archive execution and post-archive cleanup so an HTTP caller
    // disconnecting mid-archive never skips permission/notice clearing, MCP
    // proxy token revocation, chat delivery pruning, or the session list refresh.
    let task = tokio::spawn(async move {
        #[cfg(test)]
        let _done_guard = ArchiveTaskDoneGuard {
            home: state.drive.paths.home.clone(),
            target_ref: droppen_sessions::attention::seen::key_of(source, &id),
        };
        let drive = &state.drive;
        let cleanup = drive.providers.archive(source, &id).await.map_err(ApiError::conflict)?;
        // Its extra MCP servers' proxy tokens go with it, whatever process holds them.
        drive.mcp.revoke_session(source, &id);
        // A chat's delivery rows have nothing left to annotate once it is hidden.
        droppen_sessions::chat_delivery::prune_session(&drive.paths, source, &id);
        // An archived session leaves the list, so nothing is named to wait for.
        state.global.request_refresh(None);
        Ok(Json(ArchiveResult {
            accepted: true,
            cancelled_scheduled_tasks: cleanup.cancelled_scheduled_tasks,
            terminated_children: cleanup.terminated_children,
            surviving_children: cleanup.surviving_children,
            force_killed: cleanup.force_killed,
        }))
    });

    task.await.map_err(|error| {
        tracing::error!(%source, id = %log_id, %error, "archive session task failed");
        ApiError::internal("archive session task failed")
    })?
}
