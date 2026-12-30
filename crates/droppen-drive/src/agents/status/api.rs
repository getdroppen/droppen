//! Driver alert wiring, background watcher lifecycle, recovery, and HTTP status routes.

use std::collections::BTreeSet;
use std::sync::{Arc, Weak};
use std::time::Instant;

use gotcha::{Json, State};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use droppen_base::time::now_ms;
use droppen_http::error::ApiError;
use droppen_http::extract::ApiJson;
use droppen_instance::db::scope::AGENT_STATUS_PENDING;
use droppen_instance::paths::Paths;
use droppen_provider::Alerts;
use droppen_sessions::account::{RotationOutcome, RotationTrigger};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::{DriverStates, InjectionRunState, ScopeFilter, SessionSummary, Source};

use crate::routes::DriveState;
use crate::Drive;

use super::super::routes::{is_chat, is_driven_readable_summary, resolve_target, validate_caller, AgentRequestCtx, ResolvedTarget};
use super::super::store::{self, AuditAction};
use super::super::token::AgentsCaller;
use super::delivery::{dispatch, send_receipts, Facts, Sending, Slot, SEND_PREFIX};
use super::poll::{busy_after, queued_of, tick, turn_ended_as, turn_notice};
use super::store::{effective_waiting_after, Held, WatchStore, HELD_PREFIX};
use super::{Drove, ErrorKind, InputKind, StatusEvent, TurnEnded, MAX_WAITING_AFTER_SECONDS, MIN_WAITING_AFTER_SECONDS, POLL_INTERVAL};

/// Choose which status events of another session (or `"*"` for all) the caller receives.
pub const AGENTS_STATUS_SUBSCRIBE_PATH: &str = "/api/agents/status/subscribe";
/// Wildcard target passed to `subscribe_status` to watch all Droppen-driven
/// sessions the caller can `read_session` (including future ones, never itself).
pub const WILDCARD_TARGET: &str = "*";
/// Turn the automatic receipts addressed to the caller as a `reportTo` on or off.
pub const AGENTS_STATUS_RECEIPTS_PATH: &str = "/api/agents/status/receipts";

/// Session `caller` is sending `(source, id)` an agent message (`qid`, when
/// it has one), starting it, or answering for it: the input carries the
/// depth of the turn `caller` is in, so the chain it continues stays counted,
/// and `caller` now waits for `(source, id)` to settle. Its token back.
pub(in crate::agents) fn note_bus_input(drive: &Drive, source: Source, id: &str, qid: Option<&str>, caller: &str) -> u64 {
    let queued = queued_of(drive, caller);
    let target = key_of(source, id);
    let mut tracker = drive.agent_status.tracker();
    let depth = tracker
        .sessions
        .get(caller)
        .map_or(0, |track| track.current_depth(&queued, Instant::now()));
    tracker.link(caller, &target);
    tracker.note_input(&target, qid, InputKind::Bus, None, depth)
}

// ------------------------------------------------------------------ wiring

/// The drivers' alerts with status receipts beside them: every alert reaches
/// `inner` exactly as it came, and then a turn's end is read for the sessions
/// that watch it, on a task of its own so the driver is not held up, and an
/// account move is noted for the failed turn it answers.
pub fn alerts(inner: Arc<dyn Alerts>, drive: &Arc<Drive>) -> Arc<dyn Alerts> {
    Arc::new(StatusAlerts {
        inner,
        drive: Arc::downgrade(drive),
    })
}

struct StatusAlerts {
    inner: Arc<dyn Alerts>,
    drive: Weak<Drive>,
}

impl Alerts for StatusAlerts {
    fn turn(
        &self,
        paths: Arc<Paths>,
        source: Source,
        id: String,
        outcome: InjectionRunState,
        error: Option<String>,
        interrupted: bool,
        driver: DriverStates,
    ) {
        let ended = (outcome != InjectionRunState::Running).then(|| TurnEnded {
            outcome,
            error: error.clone(),
            interrupted,
            resident: driver.resident(source, &id),
            at: Instant::now(),
            at_ms: now_ms(),
            drove: Drove::default(),
        });
        let session = id.clone();
        // Update `tracker.alive` synchronously before spawning `turn_ended_as`
        // so an immediate post-turn resident exit racing with `tick` cannot
        // observe a stale `alive = true` and emit a spurious `exit` receipt.
        // Read `has_resident` BEFORE taking `tracker()` to preserve strict
        // lock ordering (never nest tracker -> provider server maps, N1).
        if let (Some(ended), Some(drive)) = (&ended, self.drive.upgrade()) {
            let subject = key_of(source, &session);
            let has_resident = drive.providers.has_resident(source, &session);
            let mut tracker = drive.agent_status.tracker();
            tracker.note_turn_ended(subject, has_resident, busy_after(ended), true);
        }
        self.inner.turn(paths, source, id, outcome, error, interrupted, driver);
        let Some(ended) = ended else { return };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let drive = self.drive.clone();
        runtime.spawn(async move {
            if let Some(drive) = drive.upgrade() {
                turn_ended_as(&drive, source, &session, ended).await;
            }
        });
    }

