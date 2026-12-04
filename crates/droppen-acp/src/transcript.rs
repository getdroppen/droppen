//! Shared ACP JSONL transcript format: records, translation of ACP updates,
//! parsing into [`TranscriptItem`]s, and header/choice/context reading.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use droppen_base::time::{iso8601, mtime_ms};
use droppen_http::openapi_ext::Nullable;
use droppen_instance::identity::ServerId;
use droppen_instance::paths::Paths;
use droppen_sessions::context::ContextUsage;
use droppen_sessions::item_log::ItemLog;
use droppen_sessions::resume::{Resumable, ResumableLines, Resumed};
use droppen_sessions::tool_display::diff_of;
use droppen_sessions::util::{
    first_line_of, make_item, make_tool_item, read_head_lines, read_tail_lines, title_line, try_parse, FileCache, FileRef, ItemKind,
    McpNotice, McpNoticeReason, Role, ToolDisplay, TranscriptItem, TurboChange,
};
use droppen_sessions::{Purged, SessionActivity, SessionScope, SessionStatus, SessionSummary, Source};
use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::protocol::{ContentBlock, SessionUpdate, ToolCallContent, ToolCallStatus, ToolKind};

/// How much of a transcript's start is read for its working directory and title.
pub const HEAD_BYTES: usize = 64 * 1024;
/// How long a tool's one-line summary may be.
const LINE: usize = 180;

/// Whether `id` can name a session: only the ids that cannot leave the
/// directory are let near a path.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// What a transcript's `session` record says about the session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Header {
    /// The id the agent gave the session; what it is reopened and spoken to by.
    pub agent_session_id: Option<String>,
    /// Where it runs.
    pub cwd: Option<String>,
}

/// The `session` record of a transcript, if it has one.
pub async fn read_header(file_path: &Path) -> Option<Header> {
    let head = read_head_lines(file_path, HEAD_BYTES).await.ok()?;
    head.iter().filter_map(|line| try_parse(line)).find_map(|entry| {
        if entry.get("type").and_then(Value::as_str) != Some("session") {
            return None;
        }
        let field = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Header {
            agent_session_id: field("agentSessionId").filter(|id| valid_id(id)),
            cwd: field("cwd"),
        })
    })
}

/// The latest `agentSessionId` recorded for a session (preferring any newer
/// `session_switch` record appended after an account rotation over the initial
/// `session` header), alongside its original `cwd`.
pub async fn read_latest_header(file_path: &Path) -> Option<Header> {
    let mut header = read_header(file_path).await?;
    if let Ok(lines) = read_tail_lines(file_path, HEAD_BYTES as u64).await {
        for line in lines.iter().rev() {
            if !line.contains("\"session_switch\"") {
                continue;
            }
            if let Some(entry) = try_parse(line) {
                if entry.get("type").and_then(Value::as_str) == Some("session_switch") {
                    if let Some(next_id) = entry
                        .get("agentSessionId")
                        .and_then(Value::as_str)
                        .filter(|id| valid_id(id))
                    {
                        header.agent_session_id = Some(next_id.to_owned());
                        break;
                    }
                }
            }
        }
    }
    Some(header)
}

/// A record's own fields, one variant per record, as [`Record::stamped`]
/// writes them.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Record<'a> {
    /// `session`, the first line, which [`read_header`] reads back.
    Session {
        /// This server's session id.
        id: &'a str,
        /// The agent id (`"agy"` or configured ACP agent id).
        agent: &'a str,
        /// The native session id the agent returned.
        #[serde(rename = "agentSessionId")]
        agent_session_id: &'a str,
        /// Working directory.
        cwd: &'a str,
    },
    /// `session_switch`, written when a provider rotates an active session to a
    /// new account and opens a fresh native ACP session under the same Droppen
    /// session id.
    SessionSwitch {
        /// The new native session id returned by the rotated agent process.
        #[serde(rename = "agentSessionId")]
        agent_session_id: &'a str,
        /// The account id the rotated session now runs under, if any.
        #[serde(rename = "accountId", skip_serializing_if = "Option::is_none")]
        account_id: Option<&'a str>,
    },
    /// `user`, a message this server sent.
    User {
        /// Prompt text.
        text: &'a str,
        /// Attached image paths.
        images: &'a [String],
        /// Attached file paths.
        files: &'a [String],
    },
    /// `user`, as `session/load` replays it.
    ReplayedUser {
        /// Replayed prompt text.
        text: &'a str,
    },
    /// `delta`.
    Delta {
        /// `"text"` or `"thinking"`.
        kind: &'a str,
        /// Streamed delta chunk.
        text: &'a str,
    },
    /// `assistant`.
    Assistant {
        /// Completed assistant answer text.
        text: &'a str,
    },
    /// `thinking`.
    Thinking {
        /// Completed reasoning text.
        text: &'a str,
    },
    /// `tool_call`.
    ToolCall {
        /// Tool call id.
        id: &'a str,
        /// Display title.
        title: &'a str,
        /// Tool kind name.
        kind: &'a str,
        /// Structured JSON input, if any.
        input: Option<&'a Value>,
        /// Whether this refines an earlier tool call announcement.
        #[serde(skip_serializing_if = "is_false")]
        refine: bool,
    },
    /// `tool_result`.
    ToolResult {
        /// Tool call id.
        id: &'a str,
        /// `"completed"` or `"failed"`.
        status: &'a str,
        /// Tool output text.
        output: &'a str,
    },
    /// `compact`.
    Compact {},
    /// `usage`.
    Usage {
        /// Used context tokens.
        used: u64,
        /// Total context window size.
        size: u64,
    },
    /// `config`.
    Config {
        /// Active model id.
        model: Option<&'a str>,
        /// Active effort rung.
        effort: Option<&'a str>,
        /// Active permission mode id.
        #[serde(skip_serializing_if = "Option::is_none")]
        permission: Option<&'a str>,
    },
    /// `turn_end`.
    TurnEnd {
        /// ACP stop reason string.
        #[serde(rename = "stopReason")]
        stop_reason: &'a str,
    },
    /// `error`.
    Error {
        /// Error text shown to the user.
        message: &'a str,
    },
    /// `notice`.
    Notice {
        /// Informational notice shown to the user.
        message: &'a str,
    },
    /// `turbo`.
    Turbo {
        /// Whether Turbo was switched on or off.
        on: bool,
        /// The process flag toggled.
        flag: &'a str,
        /// The accompanying agent mode, when turning Turbo on.
        #[serde(skip_serializing_if = "Option::is_none")]
        mode: Option<&'a str>,
    },
    /// `mcp_notice`: the session runs without the extra MCP `servers`, for
    /// `reason`.
    McpNotice {
        /// Why the session runs without them.
        reason: McpNoticeReason,
        /// The ids of the servers it runs without.
        servers: &'a [String],
    },
}

