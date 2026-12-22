//! The schedule tools of `droppen mcp-agents`, over `/api/agents/schedules`.
//!
//! Arguments go to the server as they came: it refuses what it does not know,
//! where a check here would only be a second opinion. Which of the tools are
//! listed is `[agents] schedules`, handed over when the session starts
//! ([`AGENTS_SCHEDULES_ENV`]); a call to one that is not is the server's to
//! refuse.

use serde_json::{json, Map, Value};

use droppen_base::process_env::AGENTS_SCHEDULES_ENV;
use droppen_http::config::AgentSchedules;

use super::super::routes::AGENTS_SCHEDULES_PATH;
use super::{execute_request, ToolCallResult, ToolDef, READ_ONLY_ANNOTATIONS, SPAWN_HTTP_TIMEOUT};

/// What of the schedules this session is offered: nothing, where the server
/// that started it did not say.
pub(super) fn offered() -> AgentSchedules {
    std::env::var(AGENTS_SCHEDULES_ENV)
        .ok()
        .and_then(|word| AgentSchedules::parse(&word))
        .unwrap_or(AgentSchedules::Off)
}

/// The tools `offered` allows.
pub(super) fn tools(offered: AgentSchedules) -> Vec<ToolDef> {
    match offered {
        AgentSchedules::Off => Vec::new(),
        AgentSchedules::Read => reading().into(),
        AgentSchedules::Manage => reading().into_iter().chain(changing()).collect(),
    }
}

/// The tools that change nothing.
fn reading() -> [ToolDef; 2] {
    [
        ToolDef {
            name: "list_schedules",
            description: "List this device's schedules with their state, next time and newest run. Prompts and messages are clipped; pass id for one schedule in full. 'unsupported' are schedules a newer version made: they do not run here and can only be deleted.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "state": { "type": "string", "enum": ["active", "paused", "completed", "expired", "needs_approval"] },
                    "reportTo": { "type": "string", "description": "Session ref, or 'self'." },
                    "target": { "type": "string", "description": "Session ref, or 'self'." },
                    "createdBy": { "type": "string", "description": "Session ref, or 'self'." },
                    "cwd": { "type": "string", "description": "This directory and below." },
                    "offset": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                }
            }),
            annotations: Some(READ_ONLY_ANNOTATIONS),
        },
        ToolDef {
            name: "list_schedule_runs",
            description: "A schedule's runs, newest first: when, what became of it, the session it started or messaged (with the qid) and how that session's first turn ended.",
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "before": { "type": "string", "description": "RFC 3339, to page back." }
                }
            }),
            annotations: Some(READ_ONLY_ANNOTATIONS),
        },
    ]
}

