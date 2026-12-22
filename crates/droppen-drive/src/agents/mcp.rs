//! Pure-Rust stdio JSON-RPC 2.0 MCP server (`droppen mcp-agents`).
//!
//! Spawned as a child by ACP agents, Claude Code, or Codex to expose Droppen's
//! local cross-session agent bus (`list_agents`, `send_message`,
//! `cancel_queued_message`, `read_session`, `start_session`, `archive_session`,
//! `unarchive_session`, `list_pending`, `answer_permission`, `answer_question`,
//! `list_accounts`, `subscribe_status`, `set_status_receipts`), and this
//! device's schedules ([`schedules`]).
//! Stdout carries nothing but line-delimited JSON-RPC 2.0 frames; no logs or
//! diagnostics are ever written there.

mod schedules;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use droppen_base::process_env::{AGENTS_CONFIG_ENV, AGENTS_TOKEN_ENV, AGENTS_URL_ENV};

use droppen_http::config::AgentSchedules;

use crate::mcp_io::{read_bounded_line, StdinLine};

use super::routes::{
    AnswerAgentPermissionBody, AnswerAgentQuestionBody, ArchiveAgentSessionBody, CancelQueuedMessageBody,
    SendAgentMessageBody, StartAgentSessionBody, UnarchiveAgentSessionBody, AGENTS_ACCOUNTS_PATH, AGENTS_LIST_PATH,
    AGENTS_PENDING_PATH, AGENTS_PERMISSIONS_ANSWER_PATH, AGENTS_QUESTIONS_ANSWER_PATH, AGENTS_QUEUE_CANCEL_PATH,
    AGENTS_SEND_PATH, AGENTS_SESSIONS_ARCHIVE_PATH, AGENTS_SESSIONS_PATH, AGENTS_SESSIONS_UNARCHIVE_PATH,
    AGENTS_TRANSCRIPT_QUERY_PATH,
};
use super::status::{
    StatusReceiptsBody, SubscribeStatusBody, AGENTS_STATUS_RECEIPTS_PATH, AGENTS_STATUS_SUBSCRIBE_PATH,
};
use super::token::MCP_SERVER_NAME;

/// How long a call waits for the server's answer: every tool but a send and
/// a start is answered at once.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `send_message` and `start_session` wait instead
/// ([`longer_wait`]). Either may have to start the target's agent and open
/// its session first, which takes up to
/// [`droppen_provider::AGENT_OPEN_BUDGET`] at worst — a reopened session
/// replays its whole history, and a try that ran out of time is made again
/// in a new process. [`HTTP_TIMEOUT`] more covers what the server does
/// around that. A send given up on still goes on, so a shorter wait would
/// only lose its answer; a send made again under its key is answered with
/// it ([`send_message`]).
const SPAWN_HTTP_TIMEOUT: Duration = Duration::from_secs(droppen_provider::AGENT_OPEN_BUDGET.as_secs() + HTTP_TIMEOUT.as_secs());
const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
/// Maximum bytes accepted for a single JSON-RPC line on stdin (1 MiB).
const MAX_LINE_BYTES: usize = 1024 * 1024;
/// How many calls are answered at once ([`serve_lines`]); the next line is
/// read once one of them is done.
const MAX_CALLS_IN_FLIGHT: usize = 16;
/// Maximum bytes accepted for a `DROPPEN_AGENTS_CONFIG` JSON file (64 KiB).
const MAX_CONFIG_BYTES: u64 = 64 * 1024;

fn deserialize_present_id<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
struct RpcRequest {
    #[serde(default, deserialize_with = "deserialize_present_id")]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct RpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<RpcError>,
}

#[derive(Debug, Serialize)]
struct RpcError {
    code: i64,
    message: String,
}