impl Record<'_> {
    /// Its `type`.
    fn kind(&self) -> &'static str {
        match self {
            Record::Session { .. } => "session",
            Record::SessionSwitch { .. } => "session_switch",
            Record::User { .. } | Record::ReplayedUser { .. } => "user",
            Record::Delta { .. } => "delta",
            Record::Assistant { .. } => "assistant",
            Record::Thinking { .. } => "thinking",
            Record::ToolCall { .. } => "tool_call",
            Record::ToolResult { .. } => "tool_result",
            Record::Compact {} => "compact",
            Record::Usage { .. } => "usage",
            Record::Config { .. } => "config",
            Record::TurnEnd { .. } => "turn_end",
            Record::Error { .. } => "error",
            Record::Notice { .. } => "notice",
            Record::Turbo { .. } => "turbo",
            Record::McpNotice { .. } => "mcp_notice",
        }
    }

    /// The line it is written as: its fields, then `type`, then `timestamp`,
    /// stamped now.
    pub fn stamped(&self) -> Value {
        let Value::Object(mut line) = serde_json::to_value(self).expect("ACP transcript records encode") else {
            panic!("ACP transcript records are objects");
        };
        line.insert("type".into(), self.kind().into());
        line.insert("timestamp".into(), iso8601(std::time::SystemTime::now()).into());
        Value::Object(line)
    }
}

/// Turns ACP `session/update`s into transcript records.
#[derive(Debug, Default)]
pub struct Translator {
    run: Option<(&'static str, String)>,
    kinds: HashMap<String, &'static str>,
}

impl Translator {
    /// The records one update adds.
    pub fn update(&mut self, update: &SessionUpdate) -> Vec<Value> {
        let mut out = Vec::new();
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => self.stream("text", &content_text(&chunk.content), &mut out),
            SessionUpdate::AgentThoughtChunk(chunk) => self.stream("thinking", &content_text(&chunk.content), &mut out),
            SessionUpdate::ToolCall(call) => {
                out.extend(self.flush());
                if !is_compaction(call.meta.as_ref()) {
                    self.kinds.insert(call.tool_call_id.clone(), kind_name(call.kind));
                    out.push(
                        Record::ToolCall {
                            id: &call.tool_call_id,
                            title: &call.title,
                            kind: kind_name(call.kind),
                            input: call.raw_input.as_ref(),
                            refine: false,
                        }
                        .stamped(),
                    );
                }
            }
            SessionUpdate::ToolCallUpdate(update) => {
                let status = match update.status {
                    Some(ToolCallStatus::Completed) => "completed",
                    Some(ToolCallStatus::Failed) => "failed",
                    _ => {
                        if is_compaction(update.meta.as_ref()) {
                            return out;
                        }
                        let title = update.title.as_deref().filter(|title| !title.is_empty());
                        let input = update.raw_input.as_ref().filter(|input| !input.is_null());
                        if title.is_some() || input.is_some() {
                            out.push(
                                Record::ToolCall {
                                    id: &update.tool_call_id,
                                    title: title.unwrap_or_default(),
                                    kind: update
                                        .kind
                                        .map(kind_name)
                                        .or_else(|| self.kinds.get(&update.tool_call_id).copied())
                                        .unwrap_or("other"),
                                    input,
                                    refine: true,
                                }
                                .stamped(),
                            );
                        }
                        return out;
                    }
                };
                out.extend(self.flush());
                if is_compaction(update.meta.as_ref()) {
                    out.push(Record::Compact {}.stamped());
                    return out;
                }
                self.kinds.remove(&update.tool_call_id);
                let mut output = update.content.as_deref().map(tool_content_text).unwrap_or_default();
                if output.is_empty() {
                    output = match &update.raw_output {
                        Some(Value::String(text)) => text.clone(),
                        Some(Value::Null) | None => String::new(),
                        Some(other) => serde_json::to_string_pretty(other).unwrap_or_default(),
                    };
                }
                out.push(
                    Record::ToolResult {
                        id: &update.tool_call_id,
                        status,
                        output: &output,
                    }
                    .stamped(),
                );
            }
            SessionUpdate::UsageUpdate(usage) => out.push(
                Record::Usage {
                    used: usage.used,
                    size: usage.size,
                }
                .stamped(),
            ),
            _ => {}
        }
        out
    }