/// The tools that change or run a schedule.
fn changing() -> [ToolDef; 4] {
    [
        ToolDef {
            name: "create_schedule",
            description: "Create a schedule that starts a new session, or sends a message to an existing one, at a time or on a cron, and goes on doing so when this session is gone. A start whose permission mode is dangerous or not known (any an ACP agent has) is stored as needs_approval and does not run until a person approves it in the Droppen web app: tell them so.",
            input_schema: json!({
                "type": "object",
                "required": ["trigger", "action"],
                "properties": {
                    "name": { "type": "string" },
                    "trigger": { "type": "object", "description": "{\"cron\": \"0 9 * * 1-5\"} (five fields, the server's local time, runs at least 5 minutes apart) or {\"at\": \"2027-03-12T09:00:00+09:00\"} (once)." },
                    "action": { "type": "object", "description": "To start a session, what start_session takes: source (default claude), cwd, prompt, and optionally acpAgent, account, model, effort, permission, title ({date} and {time} are filled in), reportTo (session ref or 'self'; none by default) and statusReceipts. Also afterRun: 'keep' (default) or 'archive' the session once its turn is over. To send a message: {\"kind\": \"send_message\", \"target\": session ref or 'self', \"message\", \"ifBusy\": \"queue\" (default) or \"skip\" while the target is busy}; it never interrupts, and sends no second one while its last one still waits there." },
                    "enabled": { "type": "boolean" },
                    "jitterSeconds": { "type": "integer", "minimum": 0, "maximum": 900 },
                    "overlap": { "type": "string", "enum": ["skip", "allow"], "description": "While the previous run's session still works (default skip); a message has ifBusy instead." },
                    "missed": { "type": "string", "enum": ["skip", "run_once"], "description": "A time that went by while the server was down (default skip for cron, run_once for at)." },
                    "expiresAt": { "type": "string", "description": "RFC 3339, when a cron schedule ends." },
                    "maxRuns": { "type": "integer", "minimum": 1 },
                    "notifyOnFailure": { "type": "string", "description": "Session ref or 'self', told once when runs start to fail." },
                    "idempotencyKey": { "type": "string", "description": "Asking again under it creates no second one." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "update_schedule",
            description: "Change a schedule; what you leave out stays. enabled pauses or resumes it. action changes the fields it names, null taking one away; another kind needs the whole action. E.g. {\"action\": {\"reportTo\": \"self\"}}. When its permission is dangerous or not known, changing what it runs, its name or how long it goes on, or starting it over once it is finished, makes it wait for approval again.",
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "trigger": { "type": "object" },
                    "action": { "type": "object" },
                    "enabled": { "type": "boolean" },
                    "jitterSeconds": { "type": "integer" },
                    "overlap": { "type": "string" },
                    "missed": { "type": "string" },
                    "expiresAt": { "type": ["string", "null"] },
                    "maxRuns": { "type": ["integer", "null"] },
                    "notifyOnFailure": { "type": ["string", "null"] }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "delete_schedule",
            description: "Delete a schedule and its list of runs. Sessions it started stay.",
            input_schema: json!({ "type": "object", "required": ["id"], "properties": { "id": { "type": "string" } } }),
            annotations: None,
        },
        ToolDef {
            name: "run_schedule",
            description: "Run a schedule once now, also a paused one; its next time stays. Refused while it needs approval.",
            input_schema: json!({ "type": "object", "required": ["id"], "properties": { "id": { "type": "string" } } }),
            annotations: None,
        },
    ]
}

/// Answer a call to the schedule tool `name`, or `None` when it is not one.
pub(super) async fn call(client: &reqwest::Client, base_url: &str, token: &str, name: &str, args: &Value) -> Option<ToolCallResult> {
    let args = args.as_object().cloned().unwrap_or_default();
    let base = format!("{base_url}{AGENTS_SCHEDULES_PATH}");
    let request = match name {
        "list_schedules" => client.get(base).query(&query(args)),
        "create_schedule" => client.post(base).json(&args),
        "list_schedule_runs" | "update_schedule" | "delete_schedule" | "run_schedule" => {
            let (id, rest) = match named(args) {
                Ok(named) => named,
                Err(error) => return Some(ToolCallResult::text(error, true)),
            };
            match name {
                "list_schedule_runs" => client.get(format!("{base}/{id}/runs")).query(&query(rest)),
                "update_schedule" => client.patch(format!("{base}/{id}")).json(&rest),
                "delete_schedule" => client.delete(format!("{base}/{id}")),
                // It may have to start an agent first, as `start_session`.
                _ => client.post(format!("{base}/{id}/run")).timeout(SPAWN_HTTP_TIMEOUT),
            }
        }
        _ => return None,
    };
    Some(execute_request(request.bearer_auth(token)).await)
}

/// The schedule `args` names, and the rest of them. The id goes into the path
/// of the request, so it is one word or it is refused.
fn named(mut args: Map<String, Value>) -> Result<(String, Map<String, Value>), String> {
    let id = args
        .remove("id")
        .and_then(|id| id.as_str().map(|id| id.trim().to_string()))
        .unwrap_or_default();
    let is_word = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    match is_word {
        true => Ok((id, args)),
        false => Err("id must be a schedule's id, from list_schedules".to_string()),
    }
}

/// `args` as a query string's pairs.
fn query(args: Map<String, Value>) -> Vec<(String, String)> {
    args.into_iter()
        .filter_map(|(key, value)| match value {
            Value::Null => None,
            Value::String(text) => (!text.is_empty()).then_some((key, text)),
            other => Some((key, other.to_string())),
        })
        .collect()
}

#[cfg(test)]
mod tests;