impl RpcResponse {
    fn ok(id: Value, result: impl Serialize) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(serde_json::to_value(result).expect("serializable RPC result")),
            error: None,
        }
    }

    fn error(id: Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
            }),
        }
    }

    fn parse_error(message: impl Into<String>) -> Self {
        Self::error(Value::Null, -32700, message)
    }

    fn invalid_request(message: impl Into<String>) -> Self {
        Self::error(Value::Null, -32600, message)
    }

    fn method_not_found(id: Value, method: &str) -> Self {
        Self::error(id, -32601, format!("method not found: {method}"))
    }

    fn invalid_params(id: Value, message: impl Into<String>) -> Self {
        Self::error(id, -32602, message)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitializeParams {
    protocol_version: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct InitializeResult {
    protocol_version: String,
    capabilities: ToolsCapability,
    server_info: ServerInfo,
}

#[derive(Debug, Serialize)]
struct ToolsCapability {
    tools: serde_json::Map<String, Value>,
}

#[derive(Debug, Serialize)]
struct ServerInfo {
    name: &'static str,
    version: &'static str,
}

#[derive(Debug, Serialize)]
struct ToolListResult {
    tools: Vec<ToolDef>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolAnnotations {
    read_only_hint: bool,
    destructive_hint: bool,
    open_world_hint: bool,
}

const READ_ONLY_ANNOTATIONS: ToolAnnotations = ToolAnnotations {
    read_only_hint: true,
    destructive_hint: false,
    open_world_hint: false,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolDef {
    name: &'static str,
    description: &'static str,
    input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    annotations: Option<ToolAnnotations>,
}

#[derive(Debug, Deserialize)]
struct ToolCallParams {
    name: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolCallResult {
    content: Vec<TextContent>,
    is_error: bool,
}

#[derive(Debug, Serialize)]
struct TextContent {
    #[serde(rename = "type")]
    kind: &'static str,
    text: String,
}

impl ToolCallResult {
    fn text(text: String, is_error: bool) -> Self {
        Self {
            content: vec![TextContent { kind: "text", text }],
            is_error,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListAgentsArgs {
    cwd: Option<String>,
    source: Option<String>,
    active_only: Option<bool>,
    needs_user: Option<bool>,
    created_by: Option<String>,
    updated_since: Option<String>,
    activity: Option<String>,
    include_external: Option<bool>,
    include_archived: Option<bool>,
    offset: Option<u64>,
    limit: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadSessionArgs {
    target: String,
    limit: Option<u64>,
    include_tools: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListPendingArgs {
    target: Option<String>,
    cwd: Option<String>,
}


fn write_response<W: Write>(writer: &mut W, response: &RpcResponse) -> Result<(), String> {
    let encoded = serde_json::to_string(response).map_err(|error| format!("encode failed: {error}"))?;
    writer
        .write_all(encoded.as_bytes())
        .map_err(|error| format!("stdout write failed: {error}"))?;
    writer
        .write_all(b"\n")
        .map_err(|error| format!("stdout write failed: {error}"))?;
    writer
        .flush()
        .map_err(|error| format!("stdout flush failed: {error}"))?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Credentials {
    Inline { base_url: String, token: String },
    ConfigFile(PathBuf),
}

#[derive(Debug, Deserialize)]
struct AgentsConfigFile {
    url: String,
    token: String,
}

impl Credentials {
    fn from_env() -> Result<Self, String> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        if let Some(path) = lookup(AGENTS_CONFIG_ENV)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return Ok(Self::ConfigFile(PathBuf::from(path)));
        }
        let base_url = lookup(AGENTS_URL_ENV)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{AGENTS_URL_ENV} (or {AGENTS_CONFIG_ENV}) is not set"))?;
        let token = lookup(AGENTS_TOKEN_ENV)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{AGENTS_TOKEN_ENV} is not set"))?;
        Ok(Self::Inline { base_url, token })
    }

    fn resolve(&self) -> Result<(String, String), String> {
        match self {
            Self::Inline { base_url, token } => Ok((base_url.clone(), token.clone())),
            Self::ConfigFile(path) => {
                let file = match std::fs::File::open(path) {
                    Ok(file) => file,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Err("session credentials not ready yet".to_string());
                    }
                    Err(error) => {
                        return Err(format!("cannot open agent config file: {error}"));
                    }
                };
                droppen_base::fsutil::check_private_file(&file)
                    .map_err(|reason| format!("agent config file rejected: {reason}"))?;
                let mut buf = Vec::new();
                file.take(MAX_CONFIG_BYTES + 1)
                    .read_to_end(&mut buf)
                    .map_err(|error| format!("cannot read agent config file: {error}"))?;
                if buf.len() as u64 > MAX_CONFIG_BYTES {
                    return Err(format!("agent config file exceeds {MAX_CONFIG_BYTES} byte limit"));
                }
                let raw = String::from_utf8(buf)
                    .map_err(|_| "agent config file is not valid UTF-8".to_string())?;
                let parsed: AgentsConfigFile = serde_json::from_str(&raw)
                    .map_err(|error| format!("invalid agent config file: {error}"))?;
                let base_url = parsed.url.trim().trim_end_matches('/').to_string();
                let token = parsed.token.trim().to_string();
                if base_url.is_empty() || token.is_empty() {
                    return Err("agent config file is missing url or token".to_string());
                }
                Ok((base_url, token))
            }
        }
    }
}

/// The client for the server's loopback API. No proxy: every request carries
/// the session's token, and a proxy named by the agent's environment
/// (`HTTP_PROXY`, `ALL_PROXY`, …) would be handed it, and could not reach this
/// computer's loopback address anyway.
fn http_client() -> Result<reqwest::Client, String> {
    droppen_base::outbound::plain_client(Some(HTTP_TIMEOUT))
        .map_err(|error| format!("cannot initialize HTTP client: {error}"))
}

/// Run the stdio MCP server using `DROPPEN_AGENTS_URL`/`DROPPEN_AGENTS_TOKEN`
/// or a private JSON file named by `DROPPEN_AGENTS_CONFIG`.
pub async fn run() -> Result<(), String> {
    let creds = Credentials::from_env()?;

    let client = http_client()?;

    // Read stdin on a dedicated OS thread so blocking reads never stall the
    // tokio runtime while an HTTP call or timeout is in flight.
    let (tx, rx) = mpsc::channel::<std::io::Result<StdinLine>>(16);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut lock = stdin.lock();
        loop {
            match read_bounded_line(&mut lock, MAX_LINE_BYTES) {
                Ok(None) => break,
                Ok(Some(line)) => {
                    if tx.blocking_send(Ok(line)).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = tx.blocking_send(Err(error));
                    break;
                }
            }
        }
    });

    let stdout = std::io::stdout();
    serve_lines(rx, stdout, &client, &creds).await
}

/// Answer the requests on `rx`, a line each, writing each answer to `writer`
/// as a line of its own once it is ready. Up to [`MAX_CALLS_IN_FLIGHT`] calls
/// run at once, so a send waiting for its target's agent to start holds up
/// no `ping`, read or answer behind it; each answer carries its request's
/// id, and they are written one at a time, in the order they are ready.
async fn serve_lines<W: Write>(
    mut rx: mpsc::Receiver<std::io::Result<StdinLine>>,
    mut writer: W,
    client: &reqwest::Client,
    creds: &Credentials,
) -> Result<(), String> {
    let mut running = FuturesUnordered::new();
    loop {
        let item = tokio::select! {
            // A call that is done is answered before another line is read.
            biased;
            Some(response) = running.next(), if !running.is_empty() => {
                write_response(&mut writer, &response)?;
                continue;
            }
            item = rx.recv(), if running.len() < MAX_CALLS_IN_FLIGHT => item,
        };
        let Some(item) = item else {
            break;
        };
        let line = match item.map_err(|error| format!("stdin read failed: {error}"))? {
            StdinLine::Line(line) => line,
            StdinLine::TooLong => {
                write_response(
                    &mut writer,
                    &RpcResponse::parse_error(format!("request exceeds {MAX_LINE_BYTES} byte limit")),
                )?;
                continue;
            }
            StdinLine::InvalidUtf8 => {
                write_response(&mut writer, &RpcResponse::parse_error("invalid UTF-8 in request"))?;
                continue;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let raw_value: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(error) => {
                write_response(&mut writer, &RpcResponse::parse_error(format!("parse error: {error}")))?;
                continue;
            }
        };
        if !raw_value.is_object() {
            write_response(&mut writer, &RpcResponse::invalid_request("invalid request"))?;
            continue;
        }
        let req: RpcRequest = match serde_json::from_value(raw_value) {
            Ok(req) => req,
            Err(error) => {
                write_response(
                    &mut writer,
                    &RpcResponse::invalid_request(format!("invalid request: {error}")),
                )?;
                continue;
            }
        };
        let Some(id) = req.id else {
            // Notifications (omitted `id`, such as `notifications/initialized`) expect no reply.
            continue;
        };
        if !matches!(id, Value::Null | Value::Number(_) | Value::String(_)) {
            write_response(&mut writer, &RpcResponse::invalid_request("invalid request id"))?;
            continue;
        }

        let (method, params) = (req.method, req.params);
        running.push(async move { dispatch(client, creds, id, &method, params).await });
    }
    // Stdin is closed: what is still running is answered, then nothing more.
    while let Some(response) = running.next().await {
        write_response(&mut writer, &response)?;
    }
    Ok(())
}

async fn dispatch(
    client: &reqwest::Client,
    creds: &Credentials,
    id: Value,
    method: &str,
    params: Value,
) -> RpcResponse {
    match method {
        "initialize" => {
            let parsed: InitializeParams = if params.is_null() {
                InitializeParams::default()
            } else {
                match serde_json::from_value(params) {
                    Ok(parsed) => parsed,
                    Err(error) => return RpcResponse::invalid_params(id, format!("invalid initialize params: {error}")),
                }
            };
            let protocol_version = parsed
                .protocol_version
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| DEFAULT_PROTOCOL_VERSION.to_string());
            RpcResponse::ok(
                id,
                InitializeResult {
                    protocol_version,
                    capabilities: ToolsCapability {
                        tools: serde_json::Map::new(),
                    },
                    server_info: ServerInfo {
                        name: MCP_SERVER_NAME,
                        version: droppen_http::SERVER_VERSION,
                    },
                },
            )
        }
        "ping" | "server/discover" => RpcResponse::ok(id, serde_json::Map::<String, Value>::new()),
        "tools/list" => RpcResponse::ok(
            id,
            ToolListResult {
                tools: listed_tools(schedules::offered()),
            },
        ),
        "tools/call" => {
            let parsed: ToolCallParams = match serde_json::from_value(params) {
                Ok(parsed) => parsed,
                Err(error) => return RpcResponse::invalid_params(id, format!("invalid tools/call params: {error}")),
            };
            if parsed.name.trim().is_empty() {
                return RpcResponse::invalid_params(id, "tool name must not be empty");
            }
            if !matches!(parsed.arguments, Value::Null | Value::Object(_)) {
                return RpcResponse::invalid_params(id, "tool arguments must be an object");
            }
            let result = match creds.resolve() {
                Ok((base_url, token)) => call_tool(client, &base_url, &token, &parsed.name, parsed.arguments).await,
                Err(error) => ToolCallResult::text(error, true),
            };
            RpcResponse::ok(id, result)
        }
        _ => RpcResponse::method_not_found(id, method),
    }
}

/// Every tool a session is offered.
fn listed_tools(offered: AgentSchedules) -> Vec<ToolDef> {
    let mut tools = tool_definitions();
    tools.extend(schedules::tools(offered));
    tools
}

/// The tools for other sessions.
fn tool_definitions() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "list_agents",
            description: "List AI agent sessions (Claude Code, Codex, and ACP agents) on this Droppen instance with pagination, lineage, and live blocking state (pendingPermission, pendingQuestion, needsUser, waitingSince).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "cwd": { "type": "string", "description": "Optional working directory prefix filter." },
                    "source": { "type": "string", "enum": ["claude", "codex", "acp"], "description": "Optional provider filter." },
                    "activeOnly": { "type": "boolean", "description": "Only return currently active/running sessions." },
                    "needsUser": { "type": "boolean", "description": "Filter by whether the session has a pending permission or question." },
                    "createdBy": { "type": "string", "description": "Optional filter by spawning session ref ('<source>/<id>' or 'self')." },
                    "updatedSince": { "type": "string", "description": "Optional ISO-8601 / RFC-3339 lower bound on updatedAt." },
                    "activity": { "type": "string", "enum": ["working", "queued", "background", "idle"], "description": "Optional activity filter." },
                    "includeExternal": { "type": "boolean", "description": "Include read-only external (non-chat) sessions started outside Droppen (default false)." },
                    "includeArchived": { "type": "boolean", "description": "Include archived sessions (marked with archived: true; default false)." },
                    "offset": { "type": "integer", "minimum": 0, "description": "Pagination offset (default 0)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum number of sessions to return (default 50, max 200)." }
                }
            }),
            annotations: Some(READ_ONLY_ANNOTATIONS),
        },
        ToolDef {
            name: "send_message",
            description: "Send a cross-session message to another owned Droppen agent session (Claude Code, Codex, or ACP). Supports delivery modes 'queue' (default), 'steer' (inject into an in-flight turn on Claude/Codex; ACP protocol does not support mid-turn steering and falls back to 'queued' with steerNote), and 'interrupt' (stop the active turn and run this message next). A message that has to wait goes to the head or the tail of the target's queue as queuePosition says: 'tail' by default for 'queue', 'head' by default for 'steer' and 'interrupt', so a correction never runs after a backlog it supersedes. With 'interrupt' the message is queued and the active turn stopped in one step, so it runs before anything queued earlier. Returns deliveryStatus ('delivered' | 'steered' | 'queued'), qid, hop (how many agent messages in a row led here with no person in between, for the record only: there is no hop limit), and when queued the 1-based queuePosition it landed at (in read_session's queuedMessages order) and queueEnd ('head' | 'tail'); steer and interrupt actions are audited. Messages to one target are rate limited to six a minute per sender; past that the send is refused with 429 until the minute moves on.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "message"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref (e.g. 'claude/<id>', 'acp/<id>', 'codex/<id>') or unique Claude agentName / @agentName." },
                    "message": { "type": "string", "description": "Plain-text message to send (max 16 KiB)." },
                    "delivery": { "type": "string", "enum": ["queue", "steer", "interrupt"], "description": "Delivery mode when the target is busy: 'queue' (default), 'steer' (ahead of in-flight turn when supported), or 'interrupt' (stop the active turn; the message runs next)." },
                    "queuePosition": { "type": "string", "enum": ["head", "tail"], "description": "Where the message waits in the target's queue if it cannot run at once: 'head' (next, ahead of every message still waiting; behind one already steered into the CLI) or 'tail' (after them). Defaults to 'tail' for delivery 'queue' and 'head' for 'steer' and 'interrupt'. With 'steer' it is where the message waits if steering is refused (ACP always queues). While the target's process is still starting, 'head' can go ahead of the message that started it, if the CLI has not taken that message yet." },
                    "reason": { "type": "string", "description": "Optional reason recorded in the audit log (recommended for 'steer' and 'interrupt', max 1000 chars)." },
                    "idempotencyKey": { "type": "string", "description": "Optional key for this send, minted for you when omitted, empty or blank; null is refused, so leave the field out instead. A send whose answer never came names its key in the error: send_message again from this session with that key, the same target and the same message, and you get what became of the first, which it waits for if it is still under way, and nothing is delivered twice. That holds while the first is under way and for an hour after it went through on the server, not after you saw its error, on the same run of the server: later, or once the server has restarted, the send may be delivered again. A send that was refused can be made again under its key." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "cancel_queued_message",
            description: "Withdraw an unsteered queued message on another owned session before it starts running. Use the qid returned by send_message or listed in read_session's queuedMessages; returns 404 if already started and 409 if already steered.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "qid"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref (e.g. 'claude/<id>', 'acp/<id>', 'codex/<id>') or unique Claude agentName / @agentName." },
                    "qid": { "type": "string", "description": "Queue identifier returned by send_message or read_session." },
                    "reason": { "type": "string", "description": "Optional explanation recorded in the audit log (max 1000 chars)." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "read_session",
            description: "Read recent trimmed transcript messages, queuedMessages, and live status (including pending permission/question status and lineage) from another Droppen agent session (including read-only external sessions).",
            input_schema: json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref (e.g. 'claude/<id>', 'acp/<id>', 'codex/<id>') or unique Claude agentName / @agentName." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 30, "description": "Maximum recent messages to return (default 10)." },
                    "includeTools": { "type": "boolean", "description": "Include compact one-line tool call summaries (default false)." }
                }
            }),
            annotations: Some(READ_ONLY_ANNOTATIONS),
        },
        ToolDef {
            name: "start_session",
            description: "Start a new Droppen-managed AI session in an existing directory with full New Session options (source/provider, acpAgent, title, model, effort, permission mode including dangerous modes when passed explicitly). Omitted model/effort fall back to Droppen's UI composer defaults for CLI providers; an ACP agent's model, effort and permission mode must be ones it offers (a refusal names what it does offer), and omitted ones are the agent's own defaults. The answer's model and effort are what the session runs on: with choiceConfirmed true, both as the session itself reported them (an ACP session once its first message set them, a Codex session's first turn); with modelConfirmed true, the model at least (also a Claude Code process naming its model: its effort is the one it was started with, else its account's, and none for a model that takes none); otherwise, what it was started with, which it may still refuse or move away from. Omitted permission defaults to the provider's non-dangerous 'auto' mode (never inheriting stored UI defaults, dangerous or otherwise). Initial prompt is wrapped with agent lineage provenance (including account, permission and permission-source) and audited. Pick the Claude Code / Codex account (login profile, e.g. an API gateway) with 'account'; list_accounts names them. 'statusReceipts': false turns off the automatic status receipts Droppen sends reportTo about the new session.",
            input_schema: json!({
                "type": "object",
                "required": ["cwd", "initialPrompt"],
                "properties": {
                    "cwd": { "type": "string", "description": "Existing working directory inside home (must not be the chats directory)." },
                    "initialPrompt": { "type": "string", "description": "First prompt for the new session (1..=16 KiB)." },
                    "statusReceipts": { "type": "boolean", "description": "Whether Droppen sends the reportTo session automatic status receipts (turn_end, error, exit, waiting) for this session (default true): <cross-session-message from=\"droppen\" kind=\"status\"> messages from Droppen, not from the session, laid out as subscribe_status describes. reportTo may name any owned session, the same reach send_message has." },
                    "source": { "type": "string", "enum": ["claude", "codex", "acp"], "description": "Provider to launch (default 'claude')." },
                    "acpAgent": { "type": "string", "description": "Configured ACP agent id (required when source is 'acp'; forbidden otherwise)." },
                    "account": { "type": "string", "description": "Optional account (login profile) to run under, as New Session's account picker: an account id or its unique name from list_accounts, or 'local' (or null) for the CLI's own login. Omitted uses New Session's default (the default account, else the local login, or a rotation-pool account while the local login is signed out); an empty string is refused. An account labelled 'local' is picked by its id. Claude and Codex only; ACP agents refuse a named account. Alias: 'profile'." },
                    "title": { "type": "string", "description": "Optional custom display title (max 200 chars)." },
                    "model": { "type": "string", "description": "Optional model id (defaults to UI composer default for Claude/Codex, and to the agent's own default for an ACP agent, which refuses a model it does not offer and names the ones it does)." },
                    "effort": { "type": "string", "description": "Optional reasoning effort (defaults to UI composer default for Claude/Codex, and to the rung the model starts on for an ACP agent, which refuses an effort the model does not take and names the ones it does)." },
                    "permission": { "type": "string", "description": "Optional permission/sandbox mode (e.g. 'auto', 'acceptEdits', 'plan', 'dontAsk', 'bypassPermissions', 'read-only', 'full-access', 'danger-full-access', 'bypass-all', or an ACP agent permission mode id). When omitted, defaults to the provider's safe 'auto' mode (Claude 'auto', Codex 'auto'/workspace-write, ACP agent's 'auto' or closest non-dangerous auto-edit mode) and never inherits UI defaults." },
                    "reportTo": { "type": "string", "description": "Optional session ref the new session should report back to (defaults to caller ref). Unless statusReceipts is false, that session gets Droppen's status receipts about the new one; subscribe_status describes them." },
                    "idempotencyKey": { "type": "string", "description": "Optional caller-scoped idempotency key to prevent duplicate starts on retries." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "archive_session",
            description: "Archive any owned non-chat Droppen session (matching the UI Archive action). Refuses self-archiving (400) and refuses sessions that are running, have queued messages, pending permissions/questions, or active tracked background tasks (409). force=true interrupts an active turn and clears queued messages first, but does not terminate tracked background tasks. Response includes cancelledScheduledTasks, forceKilled (only when explicit archive force-stops a TimedOut Codex main PID after strict start-token verification, pid + executable basename only), terminatedChildren, survivingChildren, and schedulesTargetingSession (schedules still set to message, report to or notify it) when non-empty. Recorded in agent_audit_log with caller, target, reason, and force.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "reason"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref ('<source>/<id>') or unique Claude agentName / @agentName." },
                    "reason": { "type": "string", "description": "Required explanation for archiving (1..=1000 chars), recorded in agent_audit_log." },
                    "force": { "type": "boolean", "description": "Optional (default false): interrupt an active turn and clear queued messages before archiving (does not stop tracked background tasks)." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "unarchive_session",
            description: "Restore an archived owned non-chat Droppen session back to the active session list. Recorded in agent_audit_log.",
            input_schema: json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string", "description": "Target archived session ref ('<source>/<id>') or unique Claude agentName / @agentName." },
                    "reason": { "type": "string", "description": "Optional explanation recorded in agent_audit_log (max 1000 chars)." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "list_pending",
            description: "List all currently pending tool permission prompts and AskUserQuestion prompts across owned non-chat sessions, sorted oldest first.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Optional session filter ('<source>/<id>' or unique agentName)." },
                    "cwd": { "type": "string", "description": "Optional working directory prefix filter." }
                }
            }),
            annotations: Some(READ_ONLY_ANNOTATIONS),
        },
        ToolDef {
            name: "answer_permission",
            description: "Allow once or deny a pending tool permission prompt on another owned session. Persistent rules (allow_always / reject_always) and self-answering are strictly forbidden; reason is required and audited.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "requestId", "reason"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref ('<source>/<id>') or unique agentName / @agentName." },
                    "requestId": { "type": "string", "description": "Permission requestId from list_pending." },
                    "decision": { "type": "string", "enum": ["allow", "deny"], "description": "Allow once ('allow') or deny ('deny'). Provide either decision or optionId." },
                    "optionId": { "type": "string", "description": "Optional explicit optionId from list_pending (must be allow_once or reject_once)." },
                    "reason": { "type": "string", "description": "Required explanation for allowing or denying (1..=1000 chars)." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "answer_question",
            description: "Answer a pending AskUserQuestion on another owned session. Attribution and reason are included in the delivered answer and audited; self-answering is forbidden.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "requestId", "reason"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref ('<source>/<id>') or unique agentName / @agentName." },
                    "requestId": { "type": "string", "description": "Question requestId from list_pending." },
                    "answers": {
                        "type": "object",
                        "description": "Map of exact question text to selected option label (string) or labels (array of strings)."
                    },
                    "notes": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Optional map of exact question text to a short note beside the choice."
                    },
                    "response": { "type": "string", "description": "Free-text answer, with or instead of structured answers." },
                    "reason": { "type": "string", "description": "Required explanation for answering on behalf of the user (1..=1000 chars)." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "list_accounts",
            description: "List the Claude Code and Codex accounts (login profiles) start_session can run a new session under: id, name and provider only, never a credential. 'defaults' names, per provider, the account a start_session without 'account' uses right now.",
            input_schema: json!({ "type": "object", "properties": {} }),
            annotations: Some(READ_ONLY_ANNOTATIONS),
        },
        ToolDef {
            name: "subscribe_status",
            description: "Choose exactly which status events of another session you receive. Droppen then sends you a status receipt, once per state change: a <cross-session-message from=\"droppen\" kind=\"status\" event=\"…\" subject=\"<ref>\" status=\"…\" since=\"…\" sent=\"…\" id=\"…\" depth=\"…\"> whose body is one <status-receipt> element: <session ref name/>, <state event status for background/>, and, when they apply, <held reason for busy-children/>, <waiting-on kind request-id>what it asks</waiting-on>, <error kind>its text</error>, <note>the account rotation's decision</note>, <loop-limit max-depth held-back/>, and <last-line truncated>the first line of what the session last said</last-line> (turn_end and exit only). A receipt comes from Droppen, not from the session: answer the session itself with send_message (or answer_permission / answer_question with the request-id), never 'droppen'. Events: turn_end, the session ended a turn with nothing queued and is idle; error, it stopped on an error (kind usage_limit, rate_limit, auth, api_error, process_exit, interrupted or failed); exit, it lost its process with work in flight, and the next message starts it again; waiting, it has waited on a permission prompt or a question for several minutes. Subscribers get every turn_end; a reportTo's default turn_end waits until the sessions reporting to the target have settled, and one the hold limit sent says <held reason=\"hold_cap\"> with how many are still at work. Along a chain of automatic receipts and agent messages with no person in it, Droppen stops passing receipts at [agents] status_receipt_max_depth (default 100), with one loop_limit notice, and holds back further news about that session until a person's message starts a new chain; the agent messages themselves are held only by the per-pair rate (six a minute). Replaces your earlier choice for that session, including the default every reportTo session gets; an empty events list unsubscribes. Only sessions you could read_session and that Droppen drives can be watched (not external ones), never yourself. Pass target '*' to watch waiting, error or exit (not turn_end) across all Droppen-driven sessions you can read_session (including future ones), combined and deduplicated with per-session and reportTo receipts; '*' is separate, so [] for one session does not stop it.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "events"],
                "properties": {
                    "target": { "type": "string", "description": "Session to watch: ref (e.g. 'claude/<id>', 'acp/<id>', 'codex/<id>'), unique Claude agentName / @agentName, or '*' for all Droppen-driven sessions." },
                    "events": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["turn_end", "error", "exit", "waiting"] },
                        "description": "The events to receive ('*' accepts waiting, error, exit); [] to unsubscribe."
                    }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "set_status_receipts",
            description: "Turn off (or back on) the automatic status receipts Droppen sends you from sessions whose reportTo is you (on by default): the <cross-session-message from=\"droppen\" kind=\"status\"> messages subscribe_status describes. Subscriptions you made with subscribe_status are unaffected.",
            input_schema: json!({
                "type": "object",
                "required": ["enabled"],
                "properties": {
                    "enabled": { "type": "boolean", "description": "false: don't notify me; true: send them again." }
                }
            }),
            annotations: None,
        },
    ]
}