    fn question(&self, paths: Arc<Paths>, source: Source, id: String, question: String) {
        self.inner.question(paths, source, id, question);
    }

    fn rotation(&self, paths: Arc<Paths>, source: Source, id: String, outcome: RotationOutcome, trigger: RotationTrigger, text: String) {
        if let Some(drive) = self.drive.upgrade() {
            drive.agent_status.note_rotation(&key_of(source, &id), outcome, trigger, &text);
        }
        self.inner.rotation(paths, source, id, outcome, trigger, text);
    }

    fn retired(&self, source: Source, id: &str) {
        if let Some(drive) = self.drive.upgrade() {
            let subject = key_of(source, id);
            let mut tracker = drive.agent_status.tracker();
            tracker.note_turn_ended(subject, false, false, false);
        }
        self.inner.retired(source, id);
    }

    fn retire_timeout(&self, paths: Arc<Paths>, source: Source, id: String, message: String) {
        self.inner.retire_timeout(paths, source, id.clone(), message.clone());
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let drive = self.drive.clone();
        runtime.spawn(async move {
            if let Some(drive) = drive.upgrade() {
                report_retire_timeout(&drive, source, &id, &message).await;
            }
        });
    }
}

async fn report_retire_timeout(drive: &Arc<Drive>, source: Source, id: &str, message: &str) {
    let subject = key_of(source, id);
    let store = WatchStore(&drive.paths);
    let wildcard = store.wildcard_for_subject(drive, source, id).await;
    let found = store.watchers_of(&subject, &wildcard);
    let receivers: Vec<String> = found
        .iter()
        .filter(|w| w.events.contains(&StatusEvent::Error))
        .map(|w| w.receiver.clone())
        .collect();
    if receivers.is_empty() {
        return;
    }
    let at_ms = now_ms();
    let facts = Facts::read(drive, source, id).await;
    let notice = turn_notice(&subject, StatusEvent::Error, Some(ErrorKind::Failed), at_ms, Some(message), facts, 0);
    send_receipts(drive, Slot::Sent(at_ms), notice, receivers, &Drove::default()).await;
}

/// Look for exits, long waits and settled `turn_end`s every [`POLL_INTERVAL`]
/// (`DROPPEN_AGENT_STATUS_POLL_MS`) until `cancel`, or until the drive is gone.
/// `cancel` also stops the receipts' retries.
pub fn watch(drive: &Arc<Drive>, cancel: CancellationToken) {
    let _ = drive.agent_status.cancel.set(cancel.clone());
    let weak = Arc::downgrade(drive);
    let every = droppen_provider::env_ms("DROPPEN_AGENT_STATUS_POLL_MS", POLL_INTERVAL);
    let drive = drive.clone();
    tokio::spawn(async move {
        // What the last run left unsent goes first.
        restore(&drive).await;
        drop(drive);
        let drive = weak;
        let mut ticker = tokio::time::interval(every);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // The first tick is immediate; the first look waits a whole interval.
        ticker.tick().await;
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = ticker.tick() => {
                    let Some(drive) = drive.upgrade() else { break };
                    tick(&drive, now_ms()).await;
                }
            }
        }
    });
}

/// Take up what a previous run left: the held `turn_end`s, which go at the
/// next look marked `held="restored"` — the restart forgot which sessions they
/// waited for, so nothing says those settled — and the receipts it had not
/// finished handing over, which go now. A row that cannot be read is dropped
/// after a warning, so none piles up.
pub async fn restore(drive: &Arc<Drive>) {
    let db = store::db(&drive.paths);
    let mut sending = Vec::new();
    for (key, raw) in db.kv_scope(AGENT_STATUS_PENDING) {
        if let Some(subject) = key.strip_prefix(HELD_PREFIX) {
            match serde_json::from_str::<Held>(&raw) {
                Ok(mut held) => {
                    held.restored = true;
                    drive.agent_status.tracker().held.insert(subject.to_string(), held);
                    continue;
                }
                Err(error) => tracing::warn!(session = %subject, %error, "agents: dropping a held status receipt that cannot be read"),
            }
        } else if key.starts_with(SEND_PREFIX) {
            match serde_json::from_str::<Sending>(&raw) {
                Ok(record) => {
                    sending.push(record);
                    continue;
                }
                Err(error) => tracing::warn!(%key, %error, "agents: dropping an unsent status receipt that cannot be read"),
            }
        } else {
            tracing::warn!(%key, "agents: dropping a pending status receipt of no known kind");
        }
        db.kv_remove(AGENT_STATUS_PENDING, &key);
    }
    for record in sending {
        tracing::info!(subject = %record.notice.subject, event = record.notice.event.as_str(), receivers = ?record.receivers, "agents: sending a status receipt the last run left");
        dispatch(drive, record.slot, record.notice, record.receivers).await;
    }
}

