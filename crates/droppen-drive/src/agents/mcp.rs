//! Pure-Rust stdio JSON-RPC 2.0 MCP server (`droppen mcp-agents`).
//!
//! Spawned as a child by ACP agents, Claude Code, or Codex to expose Droppen's
//! local cross-session agent bus (`list_agents`, `send_message`,
//! `cancel_queued_message`, `read_session`, `start_session`, `archive_session`,
//! `unarchive_session`, `list_pending`, `answer_permission`, `answer_question`,
//! `list_accounts`, `subscribe_status`, `set_status_receipts`).
//! Stdout carries nothing but line-delimited JSON-RPC 2.0 frames; no logs or
//! diagnostics are ever written there.

use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use droppen_base::process_env::{AGENTS_CONFIG_ENV, AGENTS_TOKEN_ENV, AGENTS_URL_ENV};
use droppen_http::openapi_ext::double_option;

use super::routes::{
    AGENTS_ACCOUNTS_PATH, AGENTS_LIST_PATH, AGENTS_PENDING_PATH, AGENTS_PERMISSIONS_ANSWER_PATH,
    AGENTS_QUESTIONS_ANSWER_PATH, AGENTS_QUEUE_CANCEL_PATH, AGENTS_SEND_PATH, AGENTS_SESSIONS_ARCHIVE_PATH,
    AGENTS_SESSIONS_PATH, AGENTS_SESSIONS_UNARCHIVE_PATH, AGENTS_TRANSCRIPT_QUERY_PATH,
};
use super::status::{AGENTS_STATUS_RECEIPTS_PATH, AGENTS_STATUS_SUBSCRIBE_PATH};
use super::token::MCP_SERVER_NAME;