async fn call_tool(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    name: &str,
    args: Value,
) -> ToolCallResult {
    match name {
        "list_agents" => {
            let args: ListAgentsArgs = if args.is_null() {
                ListAgentsArgs::default()
            } else {
                match serde_json::from_value(args) {
                    Ok(parsed) => parsed,
                    Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
                }
            };
            let mut params: Vec<(&str, String)> = Vec::new();
            if let Some(cwd) = args.cwd.filter(|s| !s.is_empty()) {
                params.push(("cwd", cwd));
            }
            if let Some(source) = args.source.filter(|s| !s.is_empty()) {
                params.push(("source", source));
            }
            if let Some(active) = args.active_only {
                params.push(("activeOnly", active.to_string()));
            }
            if let Some(needs_user) = args.needs_user {
                params.push(("needsUser", needs_user.to_string()));
            }
            if let Some(created_by) = args.created_by.filter(|s| !s.is_empty()) {
                params.push(("createdBy", created_by));
            }
            if let Some(updated_since) = args.updated_since.filter(|s| !s.is_empty()) {
                params.push(("updatedSince", updated_since));
            }
            if let Some(activity) = args.activity.filter(|s| !s.is_empty()) {
                params.push(("activity", activity));
            }
            if let Some(include_external) = args.include_external {
                params.push(("includeExternal", include_external.to_string()));
            }
            if let Some(include_archived) = args.include_archived {
                params.push(("includeArchived", include_archived.to_string()));
            }
            if let Some(offset) = args.offset {
                params.push(("offset", offset.to_string()));
            }
            if let Some(limit) = args.limit {
                params.push(("limit", limit.to_string()));
            }
            let url = format!("{base_url}{AGENTS_LIST_PATH}");
            execute_request(client.get(&url).bearer_auth(token).query(&params)).await
        }
        "send_message" => send_message(client, base_url, token, args).await,
        "cancel_queued_message" => post_json_tool::<CancelQueuedMessageBody>(client, base_url, AGENTS_QUEUE_CANCEL_PATH, token, args).await,
        "read_session" => {
            let args: ReadSessionArgs = match serde_json::from_value(args) {
                Ok(parsed) => parsed,
                Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
            };
            let target = args.target.trim();
            if target.is_empty() {
                return ToolCallResult::text("target is required".to_string(), true);
            }
            let mut params: Vec<(&str, String)> = vec![("target", target.to_string())];
            if let Some(limit) = args.limit {
                params.push(("limit", limit.to_string()));
            }
            if let Some(include_tools) = args.include_tools {
                params.push(("includeTools", include_tools.to_string()));
            }
            let url = format!("{base_url}{AGENTS_TRANSCRIPT_QUERY_PATH}");
            execute_request(client.get(&url).bearer_auth(token).query(&params)).await
        }
        "start_session" => post_json_tool::<StartAgentSessionBody>(client, base_url, AGENTS_SESSIONS_PATH, token, args).await,
        "archive_session" => post_json_tool::<ArchiveAgentSessionBody>(client, base_url, AGENTS_SESSIONS_ARCHIVE_PATH, token, args).await,
        "unarchive_session" => post_json_tool::<UnarchiveAgentSessionBody>(client, base_url, AGENTS_SESSIONS_UNARCHIVE_PATH, token, args).await,
        "list_pending" => {
            let args: ListPendingArgs = if args.is_null() {
                ListPendingArgs::default()
            } else {
                match serde_json::from_value(args) {
                    Ok(parsed) => parsed,
                    Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
                }
            };
            let mut params: Vec<(&str, String)> = Vec::new();
            if let Some(target) = args.target.filter(|s| !s.is_empty()) {
                params.push(("target", target));
            }
            if let Some(cwd) = args.cwd.filter(|s| !s.is_empty()) {
                params.push(("cwd", cwd));
            }
            let url = format!("{base_url}{AGENTS_PENDING_PATH}");
            execute_request(client.get(&url).bearer_auth(token).query(&params)).await
        }
        "answer_permission" => post_json_tool::<AnswerAgentPermissionBody>(client, base_url, AGENTS_PERMISSIONS_ANSWER_PATH, token, args).await,
        "answer_question" => post_json_tool::<AnswerAgentQuestionBody>(client, base_url, AGENTS_QUESTIONS_ANSWER_PATH, token, args).await,
        "list_accounts" => {
            let url = format!("{base_url}{AGENTS_ACCOUNTS_PATH}");
            execute_request(client.get(&url).bearer_auth(token)).await
        }
        "subscribe_status" => post_json_tool::<SubscribeStatusBody>(client, base_url, AGENTS_STATUS_SUBSCRIBE_PATH, token, args).await,
        "set_status_receipts" => post_json_tool::<StatusReceiptsBody>(client, base_url, AGENTS_STATUS_RECEIPTS_PATH, token, args).await,
        other => schedules::call(client, base_url, token, other, &args)
            .await
            .unwrap_or_else(|| ToolCallResult::text(format!("unknown tool: {other}"), true)),
    }
}