// ------------------------------------------------------------------ routes

/// Request body of `POST /api/agents/status/subscribe`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeStatusBody {
    /// Session to watch: `<source>/<id>`, a unique `agentName` / `@agentName`,
    /// or `"*"` for all Droppen-driven sessions the caller can `read_session`.
    pub target: String,
    /// Exactly the events to receive (`turn_end`, `error`, `exit`, `waiting`);
    /// empty unsubscribes.
    pub events: Vec<String>,
    /// Optional per-subscription `waiting` threshold in seconds (`10..=86400`);
    /// valid only when `events` includes `waiting`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_after_seconds: Option<u32>,
}

/// Response of `POST /api/agents/status/subscribe`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeStatusResponse {
    /// Canonical ref of the watched session, or `"*"` for a wildcard subscription.
    pub target: String,
    /// The events the caller receives from it from now on.
    pub events: Vec<StatusEvent>,
    /// Whether the caller is the target's `reportTo`, whose default this replaced.
    pub report_to: bool,
    /// Effective `waiting` threshold in seconds for this target, or omitted if
    /// no `waiting` receipts will be sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_after_seconds: Option<u32>,
}

/// Request body of `POST /api/agents/status/receipts`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReceiptsBody {
    /// Whether sessions that report to the caller send it automatic receipts.
    pub enabled: bool,
}

/// Response of `POST /api/agents/status/receipts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReceiptsResponse {
    /// The setting now in force.
    pub enabled: bool,
}

fn parse_events(raw: &[String]) -> Result<BTreeSet<StatusEvent>, ApiError> {
    raw.iter()
        .map(|name| {
            StatusEvent::parse(name)
                .ok_or_else(|| ApiError::bad_request(format!("unknown status event '{name}'; expected turn_end, error, exit or waiting")))
        })
        .collect()
}

fn validate_waiting_after(events: &BTreeSet<StatusEvent>, waiting_after_seconds: Option<u32>) -> Result<Option<u32>, ApiError> {
    let Some(seconds) = waiting_after_seconds else {
        return Ok(None);
    };
    if !events.contains(&StatusEvent::Waiting) {
        return Err(ApiError::bad_request("waitingAfterSeconds requires 'waiting' in events"));
    }
    if !(MIN_WAITING_AFTER_SECONDS..=MAX_WAITING_AFTER_SECONDS).contains(&seconds) {
        return Err(ApiError::bad_request(format!(
            "waitingAfterSeconds must be between {MIN_WAITING_AFTER_SECONDS} and {MAX_WAITING_AFTER_SECONDS}"
        )));
    }
    Ok(Some(seconds))
}

fn format_subscribe_audit(scope: &str, names: &[&str], waiting_after_seconds: Option<u32>) -> (String, String) {
    match waiting_after_seconds {
        Some(secs) => (
            format!("status events{scope}: [{}] (waitingAfterSeconds={secs})", names.join(", ")),
            format!("{};waitingAfterSeconds={secs}", names.join(",")),
        ),
        None => (format!("status events{scope}: [{}]", names.join(", ")), names.join(",")),
    }
}

async fn subscribe_wildcard(
    drive: &Drive,
    caller: &AgentsCaller,
    events: BTreeSet<StatusEvent>,
    waiting_after_seconds: Option<u32>,
    default_waiting: Option<std::time::Duration>,
) -> Result<Json<SubscribeStatusResponse>, ApiError> {
    validate_caller(drive, caller, None).await?;
    if events.iter().any(|event| !event.allowed_for_wildcard()) {
        return Err(ApiError::bad_request(
            "wildcard subscription ('*') does not support 'turn_end'; supported wildcard events are waiting, error and exit",
        ));
    }
    let caller_ref = caller.key();
    WatchStore(&drive.paths).set_wildcard(&caller_ref, &events, waiting_after_seconds);
    drive.agent_status.invalidate();
    let names: Vec<&str> = events.iter().map(|event| event.as_str()).collect();
    let (summary, content) = format_subscribe_audit(" (*)", &names, waiting_after_seconds);
    store::record_audit(
        &drive.paths,
        &AuditAction {
            caller_ref: &caller_ref,
            action: "subscribe_status",
            target_ref: Some(WILDCARD_TARGET),
            request_id: None,
            summary: &summary,
            reason: None,
            content: &content,
        },
    );
    let effective = events
        .contains(&StatusEvent::Waiting)
        .then(|| effective_waiting_after(None, waiting_after_seconds, default_waiting))
        .flatten();
    Ok(Json(SubscribeStatusResponse {
        target: WILDCARD_TARGET.to_string(),
        events: events.into_iter().collect(),
        report_to: false,
        waiting_after_seconds: effective,
    }))
}