const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
/// Maximum bytes accepted for a single JSON-RPC line on stdin (1 MiB).
const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Maximum bytes accepted for a `DROPPEN_AGENTS_CONFIG` JSON file (64 KiB).
const MAX_CONFIG_BYTES: u64 = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum StdinLine {
    Line(String),
    TooLong,
    InvalidUtf8,
}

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
struct ToolDef {
    name: &'static str,
    description: &'static str,
    input_schema: Value,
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

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SendMessageArgs {
    target: String,
    message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queue_position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelQueuedMessageArgs {
    target: String,
    qid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadSessionArgs {
    target: String,
    limit: Option<u64>,
    include_tools: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StartSessionArgs {
    cwd: String,
    initial_prompt: String,
    #[serde(default, alias = "provider", skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(default, alias = "permissionMode", skip_serializing_if = "Option::is_none")]
    permission: Option<String>,
    /// Three states, forwarded as they came: absent, `null` (the local login), or a name/id.
    #[serde(
        default,
        alias = "profile",
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    account: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    report_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status_receipts: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ArchiveSessionArgs {
    target: String,
    reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    force: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct UnarchiveSessionArgs {
    target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListPendingArgs {
    target: Option<String>,
    cwd: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AnswerPermissionArgs {
    target: String,
    request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    option_id: Option<String>,
    reason: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AnswerQuestionArgs {
    target: String,
    request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answers: Option<HashMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notes: Option<HashMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response: Option<String>,
    reason: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SubscribeStatusArgs {
    target: String,
    events: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusReceiptsArgs {
    enabled: bool,
}

/// Read one `\n`-terminated line up to `limit` bytes. Oversized lines are
/// drained cleanly through `\n` (or EOF) without further allocation so the next
/// frame starts at a clean boundary.
fn read_bounded_line<R: BufRead>(reader: &mut R, limit: usize) -> std::io::Result<Option<StdinLine>> {
    let mut buf = Vec::new();
    let mut too_long = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            if too_long {
                return Ok(Some(StdinLine::TooLong));
            }
            if buf.is_empty() {
                return Ok(None);
            }
            return Ok(Some(match String::from_utf8(buf) {
                Ok(line) => StdinLine::Line(line),
                Err(_) => StdinLine::InvalidUtf8,
            }));
        }
        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            let take = newline_pos + 1;
            if !too_long {
                if buf.len() + take > limit {
                    too_long = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(&available[..take]);
                }
            }
            reader.consume(take);
            if too_long {
                return Ok(Some(StdinLine::TooLong));
            }
            return Ok(Some(match String::from_utf8(buf) {
                Ok(line) => StdinLine::Line(line),
                Err(_) => StdinLine::InvalidUtf8,
            }));
        }
        let len = available.len();
        if !too_long {
            if buf.len() + len > limit {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(len);
    }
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
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .no_proxy()
        .build()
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

async fn serve_lines<W: Write>(
    mut rx: mpsc::Receiver<std::io::Result<StdinLine>>,
    mut writer: W,
    client: &reqwest::Client,
    creds: &Credentials,
) -> Result<(), String> {
    while let Some(item) = rx.recv().await {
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

        let response = dispatch(client, creds, id, &req.method, req.params).await;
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
        "tools/list" => RpcResponse::ok(id, ToolListResult { tools: tool_definitions() }),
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
                    "reason": { "type": "string", "description": "Optional reason recorded in the audit log (recommended for 'steer' and 'interrupt', max 1000 chars)." }
                }
            }),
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
        },
        ToolDef {
            name: "archive_session",
            description: "Archive any owned non-chat Droppen session (matching the UI Archive action). Refuses self-archiving (400) and refuses sessions that are running, have queued messages, pending permissions/questions, or active tracked background tasks (409). force=true interrupts an active turn and clears queued messages first, but does not terminate tracked background tasks. Response includes cancelledScheduledTasks, forceKilled (only when explicit archive force-stops a TimedOut Codex main PID after strict start-token verification, pid + executable basename only), terminatedChildren, and survivingChildren when non-empty. Recorded in agent_audit_log with caller, target, reason, and force.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "reason"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref ('<source>/<id>') or unique Claude agentName / @agentName." },
                    "reason": { "type": "string", "description": "Required explanation for archiving (1..=1000 chars), recorded in agent_audit_log." },
                    "force": { "type": "boolean", "description": "Optional (default false): interrupt an active turn and clear queued messages before archiving (does not stop tracked background tasks)." }
                }
            }),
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
        },
        ToolDef {
            name: "list_accounts",
            description: "List the Claude Code and Codex accounts (login profiles) start_session can run a new session under: id, name and provider only, never a credential. 'defaults' names, per provider, the account a start_session without 'account' uses right now.",
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        ToolDef {
            name: "subscribe_status",
            description: "Choose exactly which status events of another session you receive. Droppen then sends you a status receipt, once per state change: a <cross-session-message from=\"droppen\" kind=\"status\" event=\"…\" subject=\"<ref>\" status=\"…\" since=\"…\" sent=\"…\" id=\"…\" depth=\"…\"> whose body is one <status-receipt> element: <session ref name/>, <state event status for background/>, and, when they apply, <held reason for busy-children/>, <waiting-on kind request-id>what it asks</waiting-on>, <error kind>its text</error>, <note>the account rotation's decision</note>, <loop-limit max-depth held-back/>, and <last-line truncated>the first line of what the session last said</last-line> (turn_end and exit only). A receipt comes from Droppen, not from the session: answer the session itself with send_message (or answer_permission / answer_question with the request-id), never 'droppen'. Events: turn_end, the session ended a turn with nothing queued and is idle; error, it stopped on an error (kind usage_limit, rate_limit, auth, api_error, process_exit, interrupted or failed); exit, it lost its process with work in flight, and the next message starts it again; waiting, it has waited on a permission prompt or a question for several minutes. Subscribers get every turn_end; a reportTo's default turn_end waits until the sessions reporting to the target have settled, and one the hold limit sent says <held reason=\"hold_cap\"> with how many are still at work. Along a chain of automatic receipts and agent messages with no person in it, Droppen stops passing receipts at [agents] status_receipt_max_depth (default 100), with one loop_limit notice, and holds back further news about that session until a person's message starts a new chain; the agent messages themselves are held only by the per-pair rate (six a minute). Replaces your earlier choice for that session, including the default every reportTo session gets; an empty events list unsubscribes. Only sessions you could read_session and that Droppen drives can be watched (not external ones), never yourself.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "events"],
                "properties": {
                    "target": { "type": "string", "description": "Session to watch: ref (e.g. 'claude/<id>', 'acp/<id>', 'codex/<id>') or unique Claude agentName / @agentName." },
                    "events": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["turn_end", "error", "exit", "waiting"] },
                        "description": "The events to receive; [] to unsubscribe."
                    }
                }
            }),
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
        "send_message" => {
            let args: SendMessageArgs = match serde_json::from_value(args) {
                Ok(parsed) => parsed,
                Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
            };
            let url = format!("{base_url}{AGENTS_SEND_PATH}");
            execute_request(client.post(&url).bearer_auth(token).json(&args)).await
        }
        "cancel_queued_message" => {
            let args: CancelQueuedMessageArgs = match serde_json::from_value(args) {
                Ok(parsed) => parsed,
                Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
            };
            let url = format!("{base_url}{AGENTS_QUEUE_CANCEL_PATH}");
            execute_request(client.post(&url).bearer_auth(token).json(&args)).await
        }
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
        "start_session" => {
            let args: StartSessionArgs = match serde_json::from_value(args) {
                Ok(parsed) => parsed,
                Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
            };
            let url = format!("{base_url}{AGENTS_SESSIONS_PATH}");
            execute_request(client.post(&url).bearer_auth(token).json(&args)).await
        }
        "archive_session" => {
            let args: ArchiveSessionArgs = match serde_json::from_value(args) {
                Ok(parsed) => parsed,
                Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
            };
            let url = format!("{base_url}{AGENTS_SESSIONS_ARCHIVE_PATH}");
            execute_request(client.post(&url).bearer_auth(token).json(&args)).await
        }
        "unarchive_session" => {
            let args: UnarchiveSessionArgs = match serde_json::from_value(args) {
                Ok(parsed) => parsed,
                Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
            };
            let url = format!("{base_url}{AGENTS_SESSIONS_UNARCHIVE_PATH}");
            execute_request(client.post(&url).bearer_auth(token).json(&args)).await
        }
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
        "answer_permission" => {
            let args: AnswerPermissionArgs = match serde_json::from_value(args) {
                Ok(parsed) => parsed,
                Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
            };
            let url = format!("{base_url}{AGENTS_PERMISSIONS_ANSWER_PATH}");
            execute_request(client.post(&url).bearer_auth(token).json(&args)).await
        }
        "answer_question" => {
            let args: AnswerQuestionArgs = match serde_json::from_value(args) {
                Ok(parsed) => parsed,
                Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
            };
            let url = format!("{base_url}{AGENTS_QUESTIONS_ANSWER_PATH}");
            execute_request(client.post(&url).bearer_auth(token).json(&args)).await
        }
        "list_accounts" => {
            let url = format!("{base_url}{AGENTS_ACCOUNTS_PATH}");
            execute_request(client.get(&url).bearer_auth(token)).await
        }
        "subscribe_status" => {
            let args: SubscribeStatusArgs = match serde_json::from_value(args) {
                Ok(parsed) => parsed,
                Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
            };
            let url = format!("{base_url}{AGENTS_STATUS_SUBSCRIBE_PATH}");
            execute_request(client.post(&url).bearer_auth(token).json(&args)).await
        }
        "set_status_receipts" => {
            let args: StatusReceiptsArgs = match serde_json::from_value(args) {
                Ok(parsed) => parsed,
                Err(error) => return ToolCallResult::text(format!("invalid arguments: {error}"), true),
            };
            let url = format!("{base_url}{AGENTS_STATUS_RECEIPTS_PATH}");
            execute_request(client.post(&url).bearer_auth(token).json(&args)).await
        }
        other => ToolCallResult::text(format!("unknown tool: {other}"), true),
    }
}

async fn execute_request(req: reqwest::RequestBuilder) -> ToolCallResult {
    match req.send().await {
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if status.is_success() {
                ToolCallResult::text(text, false)
            } else {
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
                ToolCallResult::text(message, true)
            }
        }
        Err(error) => ToolCallResult::text(format!("cannot reach Droppen server: {error}"), true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gotcha::axum::{
        extract::Query,
        routing::{get, post},
        Json, Router,
    };
    use std::io::Cursor;

    async fn run_framed_lines(raw_input: &[u8], limit: usize, base_url: &str) -> Vec<Value> {
        let mut cursor = Cursor::new(raw_input);
        let (tx, rx) = mpsc::channel(32);
        while let Some(line) = read_bounded_line(&mut cursor, limit).expect("read") {
            tx.send(Ok(line)).await.expect("send");
        }
        drop(tx);

        let mut output = Vec::new();
        let client = http_client().expect("the client");
        let creds = Credentials::Inline {
            base_url: base_url.to_string(),
            token: "rha1.test-token".to_string(),
        };
        serve_lines(rx, &mut output, &client, &creds).await.expect("serve");
        String::from_utf8(output)
            .expect("utf8")
            .lines()
            .map(|l| serde_json::from_str(l).expect("json"))
            .collect()
    }

    #[tokio::test]
    async fn stdio_mcp_handles_handshake_and_proxies_all_eleven_tools_over_loopback() {
        let app = Router::new()
            .route(
                "/api/agents",
                get(|headers: gotcha::axum::http::HeaderMap, Query(q): Query<HashMap<String, String>>| async move {
                    assert_eq!(
                        headers.get("authorization").and_then(|v| v.to_str().ok()),
                        Some("Bearer rha1.test-token")
                    );
                    assert_eq!(q.get("includeArchived").map(String::as_str), Some("true"));
                    Json(json!({
                        "self": { "ref": "acp/s1" },
                        "agents": [{ "ref": "claude/c1" }],
                        "total": 1,
                        "offset": 0,
                        "limit": 50,
                        "hasMore": false
                    }))
                }),
            )
            .route(
                "/api/agents/send",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["target"], "worker-a");
                    assert_eq!(body["message"], "switch plan");
                    assert_eq!(body["delivery"], "steer");
                    assert_eq!(body["queuePosition"], "tail");
                    assert_eq!(body["reason"], "updated spec");
                    Json(json!({
                        "accepted": true,
                        "queued": false,
                        "deliveryStatus": "steered",
                        "qid": "q-123",
                        "target": "claude/c1",
                        "hop": 1
                    }))
                }),
            )
            .route(
                "/api/agents/queue/cancel",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["target"], "worker-a");
                    assert_eq!(body["qid"], "q-999");
                    assert_eq!(body["reason"], "obsolete");
                    Json(json!({ "cancelled": true, "target": "claude/c1", "qid": "q-999" }))
                }),
            )
            .route(
                "/api/agents/transcript",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    assert_eq!(q.get("target").map(String::as_str), Some("worker-a"));
                    Json(json!({ "target": "claude/c1", "queuedMessages": [], "items": [] }))
                }),
            )
            .route(
                "/api/agents/sessions",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["cwd"], "/repo");
                    assert_eq!(body["initialPrompt"], "do work");
                    assert!(body.get("profile").is_none(), "the alias travels as `account`");
                    // Absent, null and a name each arrive as they were sent.
                    let account = match body.get("account") {
                        None => "absent".to_string(),
                        Some(Value::Null) => "null".to_string(),
                        Some(other) => other.as_str().expect("account is a string").to_string(),
                    };
                    Json(json!({ "ref": "claude/new-1", "id": "new-1", "duplicate": false, "sentAccount": account }))
                }),
            )
            .route(
                "/api/agents/accounts",
                get(|| async move {
                    Json(json!({
                        "accounts": [{ "id": "56a10c00-5833-481a-8964-6c1ae60d0f75", "name": "Gateway", "provider": "claude" }],
                        "defaults": { "claude": { "id": null, "name": "local" } }
                    }))
                }),
            )
            .route(
                "/api/agents/sessions/archive",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["target"], "worker-a");
                    assert_eq!(body["reason"], "task complete");
                    assert_eq!(body["force"], true);
                    Json(json!({ "archived": true, "target": "claude/c1", "force": true, "interrupted": true }))
                }),
            )
            .route(
                "/api/agents/sessions/unarchive",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["target"], "claude/c1");
                    assert_eq!(body["reason"], "reopen for follow-up");
                    Json(json!({ "unarchived": true, "target": "claude/c1" }))
                }),
            )
            .route(
                "/api/agents/pending",
                get(|| async move { Json(json!({ "permissions": [], "questions": [], "total": 0 })) }),
            )
            .route(
                "/api/agents/permissions/answer",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["decision"], "allow");
                    assert_eq!(body["reason"], "safe test");
                    Json(json!({ "target": "claude/c1", "answeredBy": "agent:boss (acp/s1)" }))
                }),
            )
            .route(
                "/api/agents/questions/answer",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["response"], "Option A");
                    assert_eq!(body["reason"], "user approved");
                    Json(json!({ "target": "claude/c1", "answeredBy": "agent:boss (acp/s1)" }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, app).await;
        });

        let inputs = [
            json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}).to_string(),
            json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string(),
            json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}).to_string(),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}).to_string(),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_agents","arguments":{"needsUser":true,"includeArchived":true,"limit":100}}}).to_string(),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"send_message","arguments":{"target":"worker-a","message":"switch plan","delivery":"steer","queuePosition":"tail","reason":"updated spec"}}}).to_string(),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"cancel_queued_message","arguments":{"target":"worker-a","qid":"q-999","reason":"obsolete"}}}).to_string(),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"read_session","arguments":{"target":"worker-a"}}}).to_string(),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"start_session","arguments":{"cwd":"/repo","initialPrompt":"do work"}}}).to_string(),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"archive_session","arguments":{"target":"worker-a","reason":"task complete","force":true}}}).to_string(),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"unarchive_session","arguments":{"target":"claude/c1","reason":"reopen for follow-up"}}}).to_string(),
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"list_pending","arguments":{}}}).to_string(),
            json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"answer_permission","arguments":{"target":"worker-a","requestId":"p1","decision":"allow","reason":"safe test"}}}).to_string(),
            json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"answer_question","arguments":{"target":"worker-a","requestId":"q1","response":"Option A","reason":"user approved"}}}).to_string(),
            json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"list_accounts","arguments":{}}}).to_string(),
            json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"start_session","arguments":{"cwd":"/repo","initialPrompt":"do work","profile":"Gateway"}}}).to_string(),
            json!({"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"start_session","arguments":{"cwd":"/repo","initialPrompt":"do work","account":null}}}).to_string(),
        ];
        let joined = format!("{}\n", inputs.join("\n"));
        let lines = run_framed_lines(joined.as_bytes(), MAX_LINE_BYTES, &format!("http://{addr}")).await;
        server.abort();

        assert_eq!(lines.len(), 16, "notification produces no response");
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[1]["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(lines[1]["result"]["serverInfo"]["name"], "droppen-agents");
        let tools = lines[2]["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 13);
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(
            names,
            vec![
                "list_agents",
                "send_message",
                "cancel_queued_message",
                "read_session",
                "start_session",
                "archive_session",
                "unarchive_session",
                "list_pending",
                "answer_permission",
                "answer_question",
                "list_accounts",
                "subscribe_status",
                "set_status_receipts",
            ]
        );
        // Verify list_agents exposes includeArchived, send_message exposes delivery, queuePosition & reason,
        // start_session exposes full New Session options, and archive_session exposes reason & force.
        assert!(tools[0]["inputSchema"]["properties"].get("includeArchived").is_some());
        let send_props = &tools[1]["inputSchema"]["properties"];
        assert!(send_props.get("delivery").is_some());
        assert_eq!(send_props["queuePosition"]["enum"], json!(["head", "tail"]));
        assert!(send_props.get("reason").is_some());
        // Loop protection is the pair's rate, and the tool says so.
        let send_description = tools[1]["description"].as_str().unwrap_or_default();
        assert!(send_description.contains("there is no hop limit"), "{send_description}");
        assert!(send_description.contains("six a minute per sender"), "{send_description}");
        let start_props = &tools[4]["inputSchema"]["properties"];
        assert!(start_props.get("permission").is_some());
        assert!(start_props.get("model").is_some());
        assert!(start_props.get("effort").is_some());
        assert!(start_props.get("account").is_some());
        let archive_props = &tools[5]["inputSchema"]["properties"];
        assert!(archive_props.get("reason").is_some());
        assert!(archive_props.get("force").is_some());
        let archive_desc = tools[5]["description"].as_str().unwrap_or_default();
        assert!(
            archive_desc.contains("forceKilled"),
            "archive_session tool description must document forceKilled: {archive_desc}"
        );
        // What a receipt is and how to answer it is said once, here, rather
        // than in every receipt.
        let described = |name: &str| {
            tools.iter().find(|tool| tool["name"] == name).and_then(|tool| tool["description"].as_str()).unwrap_or_default().to_string()
        };
        let subscribe = described("subscribe_status");
        for needle in ["<status-receipt>", "not from the session", "answer the session itself", "loop_limit", "<last-line truncated>"] {
            assert!(subscribe.contains(needle), "{needle}: {subscribe}");
        }
        assert!(described("set_status_receipts").contains("subscribe_status describes"));
        let start_description = |field: &str| start_props[field]["description"].as_str().unwrap_or_default().to_string();
        assert!(start_description("statusReceipts").contains("not from the session"));
        assert!(start_description("reportTo").contains("subscribe_status describes them"));

        for (offset, line) in lines[3..16].iter().enumerate() {
            let idx = offset + 3;
            assert_eq!(line["result"]["isError"], false, "line {idx}: {line}");
        }
        assert!(lines[3]["result"]["content"][0]["text"].as_str().unwrap().contains("claude/c1"));
        assert!(lines[4]["result"]["content"][0]["text"].as_str().unwrap().contains("steered"));
        assert!(lines[5]["result"]["content"][0]["text"].as_str().unwrap().contains("q-999"));
        assert!(lines[7]["result"]["content"][0]["text"].as_str().unwrap().contains("claude/new-1"));
        assert!(lines[8]["result"]["content"][0]["text"].as_str().unwrap().contains("\"archived\":true"));
        assert!(lines[9]["result"]["content"][0]["text"].as_str().unwrap().contains("\"unarchived\":true"));
        let text = |i: usize| lines[i]["result"]["content"][0]["text"].as_str().unwrap().to_string();
        assert!(text(7).contains(r#""sentAccount":"absent""#), "{}", text(7));
        assert!(text(13).contains("Gateway") && text(13).contains("defaults"), "{}", text(13));
        assert!(text(14).contains(r#""sentAccount":"Gateway""#), "{}", text(14));
        assert!(text(15).contains(r#""sentAccount":"null""#), "{}", text(15));
    }

    #[tokio::test]
    async fn the_status_tools_proxy_their_arguments_and_start_session_carries_the_opt_out() {
        let app = Router::new()
            .route(
                "/api/agents/status/subscribe",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["target"], "worker-a");
                    assert_eq!(body["events"], json!(["error", "exit"]));
                    Json(json!({ "target": "claude/c1", "events": ["error", "exit"], "reportTo": true }))
                }),
            )
            .route(
                "/api/agents/status/receipts",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body, json!({ "enabled": false }));
                    Json(json!({ "enabled": false }))
                }),
            )
            .route(
                "/api/agents/sessions",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["statusReceipts"], false);
                    Json(json!({ "ref": "claude/new-2", "id": "new-2", "duplicate": false }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, app).await;
        });

        let inputs = [
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"subscribe_status","arguments":{"target":"worker-a","events":["error","exit"]}}}).to_string(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"set_status_receipts","arguments":{"enabled":false}}}).to_string(),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"start_session","arguments":{"cwd":"/repo","initialPrompt":"do work","statusReceipts":false}}}).to_string(),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"subscribe_status","arguments":{"target":"worker-a"}}}).to_string(),
        ];
        let joined = format!("{}\n", inputs.join("\n"));
        let lines = run_framed_lines(joined.as_bytes(), MAX_LINE_BYTES, &format!("http://{addr}")).await;
        server.abort();

        assert_eq!(lines.len(), 4);
        for line in &lines[..3] {
            assert_eq!(line["result"]["isError"], false, "{line}");
        }
        assert!(lines[0]["result"]["content"][0]["text"].as_str().unwrap().contains("\"reportTo\":true"));
        assert!(lines[2]["result"]["content"][0]["text"].as_str().unwrap().contains("claude/new-2"));
        assert_eq!(lines[3]["result"]["isError"], true, "events is required: {}", lines[3]);
    }

    #[tokio::test]
    async fn jsonrpc_distinguishes_null_id_parse_errors_and_invalid_params() {
        let inputs = [
            json!({"jsonrpc":"2.0","method":"ping","params":{}}).to_string(),
            json!({"jsonrpc":"2.0","id":null,"method":"ping","params":{}}).to_string(),
            "{not valid json".to_string(),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{}}).to_string(),
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"list_agents","arguments":"bad"}}).to_string(),
            json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"list_agents","arguments":{"limit":"ten"}}}).to_string(),
        ];
        let joined = format!("{}\n", inputs.join("\n"));
        let lines = run_framed_lines(joined.as_bytes(), MAX_LINE_BYTES, "http://127.0.0.1:1").await;

        assert_eq!(lines.len(), 5, "{lines:#?}");
        assert_eq!(lines[0]["id"], Value::Null);
        assert!(lines[0]["result"].is_object());

        assert_eq!(lines[1]["id"], Value::Null);
        assert_eq!(lines[1]["error"]["code"], -32700);

        assert_eq!(lines[2]["id"], 10);
        assert_eq!(lines[2]["error"]["code"], -32602);

        assert_eq!(lines[3]["id"], 11);
        assert_eq!(lines[3]["error"]["code"], -32602);

        assert_eq!(lines[4]["id"], 12);
        assert_eq!(lines[4]["result"]["isError"], true);
        assert!(lines[4]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("invalid arguments"));
    }

    #[tokio::test]
    async fn oversized_stdin_line_returns_parse_error_and_drains_cleanly() {
        let oversized = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{}\"}}\n", "x".repeat(256));
        let valid = format!("{}\n", json!({"jsonrpc":"2.0","id":2,"method":"ping","params":{}}));
        let combined = format!("{oversized}{valid}");

        let lines = run_framed_lines(combined.as_bytes(), 128, "http://127.0.0.1:1").await;
        assert_eq!(lines.len(), 2, "{lines:#?}");
        assert_eq!(lines[0]["id"], Value::Null);
        assert_eq!(lines[0]["error"]["code"], -32700);
        assert_eq!(lines[1]["id"], 2);
        assert!(lines[1]["result"].is_object());
    }

    #[test]
    fn read_bounded_line_retries_eintr() {
        struct InterruptOnceReader<'a> {
            interrupted: bool,
            data: &'a [u8],
            pos: usize,
        }
        impl std::io::Read for InterruptOnceReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let rem = &self.data[self.pos..];
                let n = rem.len().min(buf.len());
                buf[..n].copy_from_slice(&rem[..n]);
                self.pos += n;
                Ok(n)
            }
        }
        impl BufRead for InterruptOnceReader<'_> {
            fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "EINTR"));
                }
                Ok(&self.data[self.pos..])
            }
            fn consume(&mut self, amt: usize) {
                self.pos = (self.pos + amt).min(self.data.len());
            }
        }

        let mut reader = InterruptOnceReader {
            interrupted: false,
            data: b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
            pos: 0,
        };
        let line = read_bounded_line(&mut reader, 1024).expect("should retry EINTR");
        assert_eq!(
            line,
            Some(StdinLine::Line("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n".to_string()))
        );
    }

    #[tokio::test]
    async fn config_file_credentials_resolve_lazily_after_handshake() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("codex-lazy.json");
        let creds = Credentials::ConfigFile(cfg.clone());
        let client = http_client().expect("the client");

        let init = serde_json::to_value(
            dispatch(&client, &creds, json!(1), "initialize", json!({ "protocolVersion": "2025-06-18" })).await,
        )
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "droppen-agents");
        let list = serde_json::to_value(dispatch(&client, &creds, json!(2), "tools/list", json!({})).await).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), tool_definitions().len());

        let before = serde_json::to_value(
            dispatch(&client, &creds, json!(3), "tools/call", json!({ "name": "list_agents", "arguments": {} })).await,
        )
        .unwrap();
        assert_eq!(before["result"]["isError"], true);

        let app = Router::new().route(
            "/api/agents",
            get(|headers: gotcha::axum::http::HeaderMap| async move {
                assert_eq!(
                    headers.get("authorization").and_then(|v| v.to_str().ok()),
                    Some("Bearer rha1.lazy-token")
                );
                Json(json!({ "self": { "ref": "codex/t1" }, "agents": [], "total": 0, "offset": 0, "limit": 50, "hasMore": false }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = gotcha::axum::serve(listener, app).await;
        });

        droppen_base::fsutil::write_private(
            &cfg,
            &serde_json::to_vec(&json!({ "url": format!("http://{addr}"), "token": "rha1.lazy-token" })).unwrap(),
        )
        .expect("write private cfg");

        let after = serde_json::to_value(
            dispatch(&client, &creds, json!(4), "tools/call", json!({ "name": "list_agents", "arguments": {} })).await,
        )
        .unwrap();
        server.abort();
        assert_eq!(after["result"]["isError"], false);
        assert!(after["result"]["content"][0]["text"].as_str().unwrap().contains("codex/t1"));
    }

    #[test]
    fn credentials_env_precedence_prefers_config_file_over_inline_vars() {
        let lookup_both = |key: &str| match key {
            AGENTS_CONFIG_ENV => Some(" /private/codex.json ".to_string()),
            AGENTS_URL_ENV => Some("http://127.0.0.1:4321/".to_string()),
            AGENTS_TOKEN_ENV => Some("rha1.inline".to_string()),
            _ => None,
        };
        assert_eq!(
            Credentials::from_lookup(lookup_both),
            Ok(Credentials::ConfigFile(PathBuf::from("/private/codex.json")))
        );

        let lookup_blank_cfg = |key: &str| match key {
            AGENTS_CONFIG_ENV => Some("   ".to_string()),
            AGENTS_URL_ENV => Some("http://127.0.0.1:4321/".to_string()),
            AGENTS_TOKEN_ENV => Some("rha1.inline".to_string()),
            _ => None,
        };
        assert_eq!(
            Credentials::from_lookup(lookup_blank_cfg),
            Ok(Credentials::Inline {
                base_url: "http://127.0.0.1:4321".to_string(),
                token: "rha1.inline".to_string(),
            })
        );

        assert!(Credentials::from_lookup(|_| None).is_err());
    }

    #[test]
    fn credentials_config_loader_validates_permissions_size_json_and_error_kinds() {
        let dir = tempfile::tempdir().expect("tempdir");

        let missing = dir.path().join("not-ready.json");
        let err = Credentials::ConfigFile(missing.clone()).resolve().unwrap_err();
        assert_eq!(err, "session credentials not ready yet");
        assert!(!err.contains(&missing.display().to_string()), "must not expose path: {err}");

        let bad_json = dir.path().join("bad.json");
        droppen_base::fsutil::write_private(&bad_json, b"{not json").expect("write");
        let err = Credentials::ConfigFile(bad_json).resolve().unwrap_err();
        assert!(err.contains("invalid agent config file"), "{err}");

        let empty_fields = dir.path().join("empty.json");
        droppen_base::fsutil::write_private(&empty_fields, br#"{"url":"  ","token":""}"#).expect("write");
        let err = Credentials::ConfigFile(empty_fields).resolve().unwrap_err();
        assert!(err.contains("missing url or token"), "{err}");

        let huge = dir.path().join("huge.json");
        let big_payload = format!(
            r#"{{"url":"http://127.0.0.1:1","token":"{}"}}"#,
            "a".repeat(MAX_CONFIG_BYTES as usize + 128)
        );
        droppen_base::fsutil::write_private(&huge, big_payload.as_bytes()).expect("write");
        let err = Credentials::ConfigFile(huge).resolve().unwrap_err();
        assert!(err.contains("exceeds"), "{err}");

        let subdir = dir.path().join("a-dir");
        std::fs::create_dir(&subdir).expect("mkdir");
        let err = Credentials::ConfigFile(subdir.clone()).resolve().unwrap_err();
        assert!(!err.contains("not ready yet"), "directory is not NotFound: {err}");
        assert!(!err.contains(&subdir.display().to_string()), "must not expose path: {err}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let loose = dir.path().join("loose.json");
            droppen_base::fsutil::write_private(
                &loose,
                br#"{"url":"http://127.0.0.1:1","token":"rha1.secret"}"#,
            )
            .expect("write");
            std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");
            let err = Credentials::ConfigFile(loose.clone()).resolve().unwrap_err();
            assert!(err.contains("readable by others"), "{err}");
            assert!(!err.contains(&loose.display().to_string()), "must not expose path: {err}");

            if unsafe { libc::geteuid() } != 0 {
                let unreadable = dir.path().join("unreadable.json");
                droppen_base::fsutil::write_private(
                    &unreadable,
                    br#"{"url":"http://127.0.0.1:1","token":"rha1.secret"}"#,
                )
                .expect("write");
                std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
                let err = Credentials::ConfigFile(unreadable.clone()).resolve().unwrap_err();
                assert!(err.contains("cannot open agent config file"), "{err}");
                assert!(!err.contains("not ready yet"), "{err}");
                assert!(!err.contains(&unreadable.display().to_string()), "must not expose path: {err}");
                let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
}