async fn post_json_tool<T: DeserializeOwned + Serialize>(
    client: &reqwest::Client,
    base_url: &str,
    path: &str,
    token: &str,
    args: Value,
) -> ToolCallResult {
    let parsed: T = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
    };
    let request = client.post(format!("{base_url}{path}")).bearer_auth(token).json(&parsed);
    execute_request(waiting_as_for(path, request)).await
}

/// `request`, a call to `path`, waiting as long as a call to it gets
/// ([`longer_wait`]).
fn waiting_as_for(path: &str, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match longer_wait(path) {
        Some(wait) => request.timeout(wait),
        None => request,
    }
}

/// `send_message`, under an idempotency key: the caller's, or one minted
/// here. A send whose answer never came, or came cut short, may have gone
/// all the same, so the error says to make it again under that key, which
/// answers what became of it and delivers nothing twice for as long as the
/// server keeps the send: while it is under way, and for an hour after it
/// went through on the server, which can be before the error came, on that
/// run of the server ([`super::routes::KeyedSends`]).
async fn send_message(client: &reqwest::Client, base_url: &str, token: &str, mut args: Value) -> ToolCallResult {
    if let Value::Object(fields) = &mut args {
        let named = match fields.get("idempotencyKey") {
            None => false,
            Some(Value::String(key)) => !key.trim().is_empty(),
            // Not a key a send can be made again under, `null` included, as
            // the tool declares a string: said rather than replaced, as the
            // caller would make it again under its own.
            Some(_) => return ToolCallResult::text("invalid arguments: idempotencyKey must be a string".to_string(), true),
        };
        if !named {
            fields.insert("idempotencyKey".into(), Value::String(uuid::Uuid::new_v4().to_string()));
        }
    }
    let parsed: SendAgentMessageBody = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
    };
    let key = parsed.idempotency_key.clone().unwrap_or_default();
    let request = client.post(format!("{base_url}{AGENTS_SEND_PATH}")).bearer_auth(token).json(&parsed);
    match answered(waiting_as_for(AGENTS_SEND_PATH, request)).await {
        Ok(result) => result,
        Err(error) => ToolCallResult::text(
            format!(
                "{}; the message may have been delivered all the same: send_message again with idempotencyKey \"{key}\" from this session, with the same target and message, to learn what became of it without sending it twice: while the first send is under way, or within an hour after it went through on the server, not after this error, on the same run of the server; later, or once the server has restarted, it may be sent again",
                unanswered(&error)
            ),
            true,
        ),
    }
}