/// `POST /api/agents/status/subscribe` — receive exactly the named status
/// events of a session the caller could `read_session` and Droppen drives, or
/// of all such sessions (including future ones, never itself) when `target` is `"*"`.
pub async fn subscribe_agent_status(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<SubscribeStatusBody>,
) -> Result<Json<SubscribeStatusResponse>, ApiError> {
    let drive = &state.drive;
    let events = parse_events(&body.events)?;
    let waiting_after_seconds = validate_waiting_after(&events, body.waiting_after_seconds)?;
    let default_waiting = drive.agent_status.settings().waiting_after;
    if body.target.trim() == WILDCARD_TARGET {
        return subscribe_wildcard(drive, &caller, events, waiting_after_seconds, default_waiting).await;
    }
    let caller_ref = caller.key();
    let watch_store = WatchStore(&drive.paths);
    // `read_session`'s reach, exactly: owned and external non-chat sessions.
    let AgentRequestCtx { scope, sessions, .. } = AgentRequestCtx::load(drive, &caller, ScopeFilter::All).await?;

    let eligible: Vec<&SessionSummary> = sessions.iter().filter(|s| !is_chat(&drive.paths, s)).collect();
    let all_meta = store::all_meta(&drive.paths);
    let resolved = resolve_target(drive, &body.target, scope, &eligible, &all_meta).await?;
    // Readable, but never driven here: no event of an external session's
    // reaches Droppen, and a subscription that can never fire is a promise
    // that cannot be kept.
    if matches!(&resolved, ResolvedTarget::Summary(summary) if !is_driven_readable_summary(&drive.paths, summary)) {
        return Err(ApiError::bad_request(
            "an external session is not driven by Droppen and never sends status events",
        ));
    }
    let target = resolved.key();
    if target == caller_ref {
        return Err(ApiError::bad_request("cannot subscribe to your own status"));
    }
    let report_to = all_meta.get(&target).is_some_and(|meta| meta.report_to.trim() == caller_ref);
    watch_store.set_subscription(&target, &caller_ref, &events, waiting_after_seconds, report_to);
    drive.agent_status.invalidate();

    let names: Vec<&str> = events.iter().map(|event| event.as_str()).collect();
    let (summary, content) = format_subscribe_audit("", &names, waiting_after_seconds);
    store::record_audit(
        &drive.paths,
        &AuditAction {
            caller_ref: &caller_ref,
            action: "subscribe_status",
            target_ref: Some(&target),
            request_id: None,
            summary: &summary,
            reason: None,
            content: &content,
        },
    );
    let wildcard_sub = watch_store.wildcard_of(&caller_ref);
    let receives_waiting =
        events.contains(&StatusEvent::Waiting) || wildcard_sub.as_ref().is_some_and(|sub| sub.events.contains(&StatusEvent::Waiting));
    let effective = receives_waiting
        .then(|| {
            effective_waiting_after(
                waiting_after_seconds,
                wildcard_sub.as_ref().and_then(|sub| sub.waiting_after_seconds),
                default_waiting,
            )
        })
        .flatten();
    Ok(Json(SubscribeStatusResponse {
        target,
        events: events.into_iter().collect(),
        report_to,
        waiting_after_seconds: effective,
    }))
}

/// `POST /api/agents/status/receipts` — the caller's "don't notify me": turn
/// off (or back on) the automatic receipts sent to it as a `reportTo`.
/// Subscriptions it made itself are not touched.
pub async fn set_agent_status_receipts(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<StatusReceiptsBody>,
) -> Result<Json<StatusReceiptsResponse>, ApiError> {
    let drive = &state.drive;
    validate_caller(drive, &caller, None).await?;
    let caller_ref = caller.key();
    WatchStore(&drive.paths).set_muted(&caller_ref, !body.enabled);
    drive.agent_status.invalidate();
    store::record_audit(
        &drive.paths,
        &AuditAction {
            caller_ref: &caller_ref,
            action: "set_status_receipts",
            target_ref: Some(&caller_ref),
            request_id: None,
            summary: &format!("reportTo receipts enabled={}", body.enabled),
            reason: None,
            content: if body.enabled { "on" } else { "off" },
        },
    );
    Ok(Json(StatusReceiptsResponse { enabled: body.enabled }))
}
