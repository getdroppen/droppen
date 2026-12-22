//! The schedules of this instance, for a session: `/api/agents/schedules`.
//!
//! The same schedules, checks and store as `/api/schedules`
//! (`crate::schedule::api`). What differs is who writes:
//!
//! * a session's dangerous schedule waits for a person
//!   ([`crate::schedule::approval`]), and there is no route here to approve one;
//! * a recurring one leaves five minutes between its runs;
//! * a run by hand counts against the hour's scheduled starts;
//! * `[agents] schedules` can take away the changes, or all of it. Every
//!   request is checked against it, so it holds for sessions that were open
//!   before it changed.
//!
//! What a session sees is cut to what it needs: prompts are clipped, except
//! where it asks for one schedule by its id.

use gotcha::axum::http::StatusCode;
use gotcha::{Json, State};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use droppen_http::config::AgentSchedules;
use droppen_http::error::ApiError;
use droppen_http::extract::{deserialize_json, ApiJson, ApiPath, ApiQuery};
use droppen_http::SendResult;

use crate::schedule::approval::Writer;
use crate::schedule::model::{
    Schedule, ScheduleAction, ScheduleRun, ScheduleRunList, ScheduleRunsQuery, ScheduleStatus, StartSessionAction, UnsupportedSchedule,
};
use crate::schedule::{api, store, write_failed, ScheduleState};

use super::super::token::AgentsCaller;
use super::resolve::{validate_caller, validate_idempotency_key};

/// How much of a prompt a list shows, in characters.
const PROMPT_SHOWN: usize = 200;
/// How many schedules a page of the list holds when the query does not say,
/// and at most.
const PAGE: (usize, usize) = (50, 200);
/// The fields of a create and of a change.
pub(super) const FIELDS: [&str; 9] = [
    "name",
    "trigger",
    "action",
    "enabled",
    "jitterSeconds",
    "overlap",
    "missed",
    "expiresAt",
    "maxRuns",
];
/// What a session is told of a schedule that waits.
const WAITS: &str = "waiting for approval: it asks for a dangerous permission, so it does not run until a person approves it in the Droppen web app. You cannot approve it. Giving it a safe permission makes it run without approval.";

/// The query of `GET /api/agents/schedules`. `self` is the calling session.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListAgentSchedulesQuery {
    /// One schedule, shown whole.
    pub id: Option<String>,
    /// Only those in this state.
    pub state: Option<ScheduleStatus>,
    /// Only those whose sessions report to this one.
    pub report_to: Option<String>,
    /// Only those this session created.
    pub created_by: Option<String>,
    /// Only those whose directory is this one or below it.
    pub cwd: Option<String>,
    /// How many to leave out from the start.
    pub offset: Option<usize>,
    /// How many to show.
    pub limit: Option<usize>,
}

/// One schedule, as a session is shown it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSchedule {
    /// The schedule, its prompt clipped where `prompt_truncated` says so.
    #[serde(flatten)]
    schedule: Schedule,
    /// Whether the prompt goes on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    prompt_truncated: bool,
    /// Whether an earlier request under the same key made it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    duplicate: bool,
    /// What the session has to know about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<&'static str>,
}

/// The answer of `GET /api/agents/schedules`.
#[derive(Debug, Clone, Serialize)]
pub struct ListAgentSchedulesResponse {
    /// The schedules asked for, oldest first.
    schedules: Vec<AgentSchedule>,
    /// How many there are of them, on every page together.
    total: usize,
    /// Those a newer version made and this one does not know all of. They do
    /// not run here and can only be deleted.
    unsupported: Vec<UnsupportedSchedule>,
}

impl AgentSchedule {
    /// `schedule`, whole or with its prompt clipped.
    fn new(mut schedule: Schedule, whole: bool) -> Self {
        let ScheduleAction::StartSession(start) = &mut schedule.action;
        let end = start.prompt.char_indices().nth(PROMPT_SHOWN).map(|(at, _)| at);
        let clipped = end.filter(|_| !whole);
        if let Some(end) = clipped {
            start.prompt.truncate(end);
        }
        Self {
            notice: (schedule.state == ScheduleStatus::NeedsApproval).then_some(WAITS),
            schedule,
            prompt_truncated: clipped.is_some(),
            duplicate: false,
        }
    }
}