    /// The records an update replayed by `session/load` adds.
    pub fn replayed(&mut self, update: &SessionUpdate) -> Vec<Value> {
        if let SessionUpdate::UserMessageChunk(chunk) = update {
            let mut out = self.flush();
            match &chunk.content {
                ContentBlock::Image { uri: Some(uri) } => {
                    if let Some(path) = file_uri_to_path(uri) {
                        let images = [path];
                        out.push(
                            Record::User {
                                text: "",
                                images: &images,
                                files: &[],
                            }
                            .stamped(),
                        );
                        return out;
                    }
                }
                ContentBlock::ResourceLink { uri: Some(uri), .. } => {
                    if let Some(path) = file_uri_to_path(uri) {
                        if droppen_sessions::util::is_image_name(&path) {
                            let images = [path];
                            out.push(
                                Record::User {
                                    text: "",
                                    images: &images,
                                    files: &[],
                                }
                                .stamped(),
                            );
                        } else {
                            let files = [path];
                            out.push(
                                Record::User {
                                    text: "",
                                    images: &[],
                                    files: &files,
                                }
                                .stamped(),
                            );
                        }
                        return out;
                    }
                }
                ContentBlock::Resource { resource } => {
                    if let Some(path) = resource.uri.as_deref().and_then(file_uri_to_path) {
                        let files = [path];
                        out.push(
                            Record::User {
                                text: "",
                                images: &[],
                                files: &files,
                            }
                            .stamped(),
                        );
                        return out;
                    }
                }
                _ => {}
            }
            let text = content_text(&chunk.content);
            if !text.trim().is_empty() {
                out.push(Record::ReplayedUser { text: &text }.stamped());
            }
            return out;
        }
        self.update(update)
    }

    fn stream(&mut self, kind: &'static str, text: &str, out: &mut Vec<Value>) {
        if text.is_empty() {
            return;
        }
        if self.run.as_ref().is_some_and(|(running, _)| *running != kind) {
            out.extend(self.flush());
        }
        self.run.get_or_insert((kind, String::new())).1.push_str(text);
        out.push(Record::Delta { kind, text }.stamped());
    }

    /// The record that closes the run of deltas in progress, if there is one.
    pub fn flush(&mut self) -> Vec<Value> {
        match self.run.take() {
            Some((kind, text)) if !text.trim().is_empty() => {
                let text = text.as_str();
                let closing = if kind == "text" {
                    Record::Assistant { text }
                } else {
                    Record::Thinking { text }
                };
                vec![closing.stamped()]
            }
            _ => Vec::new(),
        }
    }
}

