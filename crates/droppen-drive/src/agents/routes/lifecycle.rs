//! Archiving and restoring owned agent sessions with busy checks and cleanup auditing.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gotcha::{Json, State};

use droppen_http::error::ApiError;
use droppen_http::extract::ApiJson;
use droppen_instance::paths::Paths;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::{ScopeFilter, SessionActivity, SessionStatus, SessionSummary, Source};

use crate::feed::global::GlobalFeed;
use crate::routes::DriveState;
use crate::schedule::store as schedules;

use super::super::store::{self, AgentSessionMeta, AuditAction};
use super::super::token::AgentsCaller;
use super::resolve::{is_chat, is_live_name_claimed_by_other, resolve_target, stable_name_of, validate_reason, AgentRequestCtx, ResolvedTarget};
use super::types::{ArchiveAgentSessionBody, ArchiveAgentSessionResponse, NamedSchedule, UnarchiveAgentSessionBody, UnarchiveAgentSessionResponse};
use super::MAX_REASON_CHARS;

#[cfg(not(test))]
const FORCE_ARCHIVE_SETTLE_ATTEMPTS: usize = 20;
#[cfg(not(test))]
const FORCE_ARCHIVE_SETTLE_STEP: Duration = Duration::from_millis(50);
#[cfg(test)]
const FORCE_ARCHIVE_SETTLE_ATTEMPTS: usize = 2;
#[cfg(test)]
const FORCE_ARCHIVE_SETTLE_STEP: Duration = Duration::from_millis(5);

