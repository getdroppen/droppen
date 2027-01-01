//! ACP `session/update` translation and JSONL [`Record`] encoding.

use std::collections::HashMap;
use std::path::Path;

use droppen_base::time::iso8601;
use droppen_sessions::util::McpNotice;
use serde::Serialize;
use serde_json::Value;

use crate::protocol::{ContentBlock, SessionUpdate, ToolCallContent, ToolCallStatus, ToolKind};

/// A record's own fields, one variant per record, as [`Record::stamped`]
/// writes them.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Record<'a> {
    /// `session`, the first line, which [`super::read_header`] reads back.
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
    /// `mcp_notice`: extra MCP servers the session runs without, and why.
    McpNotice(&'a McpNotice),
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
            Record::McpNotice(_) => "mcp_notice",
        }
    }

    /// The line it is written as: its fields, then `type`, then `timestamp`,
    /// stamped now.
    pub fn stamped(&self) -> Value {
        self.stamped_at(Some(&iso8601(std::time::SystemTime::now())))
    }

    /// The line it is written as: its fields, then `type`, and `timestamp`
    /// set to `at` when present and non-empty (omitted otherwise).
    pub fn stamped_at(&self, at: Option<&str>) -> Value {
        let Value::Object(mut line) = serde_json::to_value(self).expect("ACP transcript records encode") else {
            panic!("ACP transcript records are objects");
        };
        line.insert("type".into(), self.kind().into());
        if let Some(ts) = at.filter(|ts| !ts.is_empty()) {
            line.insert("timestamp".into(), ts.into());
        }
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