fn is_compaction(meta: Option<&serde_json::Map<String, Value>>) -> bool {
    meta.and_then(|meta| meta.get("contextCompaction")) == Some(&Value::Bool(true))
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn file_uri_to_path(uri: &str) -> Option<String> {
    let raw = uri.strip_prefix("file://")?;
    if !raw.starts_with('/') {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            if let Ok(decoded) = u8::from_str_radix(hex, 16) {
                out.push(decoded);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn content_text(content: &ContentBlock) -> String {
    match content {
        ContentBlock::Text { text } => text.clone(),
        ContentBlock::ResourceLink { name, .. } => format!("[{name}]"),
        ContentBlock::Image { .. } => "[image]".to_string(),
        ContentBlock::Resource { resource } => resource
            .uri
            .as_deref()
            .and_then(file_uri_to_path)
            .and_then(|p| Path::new(&p).file_name().map(|n| format!("[{}]", n.to_string_lossy())))
            .unwrap_or_default(),
        ContentBlock::Other => String::new(),
    }
}

fn tool_content_text(content: &[ToolCallContent]) -> String {
    let parts: Vec<String> = content
        .iter()
        .filter_map(|part| match part {
            ToolCallContent::Content { content } => Some(content_text(content)),
            ToolCallContent::Diff { path } => Some(format!("edited {}", path.display())),
            ToolCallContent::Other => None,
        })
        .filter(|text| !text.is_empty())
        .collect();
    parts.join("\n")
}

fn kind_name(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Edit => "edit",
        ToolKind::Delete => "delete",
        ToolKind::Move => "move",
        ToolKind::Search => "search",
        ToolKind::Execute => "execute",
        ToolKind::Think => "think",
        ToolKind::Fetch => "fetch",
        ToolKind::Other => "other",
    }
}

/// Human-readable display name for an ACP tool kind.
pub fn tool_name(kind: &str) -> &'static str {
    match kind {
        "execute" => "shell",
        "read" => "read",
        "edit" => "edit",
        "delete" => "delete",
        "move" => "move",
        "search" => "search",
        "fetch" => "fetch",
        "think" => "think",
        _ => "tool",
    }
}

struct AcpToolDisplay {
    text: Option<String>,
    meta: Option<String>,
    detail: Option<String>,
    from_input: bool,
}

fn acp_tool_fields(name: &str, title: &str, input: Option<&Value>) -> AcpToolDisplay {
    let obj = input.and_then(Value::as_object);
    let non_empty = |key: &str| {
        obj.and_then(|map| map.get(key))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    };
    let tool_summary = non_empty("toolSummary");

    if name == "edit" {
        if let (Some(path), Some(target), Some(replacement)) = (
            non_empty("Path"),
            obj.and_then(|map| map.get("Target")).and_then(Value::as_str),
            obj.and_then(|map| map.get("Replacement")).and_then(Value::as_str),
        ) {
            if !target.is_empty() || !replacement.is_empty() {
                let text = Some(first_line_of(path, LINE));
                let meta = tool_summary
                    .filter(|summary| *summary != path)
                    .map(|summary| first_line_of(summary, LINE));
                let detail = Some(diff_of(target, replacement));
                return AcpToolDisplay {
                    text,
                    meta,
                    detail,
                    from_input: true,
                };
            }
        }
    }

    let (text, from_input) = if let Some(summary) = tool_summary {
        (Some(first_line_of(summary, LINE)), true)
    } else if !title.trim().is_empty() {
        (Some(first_line_of(title, LINE)), false)
    } else {
        (None, false)
    };

    let detail = input
        .map(|input| match input {
            Value::String(text) => text.clone(),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        })
        .filter(|detail| !detail.is_empty());

    AcpToolDisplay {
        text,
        meta: None,
        detail,
        from_input,
    }
}

/// Stateful incremental parser for ACP JSONL transcripts, shared by both
/// whole-file parsing ([`parse_lines`]) and resumable parsing ([`AcpResumable`]).
#[derive(Default)]
struct AcpParser {
    run: Option<(String, String, Option<String>)>,
    /// Whether an in-progress `run` has been materialized as a provisional tail
    /// item at the end of the [`ItemLog`] at EOF. Popped before resuming so
    /// subsequent deltas or closing records continue the exact same run.
    run_item_pushed: bool,
    tools: HashMap<String, String>,
    drawn: HashMap<String, usize>,
    structured_headlines: HashSet<usize>,
}

impl AcpParser {
    fn close_run(&mut self, items: &mut ItemLog) {
        if let Some((kind, text, at)) = self.run.take() {
            items.push(agent_item(&kind, &text, at.as_deref()));
        }
    }

    fn prepare_resume(&mut self, items: &mut ItemLog) {
        if self.run_item_pushed {
            let _ = items.pop();
            self.run_item_pushed = false;
        }
    }

    fn materialize_open_run(&mut self, items: &mut ItemLog) {
        if let Some((kind, text, at)) = &self.run {
            items.push(agent_item(kind, text, at.as_deref()));
            self.run_item_pushed = true;
        }
    }

    fn feed_line(&mut self, items: &mut ItemLog, line: &str) {
        let Some(entry) = try_parse(line) else { return };
        let at = entry.get("timestamp").and_then(Value::as_str);
        let field = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
        match field("type") {
            "delta" => {
                let kind = if field("kind") == "thinking" { "thinking" } else { "text" };
                if self.run.as_ref().is_some_and(|(running, _, _)| running != kind) {
                    self.close_run(items);
                }
                self.run
                    .get_or_insert_with(|| (kind.to_string(), String::new(), at.map(str::to_owned)))
                    .1
                    .push_str(field("text"));
            }
            kind @ ("assistant" | "thinking") => {
                let kind = if kind == "assistant" { "text" } else { "thinking" };
                let started = match self.run.take() {
                    Some((running, _, started)) if running == kind => started,
                    other => {
                        self.run = other;
                        self.close_run(items);
                        None
                    }
                };
                items.push(agent_item(kind, field("text"), started.as_deref().or(at)));
            }
            "session" | "session_switch" | "usage" | "config" => {}
            other => {
                self.close_run(items);
                match other {
                    "user" => items.push(user_item(&entry, at)),
                    "tool_call" => {
                        let id = field("id").to_string();
                        let name = tool_name(field("kind"));
                        let input = entry.get("input").filter(|input| !input.is_null());
                        let title = field("title");
                        let refine = entry.get("refine").and_then(Value::as_bool).unwrap_or(false);
                        if let Some(&index) = self.drawn.get(&id).filter(|_| refine && !id.is_empty()) {
                            if let Some(item) = items.get_mut(index) {
                                let effective_name = if name != "tool" {
                                    name
                                } else {
                                    item.tool_name.0.as_deref().unwrap_or("tool")
                                };
                                let display = acp_tool_fields(effective_name, title, input);
                                if let Some(text) = display.text {
                                    if display.from_input || !self.structured_headlines.contains(&index) {
                                        item.text = text;
                                    }
                                }
                                if display.from_input {
                                    self.structured_headlines.insert(index);
                                }
                                if let Some(meta) = display.meta {
                                    item.meta = Nullable(Some(meta));
                                }
                                if let Some(detail) = display.detail {
                                    item.detail = Nullable(Some(detail));
                                }
                                if name != "tool" {
                                    item.tool_name = Nullable(Some(name.to_string()));
                                    self.tools.insert(id, name.to_string());
                                }
                            }
                            return;
                        }
                        let display = acp_tool_fields(name, title, input);
                        self.tools.insert(id.clone(), name.to_string());
                        let mut item = make_tool_item(
                            Role::Assistant,
                            ItemKind::ToolUse,
                            ToolDisplay {
                                tool_name: Some(name.to_string()),
                                text: display.text.unwrap_or_else(|| name.to_string()),
                                meta: display.meta,
                                detail: display.detail,
                                ..ToolDisplay::default()
                            },
                            at,
                        );
                        item.tool_use_id = Some(id.clone()).filter(|id| !id.is_empty());
                        let index = items.len();
                        if display.from_input {
                            self.structured_headlines.insert(index);
                        }
                        self.drawn.insert(id, index);
                        items.push(item);
                    }
                    "tool_result" => {
                        let id = field("id").to_string();
                        let output = field("output").replace("\r\n", "\n");
                        let output = output.trim();
                        let headline = first_line_of(output, LINE);
                        let mut item = make_tool_item(
                            Role::User,
                            ItemKind::ToolResult,
                            ToolDisplay {
                                tool_name: self.tools.get(&id).cloned(),
                                text: if headline.is_empty() { "no output".to_string() } else { headline },
                                detail: (!output.is_empty()).then(|| output.to_string()),
                                is_error: field("status") == "failed",
                                ..ToolDisplay::default()
                            },
                            at,
                        );
                        item.result_of = Some(id).filter(|id| !id.is_empty());
                        items.push(item);
                    }
                    "compact" => items.push(make_item(Role::System, ItemKind::Compact, "Context compacted", at)),
                    "turn_end" => match field("stopReason") {
                        "cancelled" => items.push(make_item(Role::System, ItemKind::Text, "Interrupted", at)),
                        "max_tokens" => items.push(make_item(
                            Role::System,
                            ItemKind::Text,
                            "Stopped: the model's output limit was reached",
                            at,
                        )),
                        "max_turn_requests" => items.push(make_item(
                            Role::System,
                            ItemKind::Text,
                            "Stopped: too many model requests in one turn",
                            at,
                        )),
                        "refusal" => items.push(make_item(Role::System, ItemKind::Text, "The agent refused to continue", at)),
                        _ => {}
                    },
                    "error" => {
                        let mut item = make_item(Role::System, ItemKind::Text, field("message"), at);
                        item.is_error = true;
                        items.push(item);
                    }
                    "notice" => {
                        let text = field("message");
                        if !text.is_empty() {
                            items.push(make_item(Role::System, ItemKind::Text, text, at));
                        }
                    }
                    "turbo" => {
                        let on = entry.get("on").and_then(Value::as_bool).unwrap_or(false);
                        let flag = field("flag");
                        let mode = Some(field("mode")).filter(|mode| !mode.is_empty());
                        let text = match (on, mode) {
                            (true, Some(mode)) => format!("Turbo on: this session's agent runs with {flag} + mode {mode}"),
                            (true, None) => format!("Turbo on: this session's agent runs with {flag}"),
                            (false, _) => format!("Turbo off: this session's agent runs without {flag}"),
                        };
                        let mut item = make_item(Role::System, ItemKind::Text, &text, at);
                        item.turbo = Some(TurboChange {
                            on,
                            flag: flag.to_string(),
                            mode: mode.map(str::to_owned),
                        });
                        items.push(item);
                    }
                    "mcp_notice" => {
                        let notice = serde_json::from_value::<McpNotice>(Value::Object(entry.clone())).ok().filter(|notice| !notice.servers.is_empty());
                        if let Some(notice) = notice {
                            let mut item = make_item(Role::System, ItemKind::Text, &notice.english(), at);
                            item.mcp_notice = Some(notice);
                            items.push(item);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Resumable incremental reader for ACP/AGY transcripts.
pub struct AcpResumable;

impl Resumable for AcpResumable {
    fn read<'a>(&'a self, _paths: &'a Paths, _file_path: &'a Path, mut lines: ResumableLines) -> BoxFuture<'a, std::io::Result<Resumed>> {
        Box::pin(async move {
            let mut parser = AcpParser::default();
            let mut log = ItemLog::new();
            while let Some(line) = lines.next_line().await? {
                parser.feed_line(&mut log, &line);
            }
            parser.materialize_open_run(&mut log);
            let point = lines.point();
            let (items, changed_from) = log.into_parts();
            Ok(Resumed {
                items,
                changed_from,
                point,
                state: Box::new(parser),
            })
        })
    }

    fn resume<'a>(
        &'a self,
        _paths: &'a Paths,
        _file_path: &'a Path,
        mut lines: ResumableLines,
        items: Vec<Arc<TranscriptItem>>,
        state: Box<dyn Any + Send>,
    ) -> BoxFuture<'a, std::io::Result<Option<Resumed>>> {
        Box::pin(async move {
            let Ok(mut parser) = state.downcast::<AcpParser>() else {
                return Ok(None);
            };
            let mut log = ItemLog::resume(items);
            parser.prepare_resume(&mut log);
            while let Some(line) = lines.next_line().await? {
                parser.feed_line(&mut log, &line);
            }
            parser.materialize_open_run(&mut log);
            let point = lines.point();
            let (items, changed_from) = log.into_parts();
            Ok(Some(Resumed {
                items,
                changed_from,
                point,
                state: parser,
            }))
        })
    }
}

/// Read a transcript into the items the session view draws.
pub async fn parse_transcript(file_path: &Path) -> std::io::Result<Vec<TranscriptItem>> {
    let text = tokio::fs::read(file_path).await?;
    Ok(parse_lines(String::from_utf8_lossy(&text).lines()))
}

/// [`parse_transcript`] over lines already read.
pub fn parse_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<TranscriptItem> {
    let mut parser = AcpParser::default();
    let mut log = ItemLog::new();
    for line in lines {
        parser.feed_line(&mut log, line);
    }
    parser.materialize_open_run(&mut log);
    let (items, _) = log.into_parts();
    items.into_iter().map(Arc::unwrap_or_clone).collect()
}

fn agent_item(kind: &str, text: &str, at: Option<&str>) -> TranscriptItem {
    make_item(
        Role::Assistant,
        if kind == "thinking" { ItemKind::Thinking } else { ItemKind::Text },
        text,
        at,
    )
}

fn user_item(entry: &Map<String, Value>, at: Option<&str>) -> TranscriptItem {
    let mut item = make_item(
        Role::User,
        ItemKind::Text,
        entry.get("text").and_then(Value::as_str).unwrap_or_default(),
        at,
    );
    let paths = |key: &str| -> Vec<String> {
        entry
            .get(key)
            .and_then(Value::as_array)
            .map(|paths| paths.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    };
    let images = paths("images");
    let files: Vec<FileRef> = paths("files")
        .into_iter()
        .map(|path| FileRef {
            name: Path::new(&path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.clone()),
            path,
        })
        .collect();
    item.images = (!images.is_empty()).then_some(images);
    item.files = (!files.is_empty()).then_some(files);
    item
}

/// The texts in one transcript line that are the agent speaking to the user.
pub fn spoken_texts(entry: &Map<String, Value>) -> Vec<String> {
    if entry.get("type").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    entry
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| vec![text.to_string()])
        .unwrap_or_default()
}

const CHOICES_MAX: usize = 256;
const CHOICE_OVERLAP: u64 = 4 * 1024;
const CHOICE_SCAN_BUDGET: u64 = 256 * 1024 * 1024;

static CHOICES: std::sync::LazyLock<droppen_sessions::util::BoundedMap<PathBuf, (u64, Option<droppen_sessions::CliChoice>)>> =
    std::sync::LazyLock::new(|| droppen_sessions::util::BoundedMap::new(CHOICES_MAX));

/// The model, effort and permission mode the session last ran on: its newest `config` record.
pub async fn read_cli_choice(file_path: &Path) -> Option<droppen_sessions::CliChoice> {
    let len = tokio::fs::metadata(file_path).await.ok()?.len();
    cli_choice_through(file_path, len).await
}

/// Read the newest `config` record up to byte offset `len` in `file_path`.
pub async fn cli_choice_through(file_path: &Path, len: u64) -> Option<droppen_sessions::CliChoice> {
    let known = CHOICES.get(file_path).filter(|(read, _)| *read <= len);
    if let Some((read, choice)) = &known {
        if *read == len {
            return choice.clone();
        }
    }
    let budget = known.as_ref().map_or(CHOICE_SCAN_BUDGET, |(read, _)| len - read + CHOICE_OVERLAP);
    let mut lines = droppen_sessions::util::BackwardLines::open_until(file_path, len, budget).await.ok()?;
    let mut newest = None;
    while let Ok(Some(line)) = lines.next_line().await {
        if !line.contains("\"config\"") {
            continue;
        }
        if let Some(choice) = try_parse(&line).as_ref().and_then(config_choice) {
            newest = Some(choice);
            break;
        }
    }
    let choice = newest.or_else(|| known.and_then(|(_, choice)| choice));
    CHOICES.insert(file_path.to_path_buf(), (len, choice.clone()));
    choice
}

fn config_choice(entry: &Map<String, Value>) -> Option<droppen_sessions::CliChoice> {
    if entry.get("type").and_then(Value::as_str) != Some("config") {
        return None;
    }
    let field = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(droppen_sessions::CliChoice {
        model: Nullable(field("model")),
        effort: Nullable(field("effort")),
        permission: Nullable(field("permission")),
        at: Nullable(field("timestamp")),
    })
}

/// Whether a transcript records any conversation at all.
pub async fn has_conversation(file_path: &Path) -> bool {
    let Ok(lines) = read_tail_lines(file_path, HEAD_BYTES as u64).await else {
        return false;
    };
    lines
        .iter()
        .filter_map(|line| try_parse(line))
        .any(|entry| !matches!(entry.get("type").and_then(Value::as_str), Some("session" | "session_switch")))
}

#[derive(Clone)]
struct SummaryHead {
    cwd: Option<String>,
    created_at: Option<String>,
    first_message: Option<String>,
}

/// Bounded `(mtime, size)` cache for parsed ACP transcript summary head fields.
static SUMMARY_HEAD_CACHE: LazyLock<FileCache<SummaryHead>> = LazyLock::new(|| FileCache::new(512));

/// Bounded `(mtime, size)` cache for [`read_acp_context`] (caching `None` too).
static ACP_CONTEXT_CACHE: LazyLock<FileCache<Option<ContextUsage>>> = LazyLock::new(|| FileCache::new(512));

/// Build the [`SessionSummary`] row for an ACP-format transcript file.
pub async fn summary_of_file(
    paths: &Paths,
    source: Source,
    acp_agent: Option<&str>,
    account_id: Option<String>,
    file_path: &Path,
    id: &str,
    titles: &HashMap<String, String>,
) -> Option<SessionSummary> {
    let metadata = tokio::fs::metadata(file_path).await.ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mtime = mtime_ms(&metadata);
    let size = metadata.len();
    let modified = metadata.modified().map(iso8601).unwrap_or_default();
    let parsed = if let Some(cached) = SUMMARY_HEAD_CACHE.get(file_path, mtime, size) {
        cached
    } else {
        let head = read_head_lines(file_path, HEAD_BYTES).await.unwrap_or_default();
        let mut cwd = None;
        let mut created_at = None;
        let mut first_message = None;
        for entry in head.iter().filter_map(|line| try_parse(line)) {
            let field = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
            created_at = created_at.or_else(|| field("timestamp"));
            match entry.get("type").and_then(Value::as_str) {
                Some("session") => cwd = cwd.or_else(|| field("cwd")),
                Some("user") => first_message = first_message.or_else(|| field("text").filter(|text| !text.trim().is_empty())),
                _ => {}
            }
            if cwd.is_some() && first_message.is_some() {
                break;
            }
        }
        let parsed = SummaryHead {
            cwd,
            created_at,
            first_message,
        };
        SUMMARY_HEAD_CACHE.put(file_path, mtime, size, parsed.clone());
        parsed
    };
    let title = titles
        .get(id)
        .cloned()
        .or(parsed.first_message)
        .unwrap_or_else(|| "(untitled)".to_string());
    Some(SessionSummary {
        pinned: false,
        id: id.to_string(),
        source,
        scope: SessionScope::Owned,
        server: ServerId::local(paths).to_string(),
        title: title_line(&title),
        cwd: Nullable(parsed.cwd),
        repo_key: Nullable(None),
        git_branch: Nullable(None),
        updated_at: modified.clone(),
        created_at: parsed.created_at.unwrap_or(modified),
        size_bytes: size,
        file_path: file_path.to_string_lossy().into_owned(),
        status: SessionStatus::Idle,
        activity: SessionActivity::Idle,
        resident: Nullable(None),
        claude_root: None,
        acp_agent: acp_agent.map(str::to_owned),
        agent_name: None,
        account_id,
        attention_at: Nullable(None),
        unread: false,
        unread_count: 0,
        asking: false,
        children: Vec::new(),
        parent_id: Nullable(None),
    })
}

/// An ACP agent's occupancy: the newest `usage` record.
pub async fn read_acp_context(file_path: &Path) -> Option<ContextUsage> {
    let meta = tokio::fs::metadata(file_path).await.ok()?;
    let (mtime, size) = (mtime_ms(&meta), meta.len());
    if let Some(cached) = ACP_CONTEXT_CACHE.get(file_path, mtime, size) {
        return cached;
    }
    let lines = read_tail_lines(file_path, droppen_sessions::context::TAIL_BYTES).await.ok()?;
    let found = lines.iter().rev().filter_map(|line| try_parse(line)).find_map(|entry| {
        if entry.get("type").and_then(Value::as_str) != Some("usage") {
            return None;
        }
        Some(ContextUsage {
            tokens: entry.get("used").and_then(Value::as_u64)?,
            window: entry.get("size").and_then(Value::as_u64).filter(|size| *size > 0),
            model: None,
        })
    });
    ACP_CONTEXT_CACHE.put(file_path, mtime, size, found.clone());
    found
}

/// Extract a compact recent-conversation recap from an ACP transcript for
/// handing off a rotated session to a fresh native ACP session on another account.
pub async fn recent_handoff_context(file_path: &Path, max_chars: usize) -> Option<String> {
    let items = parse_transcript(file_path).await.ok()?;
    let mut turns: Vec<String> = Vec::new();
    for item in items.iter().rev() {
        let prefix = match (item.role, item.kind) {
            (Role::User, ItemKind::Text) => "User",
            (Role::Assistant, ItemKind::Text) => "Assistant",
            _ => continue,
        };
        let text = item.text.trim();
        if text.is_empty() {
            continue;
        }
        turns.push(format!("{prefix}: {text}"));
        let total: usize = turns.iter().map(|s| s.len() + 2).sum();
        if total >= max_chars || turns.len() >= 12 {
            break;
        }
    }
    if turns.is_empty() {
        return None;
    }
    turns.reverse();
    let mut joined = turns.join("\n\n");
    if joined.len() > max_chars {
        let mut cut = joined.len() - max_chars;
        while cut < joined.len() && !joined.is_char_boundary(cut) {
            cut += 1;
        }
        joined = format!("…{}", &joined[cut..]);
    }
    Some(joined)
}

/// Delete archived `.jsonl` transcripts inside `dir` whose file mtime is at or
/// before `cutoff_ms`, skipping any session id for which `skip(id)` is true,
/// and accumulating removed files into `purged`.
pub async fn purge_archived_dir(
    dir: &Path,
    cutoff_ms: i64,
    skip: &(dyn Fn(&str) -> bool + Sync),
    purged: &mut Purged,
) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()).map(str::to_owned) else {
            continue;
        };
        let Ok(metadata) = entry.metadata().await else { continue };
        if !metadata.is_file() || mtime_ms(&metadata) as i64 > cutoff_ms || skip(&id) {
            continue;
        }
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(session = %id, %error, "cannot delete archived ACP transcript");
                continue;
            }
        }
        purged.add(&id, metadata.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resumable_parse_matches_whole_parse_across_deltas_and_refines() {
        let dir = std::env::temp_dir().join(format!("droppen-acp-resume-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tempdir");
        let path = dir.join("sess.jsonl");
        let paths = Paths::new(dir.clone());

        let chunks = [
            "{\"type\":\"session\",\"id\":\"s1\",\"agent\":\"agy\",\"agentSessionId\":\"a1\",\"cwd\":\"/tmp\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n\
             {\"type\":\"user\",\"text\":\"hi\",\"images\":[],\"files\":[],\"timestamp\":\"2026-01-01T00:00:01Z\"}\n\
             {\"type\":\"delta\",\"kind\":\"text\",\"text\":\"Hel\",\"timestamp\":\"2026-01-01T00:00:02Z\"}\n",
            "{\"type\":\"delta\",\"kind\":\"text\",\"text\":\"lo!\",\"timestamp\":\"2026-01-01T00:00:03Z\"}\n",
            "{\"type\":\"assistant\",\"text\":\"Hello!\",\"timestamp\":\"2026-01-01T00:00:04Z\"}\n\
             {\"type\":\"tool_call\",\"id\":\"c1\",\"title\":\"Read\",\"kind\":\"read\",\"timestamp\":\"2026-01-01T00:00:05Z\"}\n",
            "{\"type\":\"tool_call\",\"id\":\"c1\",\"title\":\"Read main.rs\",\"kind\":\"read\",\"input\":{\"toolSummary\":\"Read main.rs\"},\"refine\":true,\"timestamp\":\"2026-01-01T00:00:06Z\"}\n\
             {\"type\":\"tool_result\",\"id\":\"c1\",\"status\":\"completed\",\"output\":\"fn main() {}\",\"timestamp\":\"2026-01-01T00:00:07Z\"}\n\
             {\"type\":\"turn_end\",\"stopReason\":\"end_turn\",\"timestamp\":\"2026-01-01T00:00:08Z\"}\n",
        ];

        let mut content = String::new();
        let mut prev: Option<Resumed> = None;
        for chunk in chunks {
            content.push_str(chunk);
            tokio::fs::write(&path, &content).await.expect("write");

            let resumed = match prev.take() {
                None => {
                    let lines = ResumableLines::open(&path).await.expect("open");
                    AcpResumable.read(&paths, &path, lines).await.expect("read")
                }
                Some(last) => {
                    let lines = ResumableLines::reopen(&path, &last.point, droppen_sessions::resume::READ_ON_MAX)
                        .await
                        .expect("reopen io")
                        .expect("reopen match");
                    AcpResumable
                        .resume(&paths, &path, lines, last.items, last.state)
                        .await
                        .expect("resume io")
                        .expect("resume some")
                }
            };
            let whole = parse_transcript(&path).await.expect("whole parse");
            let resumed_items: Vec<TranscriptItem> = resumed.items.iter().map(|i| (**i).clone()).collect();
            assert_eq!(
                serde_json::to_value(&resumed_items).unwrap(),
                serde_json::to_value(&whole).unwrap()
            );
            prev = Some(resumed);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn valid_id_rejects_traversal_and_accepts_uuids() {
        assert!(valid_id("11111111-2222-3333-4444-555555555555"));
        assert!(!valid_id(""));
        assert!(!valid_id("../etc/passwd"));
        assert!(!valid_id("has/slash"));
        assert!(!valid_id("has space"));
    }

    #[tokio::test]
    async fn latest_header_tracks_session_switch_and_reads_choice_and_context() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sess.jsonl");
        let content = "\
{\"type\":\"session\",\"id\":\"s1\",\"agent\":\"agy\",\"agentSessionId\":\"a1\",\"cwd\":\"/work\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n\
not valid json line that must be skipped\n\
{\"type\":\"config\",\"model\":\"gemini-2.5-pro\",\"effort\":\"high\",\"permission\":\"auto\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n\
{\"type\":\"usage\",\"used\":12000,\"size\":200000,\"timestamp\":\"2026-01-01T00:00:01Z\"}\n\
{\"type\":\"session_switch\",\"agentSessionId\":\"a2\",\"timestamp\":\"2026-01-01T00:00:02Z\"}\n\
{\"type\":\"config\",\"model\":\"claude-sonnet-4-6\",\"effort\":\"medium\",\"permission\":\"plan\",\"timestamp\":\"2026-01-01T00:00:02Z\"}\n";
        tokio::fs::write(&path, content).await.expect("write");

        let header = read_latest_header(&path).await.expect("header");
        assert_eq!(header.agent_session_id.as_deref(), Some("a2"));
        assert_eq!(header.cwd.as_deref(), Some("/work"));

        let choice = read_cli_choice(&path).await.expect("cli choice");
        assert_eq!(choice.model.0.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(choice.effort.0.as_deref(), Some("medium"));
        assert_eq!(choice.permission.0.as_deref(), Some("plan"));

        let ctx = read_acp_context(&path).await.expect("context usage");
        assert_eq!(ctx.tokens, 12000);
        assert_eq!(ctx.window, Some(200000));
    }
}