/// The caller, if it may be on the bus and may do this with schedules:
/// `changes` is whether it asks for more than to read.
async fn allowed(state: &ScheduleState, caller: &AgentsCaller, changes: bool) -> Result<Writer, ApiError> {
    let refused = match (state.drive.agents.limits().schedules, changes) {
        (AgentSchedules::Manage, _) | (AgentSchedules::Read, false) => None,
        (AgentSchedules::Read, true) => Some("sessions may only read schedules on this device ([agents] schedules = \"read\")"),
        (AgentSchedules::Off, _) => Some("sessions have no access to schedules on this device ([agents] schedules = \"off\")"),
    };
    if let Some(refused) = refused {
        return Err(ApiError::new(StatusCode::FORBIDDEN, refused));
    }
    validate_caller(&state.drive, caller, None).await?;
    Ok(Writer::Agent(caller.key()))
}

/// The session `raw` names, `self` being the caller. A ref and nothing else:
/// it goes into the first message of every session the schedule starts, where
/// free text would be one more line of prompt.
fn session_ref(raw: &str, caller: &AgentsCaller) -> Result<String, ApiError> {
    let raw = raw.trim();
    if raw == "self" {
        return Ok(caller.key());
    }
    AgentsCaller::parse(raw)
        .filter(|session| {
            let id = session.id();
            id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
        .map(|session| session.key())
        .ok_or_else(|| ApiError::bad_request("`reportTo` is a session ref (`<source>/<id>`) or `self`"))
}

/// The action fields of a request, its `reportTo` made a session's ref.
fn action_fields(value: Value, caller: &AgentsCaller) -> Result<Map<String, Value>, ApiError> {
    let Value::Object(mut action) = value else {
        return Err(ApiError::bad_request("`action` must be an object"));
    };
    if let Some(Value::String(raw)) = action.get("reportTo") {
        let session = match raw.trim().is_empty() {
            true => Value::Null,
            false => session_ref(raw, caller)?.into(),
        };
        action.insert("reportTo".to_string(), session);
    }
    Ok(action)
}

/// `body` as the request type of the schedule routes, which refuses a field it
/// does not know. Why it was refused repeats nothing of what was sent, so it is
/// followed by what can be, for the session to put it right.
fn read_body<T: serde::de::DeserializeOwned>(body: Map<String, Value>) -> Result<T, ApiError> {
    deserialize_json(Value::Object(body).to_string().as_bytes()).map_err(|error| {
        ApiError::bad_request(format!(
            "{error}. A schedule takes {}; its trigger `cron` or `at`; its action {}",
            FIELDS.join(", "),
            StartSessionAction::KEYS.join(", ")
        ))
    })
}

/// `GET /api/agents/schedules` — the schedules of this instance.
pub async fn list_agent_schedules(
    State(state): State<ScheduleState>,
    caller: AgentsCaller,
    ApiQuery(query): ApiQuery<ListAgentSchedulesQuery>,
) -> Result<Json<ListAgentSchedulesResponse>, ApiError> {
    allowed(&state, &caller, false).await?;
    let named = |raw: &Option<String>| match raw.as_deref() {
        Some("self") => Some(caller.key()),
        Some(raw) if !raw.trim().is_empty() => Some(raw.trim().to_string()),
        _ => None,
    };
    let (report_to, created_by) = (named(&query.report_to), named(&query.created_by));
    let cwd = query
        .cwd
        .as_deref()
        .map(|cwd| std::path::PathBuf::from(cwd.trim()))
        .filter(|cwd| !cwd.as_os_str().is_empty());
    let all = store::list(&store::db(&state.paths)).map_err(write_failed)?;
    let asked = |schedule: &Schedule| {
        let ScheduleAction::StartSession(start) = &schedule.action;
        query.id.as_ref().is_none_or(|id| *id == schedule.id)
            && query.state.is_none_or(|state| state == schedule.state)
            && report_to.as_ref().is_none_or(|session| start.report_to.0.as_ref() == Some(session))
            && created_by.as_ref().is_none_or(|session| schedule.created_by.0.as_ref() == Some(session))
            && cwd.as_ref().is_none_or(|cwd| std::path::Path::new(&start.cwd).starts_with(cwd))
    };
    let schedules: Vec<Schedule> = all.schedules.into_iter().filter(asked).collect();
    // No filter leaves one of these out: what it would go by may be what is
    // not known.
    let unsupported: Vec<UnsupportedSchedule> = all
        .unsupported
        .into_iter()
        .filter(|schedule| query.id.as_ref().is_none_or(|id| *id == schedule.id))
        .collect();
    if query.id.is_some() && schedules.is_empty() && unsupported.is_empty() {
        return Err(ApiError::not_found("schedule not found"));
    }
    Ok(Json(ListAgentSchedulesResponse {
        total: schedules.len(),
        schedules: schedules
            .into_iter()
            .skip(query.offset.unwrap_or(0))
            .take(query.limit.unwrap_or(PAGE.0).clamp(1, PAGE.1))
            .map(|schedule| AgentSchedule::new(schedule, query.id.is_some()))
            .collect(),
        unsupported,
    }))
}

/// `POST /api/agents/schedules` — create a schedule: the body of
/// `POST /api/schedules`, with an `idempotencyKey`, and an action whose `kind`
/// and `source` may be left out.
pub async fn create_agent_schedule(
    State(state): State<ScheduleState>,
    caller: AgentsCaller,
    ApiJson(mut body): ApiJson<Map<String, Value>>,
) -> Result<Json<AgentSchedule>, ApiError> {
    let writer = allowed(&state, &caller, true).await?;
    let key = match body.remove("idempotencyKey") {
        None | Some(Value::Null) => None,
        Some(Value::String(key)) if key.trim().is_empty() => None,
        Some(Value::String(key)) => Some(validate_idempotency_key(key.trim())?.to_string()),
        Some(_) => return Err(ApiError::bad_request("`idempotencyKey` must be a string")),
    };
    if let Some(action) = body.remove("action") {
        let mut action = action_fields(action, &caller)?;
        action.entry("kind").or_insert_with(|| "start_session".into());
        action.entry("source").or_insert_with(|| "claude".into());
        body.insert("action".to_string(), Value::Object(action));
    }
    let (schedule, duplicate) = api::create(&state, &writer, read_body(body)?, key.as_deref()).await?;
    Ok(Json(AgentSchedule {
        duplicate,
        ..AgentSchedule::new(schedule, false)
    }))
}

/// `PATCH /api/agents/schedules/{id}` — change a schedule: the body of
/// `PATCH /api/schedules/{id}`, except that `action` changes the fields it
/// names and leaves the rest, `null` taking one away.
pub async fn update_agent_schedule(
    State(state): State<ScheduleState>,
    caller: AgentsCaller,
    ApiPath(id): ApiPath<String>,
    ApiJson(mut body): ApiJson<Map<String, Value>>,
) -> Result<Json<AgentSchedule>, ApiError> {
    let writer = allowed(&state, &caller, true).await?;
    // The words the schedule routes have for "none".
    for (field, none) in [("expiresAt", Value::from("")), ("maxRuns", Value::from(0))] {
        if let Some(value) = body.get_mut(field).filter(|value| value.is_null()) {
            *value = none;
        }
    }
    let mut read = None;
    if let Some(changes) = body.remove("action").filter(|action| !action.is_null()) {
        let stored = api::known(&store::db(&state.paths), &id)?;
        let current = stored.action();
        let (Some(current), Some(Ok(Value::Object(mut action)))) = (&current, current.as_ref().map(serde_json::to_value)) else {
            return Err(ApiError::internal("the schedule's action cannot be read"));
        };
        for (field, value) in action_fields(changes, &caller)? {
            // One it does not have stays in, to be refused.
            match value.is_null() && current.has_key(&field) {
                true => action.remove(&field),
                false => action.insert(field, value),
            };
        }
        body.insert("action".to_string(), Value::Object(action));
        read = stored.body.map(|body| body.action);
    }
    let schedule = api::update(&state, &writer, &id, read_body(body)?, read.as_ref()).await?;
    Ok(Json(AgentSchedule::new(schedule, false)))
}

/// `DELETE /api/agents/schedules/{id}` — delete a schedule and its runs.
pub async fn delete_agent_schedule(
    State(state): State<ScheduleState>,
    caller: AgentsCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<SendResult>, ApiError> {
    let writer = allowed(&state, &caller, true).await?;
    api::delete(&state, &writer, &id).map(Json)
}

/// `GET /api/agents/schedules/{id}/runs` — a schedule's runs, newest first.
pub async fn list_agent_schedule_runs(
    State(state): State<ScheduleState>,
    caller: AgentsCaller,
    id: ApiPath<String>,
    query: ApiQuery<ScheduleRunsQuery>,
) -> Result<Json<ScheduleRunList>, ApiError> {
    allowed(&state, &caller, false).await?;
    api::list_schedule_runs(State(state), id, query).await
}

/// `POST /api/agents/schedules/{id}/run` — run a schedule now.
pub async fn run_agent_schedule(
    State(state): State<ScheduleState>,
    caller: AgentsCaller,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<ScheduleRun>, ApiError> {
    let writer = allowed(&state, &caller, true).await?;
    // On a task of its own: a session can take minutes to start, and its run
    // is recorded even when the caller has gone away meanwhile.
    tokio::spawn(async move { api::run(&state, &writer, &id).await })
        .await
        .unwrap_or_else(|_| Err(ApiError::internal("the schedule could not be run")))
        .map(Json)
}