/// The wait a call to `path` gets in place of the client's [`HTTP_TIMEOUT`]:
/// a send's or a start's, which may start the target's agent first.
fn longer_wait(path: &str) -> Option<Duration> {
    matches!(path, AGENTS_SEND_PATH | AGENTS_SESSIONS_PATH).then_some(SPAWN_HTTP_TIMEOUT)
}

async fn execute_request(req: reqwest::RequestBuilder) -> ToolCallResult {
    answered(req).await.unwrap_or_else(|error| ToolCallResult::text(unanswered(&error), true))
}

/// The server's answer to `req`, or why there was none: an answer cut short
/// is none.
async fn answered(req: reqwest::RequestBuilder) -> Result<ToolCallResult, reqwest::Error> {
    let resp = req.send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if status.is_success() {
        return Ok(ToolCallResult::text(text, false));
    }
    let message = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| {
            v.get("hint")
                .or_else(|| v.get("error"))
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("HTTP {}: {text}", status.as_u16()));
    Ok(ToolCallResult::text(message, true))
}

/// What a call the server never answered, or answered cut short, says.
fn unanswered(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        format!("Droppen server did not answer in time: {error}")
    } else if error.is_body() || error.is_decode() {
        format!("Droppen server's answer was cut short: {error}")
    } else {
        format!("cannot reach Droppen server: {error}")
    }
}

#[cfg(test)]
mod tests;