#[cfg(any(test, feature = "test-support"))]
type TaskDoneWaiters = std::sync::Mutex<HashMap<(std::path::PathBuf, &'static str, String), tokio::sync::oneshot::Sender<()>>>;

#[cfg(any(test, feature = "test-support"))]
static TASK_DONE_WAITERS: std::sync::OnceLock<TaskDoneWaiters> = std::sync::OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
fn register_task_done_waiter(home: &std::path::Path, action: &'static str, target_ref: &str) -> tokio::sync::oneshot::Receiver<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    TASK_DONE_WAITERS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .expect("task done waiters poisoned")
        .insert((home.to_path_buf(), action, target_ref.to_string()), tx);
    rx
}

#[cfg(test)]
pub(super) fn register_archive_task_done_waiter(home: &std::path::Path, target_ref: &str) -> tokio::sync::oneshot::Receiver<()> {
    register_task_done_waiter(home, "archive", target_ref)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn register_unarchive_task_done_waiter(home: &std::path::Path, target_ref: &str) -> tokio::sync::oneshot::Receiver<()> {
    register_task_done_waiter(home, "unarchive", target_ref)
}

#[cfg(any(test, feature = "test-support"))]
struct TaskDoneGuard {
    home: std::path::PathBuf,
    action: &'static str,
    target_ref: String,
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TaskDoneGuard {
    fn drop(&mut self) {
        if let Some(map) = TASK_DONE_WAITERS.get() {
            if let Ok(mut guard) = map.lock() {
                if let Some(tx) = guard.remove(&(self.home.clone(), self.action, self.target_ref.clone())) {
                    let _ = tx.send(());
                }
            }
        }
    }
}

/// Runs a session lifecycle mutation inside a detached task so a disconnecting
/// HTTP/MCP caller never drops the provider future mid-flight (releasing
/// `SpawnGate` before blocking file moves finish) or skips post-op audit,
/// status-cache invalidation, and list refresh.
struct LifecycleTask {
    #[cfg(any(test, feature = "test-support"))]
    done_guard: TaskDoneGuard,
    failure_message: &'static str,
}

impl LifecycleTask {
    fn new(home: &std::path::Path, action: &'static str, target_ref: &str, failure_message: &'static str) -> Self {
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = (home, action, target_ref);
        Self {
            #[cfg(any(test, feature = "test-support"))]
            done_guard: TaskDoneGuard {
                home: home.to_path_buf(),
                action,
                target_ref: target_ref.to_string(),
            },
            failure_message,
        }
    }

    async fn run<T, F>(self, work: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: std::future::Future<Output = Result<T, ApiError>> + Send + 'static,
    {
        let failure_message = self.failure_message;
        let task = tokio::spawn(async move {
            #[cfg(any(test, feature = "test-support"))]
            let _done_guard = self.done_guard;
            work.await
        });
        task.await.map_err(|_| ApiError::internal(failure_message))?
    }
}

/// `POST /api/agents/sessions/archive` — archive any owned non-chat session.
///
/// Mirrors the UI's `POST /api/sessions/{source}/{id}/archive` path. Refuses
/// self-archiving (`400`) and refuses busy sessions or sessions with pending
/// permissions/questions (`409`) unless `force: true` is passed (in which case
/// any active turn is interrupted and unsteered queued messages are cleared
/// before calling the provider's archive hook).
pub async fn archive_agent_session(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<ArchiveAgentSessionBody>,
) -> Result<Json<ArchiveAgentSessionResponse>, ApiError> {
    let drive = &state.drive;
    let AgentRequestCtx {
        scope,
        sessions: owned_sessions,
        ..
    } = AgentRequestCtx::load(drive, &caller, ScopeFilter::Owned).await?;
    let reason = validate_reason(&body.reason)?;

    let eligible_targets: Vec<&SessionSummary> = owned_sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, scope, &eligible_targets, &all_meta).await?;
    let target_source = resolved.source();
    let target_id = resolved.id().to_string();
    let caller_ref = caller.key();

    if target_source == caller.source() && target_id == caller.id() {
        return Err(ApiError::bad_request("cannot archive your own session"));
    }

    let ask = ArchiveAsk {
        target_source,
        target_id,
        summary_busy: listed_busy(&resolved),
        caller_ref,
        reason,
        force: body.force,
    };
    let archived = archive_resolved(state.drive.clone(), state.global.clone(), ask).await?;
    Ok(Json(ArchiveAgentSessionResponse {
        schedules_targeting_session: schedules_left(&drive.paths, &archived.target),
        ..archived
    }))
}

/// The schedules that go on addressing `session`, for whoever just archived it.
/// The archive is done by then, so one that cannot be read is no reason to call
/// it failed.
fn schedules_left(paths: &Paths, session: &str) -> Vec<NamedSchedule> {
    let left = schedules::addressing(&schedules::db(paths), session).unwrap_or_else(|error| {
        tracing::warn!(session, %error, "cannot read which schedules an archived session leaves behind");
        Vec::new()
    });
    left.into_iter()
        .map(|stored| NamedSchedule {
            id: stored.id().to_string(),
            name: stored.body.map(|body| body.name).unwrap_or_default(),
        })
        .collect()
}

/// Whether the session list says `target` is busy.
fn listed_busy(target: &ResolvedTarget) -> bool {
    matches!(
        target,
        ResolvedTarget::Summary(s)
            if s.status == SessionStatus::Running
                || matches!(s.activity, SessionActivity::Working | SessionActivity::Queued)
    )
}

/// Why `target` is not idle, if it is not: a turn going on, messages waiting,
/// or a permission or a question open. One whose agent does not run is idle.
pub(crate) fn busy_reason(drive: &crate::Drive, target: &ResolvedTarget) -> Option<String> {
    let resident = drive.providers.resident_info(target.source(), target.id());
    let counts = AgentBusyCounts::snapshot(drive, target.source(), target.id(), listed_busy(target), resident.as_ref(), true);
    counts.is_busy().then(|| format!("{} is busy ({})", target.key(), counts.said()))
}

/// An archive whose target has been found.
pub(crate) struct ArchiveAsk {
    /// The session's CLI.
    pub(crate) target_source: Source,
    /// Its id.
    pub(crate) target_id: String,
    /// Whether the session list says it is busy.
    pub(crate) summary_busy: bool,
    /// Who asks, for the audit entry.
    pub(crate) caller_ref: String,
    /// Why, for the audit entry.
    pub(crate) reason: String,
    /// Whether a busy session is stopped and archived all the same.
    pub(crate) force: bool,
}

/// Interrupt a running session, drop unsteered queued messages, and wait
/// briefly for the run to settle before a forced archive.
async fn interrupt_for_force_archive(drive: &crate::Drive, ask: &ArchiveAsk, target_ref: &str) -> bool {
    drive.agent_status.archiving(target_ref, &ask.caller_ref);
    let interrupted = drive.providers.interrupt(ask.target_source, &ask.target_id);
    if let Some(info) = drive.providers.resident_info(ask.target_source, &ask.target_id) {
        for msg in info.queued_messages.iter().filter(|m| !m.steered) {
            let _ = drive.providers.drop_queued_message(ask.target_source, &ask.target_id, &msg.id).await;
        }
    }
    if interrupted {
        for _ in 0..FORCE_ARCHIVE_SETTLE_ATTEMPTS {
            if !drive.providers.is_running(ask.target_source, &ask.target_id) {
                break;
            }
            tokio::time::sleep(FORCE_ARCHIVE_SETTLE_STEP).await;
        }
    }
    interrupted
}

async fn archive_checked_for_agent(
    drive: &crate::Drive,
    ask: &ArchiveAsk,
    target_ref: &str,
    delegate_busy_check: bool,
) -> Result<droppen_provider::ArchiveCleanup, ApiError> {
    match drive.providers.archive_checked(ask.target_source, &ask.target_id).await {
        Ok(cleanup) => Ok(cleanup),
        Err(droppen_provider::ArchiveRefusal::Busy(msg)) if delegate_busy_check => Err(format_delegated_agent_busy_error(
            drive,
            ask.target_source,
            &ask.target_id,
            target_ref,
            ask.summary_busy,
            msg,
        )),
        Err(err) => Err(ApiError::conflict(err.into_message())),
    }
}

struct ArchiveAudit<'a> {
    caller_ref: &'a str,
    target_ref: &'a str,
    reason: &'a str,
    force: bool,
    interrupted: bool,
    cleanup: &'a droppen_provider::ArchiveCleanup,
}

fn record_archive_audit(drive: &crate::Drive, audit: &ArchiveAudit<'_>) {
    let &ArchiveAudit {
        caller_ref,
        target_ref,
        reason,
        force,
        interrupted,
        cleanup,
    } = audit;
    let mut audit_payload = format!("target={target_ref}\nforce={force}\ninterrupted={interrupted}\nreason={reason}");
    if !cleanup.cancelled_scheduled_tasks.is_empty() {
        audit_payload.push_str(&format!("\ncancelled_scheduled_tasks={}", cleanup.cancelled_scheduled_tasks.join(", ")));
    }
    if !cleanup.terminated_children.is_empty() {
        audit_payload.push_str(&format!("\nterminated_children={}", cleanup.terminated_children.join("; ")));
    }
    if !cleanup.surviving_children.is_empty() {
        audit_payload.push_str(&format!("\nsurviving_children={}", cleanup.surviving_children.join("; ")));
    }
    if let Some(force_killed) = cleanup.force_killed.as_deref() {
        audit_payload.push_str(&format!("\nforce_killed={force_killed}"));
    }
    store::record_audit(
        &drive.paths,
        &AuditAction {
            caller_ref,
            action: "archive_session",
            target_ref: Some(target_ref),
            request_id: None,
            summary: &format!(
                "archived session (force={force}, interrupted={interrupted}, cancelled_scheduled={}, terminated_children={}, surviving_children={}, force_killed={})",
                cleanup.cancelled_scheduled_tasks.len(),
                cleanup.terminated_children.len(),
                cleanup.surviving_children.len(),
                cleanup.force_killed.as_deref().unwrap_or("none"),
            ),
            reason: Some(reason),
            content: &audit_payload,
        },
    );
}

/// Archive the session `ask` names, as `archive_session` does once it has
/// found its target: refused while the session is busy unless `force`, its
/// cleanup done and an audit entry written when it goes through.
pub(crate) async fn archive_resolved(
    drive: Arc<crate::Drive>,
    global: Arc<GlobalFeed>,
    ask: ArchiveAsk,
) -> Result<ArchiveAgentSessionResponse, ApiError> {
    let target_ref = key_of(ask.target_source, &ask.target_id);
    let resident = drive.providers.resident_info(ask.target_source, &ask.target_id);
    // Delegate busy checking to the provider's driver ONLY when a live local
    // resident exists for this session; non-resident busy sessions (such as an
    // adopted legacy one-shot run or a terminal `--resume` session) and
    // non-delegating providers keep the route-level pre-check.
    let delegate_busy_check = !ask.force && resident.is_some() && drive.providers.archive_checks_busy(ask.target_source);

    if !ask.force && !delegate_busy_check {
        if let Some(err) = check_agent_archive_busy(
            &drive,
            ask.target_source,
            &ask.target_id,
            &target_ref,
            ask.summary_busy,
            resident.as_ref(),
        ) {
            return Err(err);
        }
    }

    // Detach archive execution + post-archive cleanup + status flush + audit
    // logging so an HTTP/MCP caller disconnecting mid-retirement never leaves
    // an archived session without its `agent_audit_log` entry (while refused
    // archives still write no audit entry).
    let detached = LifecycleTask::new(&drive.paths.home, "archive", &target_ref, "archive session task failed");
    detached
        .run(async move {
            let drive = &drive;
            let interrupted = if ask.force {
                interrupt_for_force_archive(drive, &ask, &target_ref).await
            } else {
                false
            };

            let cleanup = archive_checked_for_agent(drive, &ask, &target_ref, delegate_busy_check).await?;
            drive.mcp.revoke_session(ask.target_source, &ask.target_id);
            droppen_sessions::chat_delivery::prune_session(&drive.paths, ask.target_source, &ask.target_id);
            super::status::archived(drive, &target_ref).await;

            record_archive_audit(
                drive,
                &ArchiveAudit {
                    caller_ref: &ask.caller_ref,
                    target_ref: &target_ref,
                    reason: &ask.reason,
                    force: ask.force,
                    interrupted,
                    cleanup: &cleanup,
                },
            );
            global.request_refresh(None);
            tracing::info!(
                caller = %ask.caller_ref,
                target = %target_ref,
                force = ask.force,
                interrupted,
                cancelled_scheduled = cleanup.cancelled_scheduled_tasks.len(),
                terminated_children = cleanup.terminated_children.len(),
                surviving_children = cleanup.surviving_children.len(),
                force_killed = ?cleanup.force_killed,
                "agents: archived session"
            );

            Ok(ArchiveAgentSessionResponse {
                archived: true,
                target: target_ref,
                force: ask.force,
                interrupted,
                cancelled_scheduled_tasks: cleanup.cancelled_scheduled_tasks,
                terminated_children: cleanup.terminated_children,
                surviving_children: cleanup.surviving_children,
                force_killed: cleanup.force_killed,
                schedules_targeting_session: Vec::new(),
            })
        })
        .await
}

/// Why a schedule's session is not archived yet.
pub(crate) enum NotYet {
    /// `archive_session` would refuse it too: it is busy.
    Refused(ApiError),
    /// It is idle, but something may still come back to it
    /// ([`super::super::status::outstanding`]).
    Outstanding(String),
}

/// Archive a session a schedule started, its first turn over: the checks
/// `archive_session` makes, never forced, under the schedule's ref. A session
/// already archived is done. What the session list says of it counts toward
/// busy, as it does there.
///
/// One check more than there, where an agent decides: nothing may still be
/// outstanding around the session, or its news would find it archived.
pub(crate) async fn archive_for_schedule(
    drive: Arc<crate::Drive>,
    global: Arc<GlobalFeed>,
    source: Source,
    id: String,
    schedule_ref: String,
) -> Result<(), NotYet> {
    if drive.transcripts.is_archived(&drive.paths, source, &id).await {
        return Ok(());
    }
    if let Some(why) = super::super::status::outstanding(&drive, &key_of(source, &id)).await {
        return Err(NotYet::Outstanding(why));
    }
    let summary_busy = drive
        .transcripts
        .find_summary(&drive.paths, source, &id)
        .await
        .is_some_and(|s| s.status == SessionStatus::Running || matches!(s.activity, SessionActivity::Working | SessionActivity::Queued));
    let ask = ArchiveAsk {
        target_source: source,
        target_id: id,
        summary_busy,
        caller_ref: schedule_ref,
        reason: "the schedule archives the sessions it starts once their turn is over".to_string(),
        force: false,
    };
    archive_resolved(drive, global, ask).await.map(|_| ()).map_err(NotYet::Refused)
}

struct AgentBusyCounts {
    running: bool,
    queued: usize,
    pending_permissions: usize,
    pending_questions: usize,
}

impl AgentBusyCounts {
    fn snapshot(
        drive: &crate::Drive,
        target_source: Source,
        target_id: &str,
        summary_busy: bool,
        resident: Option<&droppen_sessions::ResidentInfo>,
        include_resident_phase: bool,
    ) -> Self {
        let queued = resident.map_or(0, |r| r.queued as usize);
        let phase_busy = include_resident_phase && resident.is_some_and(|r| r.phase != droppen_sessions::ResidentPhase::Idle);
        let running = drive.providers.is_running(target_source, target_id) || phase_busy || summary_busy;
        let caps = drive.providers.capabilities(target_source);
        let pending_permissions = if caps.permissions {
            drive.injections.host.permissions().pending_for(target_id).len()
        } else {
            0
        };
        let pending_questions = if caps.questions {
            drive.injections.host.questions().pending_for(target_id).len()
        } else {
            0
        };
        Self {
            running,
            queued,
            pending_permissions,
            pending_questions,
        }
    }

    fn is_busy(&self) -> bool {
        self.running || self.queued > 0 || self.pending_permissions > 0 || self.pending_questions > 0
    }

    fn said(&self) -> String {
        format!(
            "running={}, queued={}, pendingPermissions={}, pendingQuestions={}",
            self.running, self.queued, self.pending_permissions, self.pending_questions
        )
    }

    fn conflict(&self, target_ref: &str) -> ApiError {
        ApiError::conflict(format!(
            "target session {target_ref} is busy ({}); pass force=true to interrupt and archive",
            self.said()
        ))
    }
}

fn check_agent_archive_busy(
    drive: &crate::Drive,
    target_source: Source,
    target_id: &str,
    target_ref: &str,
    summary_busy: bool,
    resident: Option<&droppen_sessions::ResidentInfo>,
) -> Option<ApiError> {
    let counts = AgentBusyCounts::snapshot(drive, target_source, target_id, summary_busy, resident, false);
    counts.is_busy().then(|| counts.conflict(target_ref))
}

fn format_delegated_agent_busy_error(
    drive: &crate::Drive,
    target_source: Source,
    target_id: &str,
    target_ref: &str,
    summary_busy: bool,
    provider_msg: String,
) -> ApiError {
    let resident = drive.providers.resident_info(target_source, target_id);
    let has_background = resident.as_ref().is_some_and(|r| r.background > 0 || r.awaiting_background);
    let mut counts = AgentBusyCounts::snapshot(drive, target_source, target_id, summary_busy, resident.as_ref(), true);
    // Background-only refusal matches main: `force=true` does not stop tracked
    // background tasks, so preserve the provider's explanation rather than
    // suggesting `force=true`.
    if !counts.is_busy() {
        if has_background {
            return ApiError::conflict(provider_msg);
        }
        counts.running = true;
    }
    counts.conflict(target_ref)
}

/// Resolve an archived owned target by `<source>/<id>`, `agentName`, or `@agentName`.
fn resolve_archived_target(
    raw: &str,
    archived: &[SessionSummary],
    all_meta: &HashMap<String, AgentSessionMeta>,
    all_names: &HashMap<String, droppen_sessions::agent_names::StoredAgentNames>,
) -> Result<(Source, String), ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("target is required"));
    }
    if let Some(parsed) = AgentsCaller::parse(trimmed) {
        if let Some(found) = archived.iter().find(|s| s.source == parsed.source() && s.id == parsed.id()) {
            return Ok((found.source, found.id.clone()));
        }
        return Err(ApiError::not_found(format!("archived session not found: {trimmed}")));
    }

    let name = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if name.is_empty() {
        return Err(ApiError::bad_request("target is required"));
    }

    // Tier 1: canonical stable name (`unique canonical hit > unique live hit > 409`).
    let mut matches: Vec<(Source, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for s in archived {
        let key = key_of(s.source, &s.id);
        if stable_name_of(&key, all_names, all_meta) == Some(name) && seen.insert(key) {
            matches.push((s.source, s.id.clone()));
        }
    }
    match matches.len() {
        1 => return Ok(matches.into_iter().next().expect("one archived canonical match")),
        n if n > 1 => {
            let mut refs: Vec<String> = matches.iter().map(|(s, id)| key_of(*s, id)).collect();
            refs.sort();
            return Err(ApiError::conflict(format!(
                "multiple archived sessions share agent name '{name}'; specify one of: {}",
                refs.join(", ")
            )));
        }
        _ => {}
    }

    // Tier 2: live name fallback only when no session (active or archived)
    // owns `name` canonically.
    let mut live_matches: Vec<(Source, String)> = Vec::new();
    let mut live_seen: HashSet<String> = HashSet::new();
    for s in archived {
        if s.agent_name.as_deref() == Some(name) {
            let key = key_of(s.source, &s.id);
            if is_live_name_claimed_by_other(&key, name, all_names, all_meta) {
                continue;
            }
            if live_seen.insert(key) {
                live_matches.push((s.source, s.id.clone()));
            }
        }
    }
    match live_matches.len() {
        1 => Ok(live_matches.into_iter().next().expect("one archived live match")),
        0 => Err(ApiError::not_found(format!("archived agent not found: {trimmed}"))),
        _ => {
            let mut refs: Vec<String> = live_matches.iter().map(|(s, id)| key_of(*s, id)).collect();
            refs.sort();
            Err(ApiError::conflict(format!(
                "multiple archived sessions share agent name '{name}'; specify one of: {}",
                refs.join(", ")
            )))
        }
    }
}

