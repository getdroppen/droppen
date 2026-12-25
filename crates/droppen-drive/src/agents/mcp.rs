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
mod tools;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use tokio::sync::mpsc;

use droppen_base::process_env::{AGENTS_CONFIG_ENV, AGENTS_TOKEN_ENV, AGENTS_URL_ENV};

use crate::mcp_io::{read_bounded_line, RpcResponse, StdinLine};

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
use tools::listed_tools;
#[cfg(test)]
use tools::tool_definitions;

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