/// `POST /api/agents/sessions/unarchive` — restore an archived owned non-chat session.
pub async fn unarchive_agent_session(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<UnarchiveAgentSessionBody>,
) -> Result<Json<UnarchiveAgentSessionResponse>, ApiError> {
    let drive = &state.drive;
    let AgentRequestCtx {
        bindings,
        sessions: owned_sessions,
        ..
    } = AgentRequestCtx::load(drive, &caller, ScopeFilter::Owned).await?;

    let reason = body.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if let Some(ref r) = reason {
        if r.chars().count() > MAX_REASON_CHARS {
            return Err(ApiError::bad_request(format!("reason exceeds the {MAX_REASON_CHARS} character limit")));
        }
    }

    let archived_owned: Vec<SessionSummary> = drive
        .transcripts
        .list_archived(&drive.paths, &bindings, None, ScopeFilter::Owned)
        .await
        .into_iter()
        .filter(|s| !is_chat(&drive.paths, s))
        .collect();
    let all_meta = store::all_meta(&drive.paths);
    let all_names = droppen_sessions::agent_names::all(&drive.paths);

    let (target_source, target_id) = match resolve_archived_target(&body.target, &archived_owned, &all_meta, &all_names) {
        Ok(found) => found,
        Err(err) => {
            if let Some(parsed) = AgentsCaller::parse(body.target.trim()) {
                let is_active_owned = owned_sessions
                    .iter()
                    .any(|s| s.source == parsed.source() && s.id == parsed.id() && !is_chat(&drive.paths, s));
                if is_active_owned {
                    return Err(ApiError::conflict(format!("session {} is not archived", parsed.key())));
                }
            }
            return Err(err);
        }
    };
    let target_ref = key_of(target_source, &target_id);
    let caller_ref = caller.key();

    // Detach unarchive execution + status-cache invalidation + audit logging +
    // list refresh so an HTTP/MCP caller disconnecting mid-restore never drops
    // `SpawnGate` while a blocking move is still in flight or skips audit and
    // refresh (while refused unarchives still perform none of those side effects).
    let detached = LifecycleTask::new(&drive.paths.home, "unarchive", &target_ref, "unarchive session task failed");
    let drive = state.drive.clone();
    let global = state.global.clone();
    let unarchived = detached
        .run(async move {
            drive
                .providers
                .unarchive(target_source, &target_id)
                .await
                .map_err(ApiError::conflict)?;
            drive.agent_status.invalidate();

            let audit_payload = format!("target={target_ref}\nreason={}", reason.as_deref().unwrap_or(""));
            store::record_audit(
                &drive.paths,
                &AuditAction {
                    caller_ref: &caller_ref,
                    action: "unarchive_session",
                    target_ref: Some(&target_ref),
                    request_id: None,
                    summary: "unarchived session",
                    reason: reason.as_deref(),
                    content: &audit_payload,
                },
            );
            global.request_refresh(None);
            tracing::info!(caller = %caller_ref, target = %target_ref, "agents: unarchived session");

            Ok(UnarchiveAgentSessionResponse {
                unarchived: true,
                target: target_ref,
            })
        })
        .await?;

    Ok(Json(unarchived))
}
