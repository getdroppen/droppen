//! Sessions driven over ACP: the transcript this server keeps for them, and
//! their discovery.
//!
//! An agent driven over the Agent Client Protocol ([`crate`])
//! streams a turn as `session/update` notifications and keeps nothing a client
//! can read back later except by `session/load`, which means starting the
//! agent. Its own history is its format, not this server's
//! contract. So the session view reads a transcript *this server* writes, one
//! per session, under [`AcpTranscripts::dir`]`/<agent id>/<session id>.jsonl`:
//! every update the driver hears is translated by [`Translator`] into the
//! small, stable record set below and appended. The feed watches that file the
//! way it watches a claude or codex transcript, which is what makes streamed
//! output show up as it arrives.
//!
//! The session id is this server's own, a UUID minted when the session is
//! created, not the agent's: an agent chooses its ids, and two agents are free
//! to choose the same one, while every route, feed and store here keys a
//! session by `(source, id)`. The agent's id is kept in the header and is what
//! the driver speaks to the agent with. The directory says which agent the
//! session runs on, and is the only agent it is ever reopened with.
//!
//! The records, one JSON object per line, each with a `timestamp`:
//!
//! * `session` — the first line: `id` (this server's), `agent` (the agent's id,
//!   [`crate::agents`]), `agentSessionId` (the id the agent gave it) and
//!   `cwd`.
//! * `user` — a message this server sent: `text`, and `images` / `files` paths.
//! * `delta` — a streamed piece of the agent's answer (`kind` `text`) or of its
//!   reasoning (`kind` `thinking`).
//! * `assistant` / `thinking` — the whole of a run of deltas, written as soon
//!   as the run ends. It supersedes the deltas before it, so a finished
//!   transcript reads as messages and only a turn still streaming reads as
//!   deltas. It is also the one line [`droppen_sessions::attention`] counts as the agent
//!   speaking, once per message rather than once per token.
//! * `tool_call` — `id`, `title`, `kind` and `input`; one that also carries
//!   `refine` fills in the call of its `id` rather than announcing a new one,
//!   which is how an agent's later title and input for a call are written;
//!   `tool_result` — `id`, `status` and `output`.
//! * `compact` — the agent handed its context off to a fresh one.
//! * `usage` — the context window reading: `used` of `size` tokens.
//! * `config` — the `model` and `effort` the session runs on from here, written
//!   when they change.
//! * `turn_end` — `stopReason`, as ACP spells it; `error` — `message`.
//! * `turbo` — the session's agent process went into Turbo (`on`: it runs
//!   with the agent's skip-all-permissions `flag`, and the agent is set to
//!   `mode`) or out of it ([`crate::turbo`]).
//!
//! Every session in an agent's directory was started by this server instance,
//! so every one is owned: there is no external ACP session to browse yet.
//! Listing an agent's own sessions (`session/list`) is left for when it can be
//! asked without starting a process per listing. A session whose agent was
//! removed stays listed under the id it recorded ([`crate::agents`] says what
//! that means for sending to it).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::{Map, Value};

use droppen_sessions::context::ContextUsage;
use droppen_sessions::tool_display::diff_of;
use droppen_sessions::util::{
    first_line_of, McpNotice, McpNoticeReason, TurboChange, make_item, make_tool_item, read_head_lines, read_tail_lines, title_line, try_parse, FileRef, ItemKind, Role, ToolDisplay,
    TranscriptItem,
};
use droppen_sessions::{Purged, SessionActivity, SessionScope, SessionStatus, SessionSummary, Source};
use crate::protocol::{ContentBlock, SessionUpdate, ToolCallContent, ToolCallStatus, ToolKind};
use droppen_instance::identity::ServerId;
use droppen_http::openapi_ext::Nullable;
use droppen_instance::paths::Paths;
use droppen_base::time::{iso8601, mtime_ms};

/// The transcripts this instance keeps for ACP sessions:
/// `<instance dir>/acp-sessions/`, one directory per agent.
///
/// Its own type rather than a method of [`Paths`], so that where they live is
/// this module's to say.
#[derive(Debug, Clone)]
pub struct AcpTranscripts(PathBuf);

impl AcpTranscripts {
    /// The ACP transcripts of the instance `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self(paths.instance_dir().join("acp-sessions"))
    }

    /// The directory, one subdirectory per agent.
    pub fn dir(&self) -> PathBuf {
        self.0.clone()
    }
}

/// How much of a transcript's start is read for its working directory and title.
const HEAD_BYTES: usize = 64 * 1024;
/// How long a tool's one-line summary may be.
const LINE: usize = 180;

/// The longest agent id.
pub const MAX_AGENT_ID: usize = 64;

/// Whether `id` can name an agent: ASCII lowercase letters, digits and `-`,
/// starting with a letter or digit. It is a directory name and a key, so
/// nothing else is let near either.
pub fn valid_agent_id(id: &str) -> bool {
    id.len() <= MAX_AGENT_ID
        && id.bytes().next().is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether `id` can name a session: only the ids that cannot leave the
/// directory are let near a path. This server mints UUIDs; the agent's own
/// ids are held to the same rule, so nothing odd reaches a header either.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl AcpTranscripts {
    /// The directory one agent's transcripts are kept in, or `None` for an id
    /// that cannot name one ([`valid_agent_id`]).
    pub fn agent_dir(&self, agent: &str) -> Option<PathBuf> {
        valid_agent_id(agent).then(|| self.dir().join(agent))
    }

    /// Where the transcript of session `id` is, and which agent's directory it
    /// is in; `None` when there is no such session.
    pub async fn locate(&self, id: &str) -> Option<(String, PathBuf)> {
        if !valid_id(id) {
            return None;
        }
        for agent in self.agent_dirs().await {
            let file = self.dir().join(&agent).join(format!("{id}.jsonl"));
            if tokio::fs::metadata(&file).await.is_ok_and(|metadata| metadata.is_file()) {
                return Some((agent, file));
            }
        }
        None
    }

    /// Where an archived transcript of session `id` lives, and which agent's
    /// directory it belongs to; `None` when no archived transcript exists.
    pub async fn locate_archived(&self, id: &str) -> Option<(String, PathBuf)> {
        if !valid_id(id) {
            return None;
        }
        for agent in self.agent_dirs().await {
            let file = self.dir().join(&agent).join("archived").join(format!("{id}.jsonl"));
            if tokio::fs::metadata(&file).await.is_ok_and(|metadata| metadata.is_file()) {
                return Some((agent, file));
            }
        }
        None
    }

    /// Three-state disk presence probe across active and archived ACP
    /// transcripts for session `id`.
    ///
    /// Distinguishes confirmed absence ([`droppen_sessions::DiskPresence::Missing`])
    /// from filesystem errors ([`droppen_sessions::DiskPresence::Error`]) so
    /// boot-time orphan pruning never drops metadata on a read error.
    pub async fn disk_presence(&self, id: &str) -> droppen_sessions::DiskPresence {
        if !valid_id(id) {
            return droppen_sessions::DiskPresence::Missing;
        }
        let root = self.dir();
        let mut entries = match tokio::fs::read_dir(&root).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return droppen_sessions::DiskPresence::Missing;
            }
            Err(error) => {
                tracing::warn!(
                    path = %root.display(),
                    session = %id,
                    %error,
                    "failed to read ACP transcripts directory; treating transcript as present"
                );
                return droppen_sessions::DiskPresence::Error;
            }
        };
        let mut had_error = false;
        loop {
            match entries.next_entry().await {
                Ok(Some(entry)) => {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !valid_agent_id(&name) {
                        continue;
                    }
                    match entry.file_type().await {
                        Ok(kind) if !kind.is_dir() && !kind.is_symlink() => continue,
                        Ok(_) => {}
                        Err(error) => {
                            tracing::warn!(
                                path = %entry.path().display(),
                                session = %id,
                                %error,
                                "failed to inspect ACP agent directory; treating transcript as present"
                            );
                            had_error = true;
                            continue;
                        }
                    }
                    let active = root.join(&name).join(format!("{id}.jsonl"));
                    let archived = root.join(&name).join("archived").join(format!("{id}.jsonl"));
                    for candidate in [active, archived] {
                        match tokio::fs::metadata(&candidate).await {
                            Ok(metadata) if metadata.is_file() => return droppen_sessions::DiskPresence::Present,
                            Ok(_) => {}
                            Err(error)
                                if error.kind() == std::io::ErrorKind::NotFound
                                    || error.kind() == std::io::ErrorKind::NotADirectory => {}
                            Err(error) => {
                                tracing::warn!(
                                    path = %candidate.display(),
                                    session = %id,
                                    %error,
                                    "failed to stat ACP transcript candidate; treating transcript as present"
                                );
                                had_error = true;
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(
                        path = %root.display(),
                        session = %id,
                        %error,
                        "failed while iterating ACP transcripts directory; treating transcript as present"
                    );
                    had_error = true;
                    break;
                }
            }
        }
        if had_error {
            droppen_sessions::DiskPresence::Error
        } else {
            droppen_sessions::DiskPresence::Missing
        }
    }

    /// Every agent directory there is, by agent id, in id order.
    async fn agent_dirs(&self) -> Vec<String> {
        let Ok(mut entries) = tokio::fs::read_dir(self.dir()).await else {
            return Vec::new();
        };
        let mut agents = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if valid_agent_id(&name) && entry.file_type().await.is_ok_and(|kind| kind.is_dir()) {
                agents.push(name);
            }
        }
        agents.sort();
        agents
    }
}

/// Delete archived ACP transcripts whose file mtime is at or before
/// `cutoff_ms`.
///
/// The archive move stamps the file with the archive instant, so mtime is the
/// age there is. `skip` is asked for each id that would otherwise go, so a
/// session some server is still driving keeps its transcript.
pub async fn purge_archived(paths: &Paths, cutoff_ms: i64, skip: &(dyn Fn(&str) -> bool + Sync)) -> Purged {
    let mut purged = Purged::default();
    let transcripts = AcpTranscripts::of(paths);
    for agent in transcripts.agent_dirs().await {
        let Ok(mut entries) = tokio::fs::read_dir(transcripts.dir().join(&agent).join("archived")).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl") {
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
                    tracing::warn!(session = %id, %error, "cannot delete an archived ACP transcript");
                    continue;
                }
            }
            purged.add(&id, metadata.len());
        }
    }
    purged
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

/// A record's own fields, one variant per record, as [`Record::stamped`]
/// writes them.
///
/// Untagged, so that a variant writes its fields and nothing else: the `type`
/// follows them, where [`Record::stamped`] puts it, and a tag serde wrote
/// would lead.
/// Key order is part of a line, and other versions read these lines back.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum Record<'a> {
    /// `session`, the first line, which [`read_header`] reads back.
    Session {
        id: &'a str,
        agent: &'a str,
        #[serde(rename = "agentSessionId")]
        agent_session_id: &'a str,
        cwd: &'a str,
    },
    /// `user`, a message this server sent: its attachments are listed even
    /// when there are none.
    User {
        text: &'a str,
        images: &'a [String],
        files: &'a [String],
    },
    /// `user`, as `session/load` replays it: the text alone, as a replay has
    /// no attachment paths to list.
    ReplayedUser { text: &'a str },
    /// `delta`.
    Delta { kind: &'a str, text: &'a str },
    /// `assistant`.
    Assistant { text: &'a str },
    /// `thinking`.
    Thinking { text: &'a str },
    /// `tool_call`: `input` is the agent's own JSON as it came, `null` when
    /// it sent none. A `refine` line fills the call of its `id` in, and is
    /// written when a later update brings a title or input the call left out.
    ToolCall {
        id: &'a str,
        title: &'a str,
        kind: &'a str,
        input: Option<&'a Value>,
        #[serde(skip_serializing_if = "is_false")]
        refine: bool,
    },
    /// `tool_result`.
    ToolResult { id: &'a str, status: &'a str, output: &'a str },
    /// `compact`. Braces, not a unit variant: an untagged unit is written as
    /// `null`, which [`Record::stamped`] refuses.
    Compact {},
    /// `usage`.
    Usage { used: u64, size: u64 },
    /// `config`: `model` and `effort` always present (`null` when absent),
    /// and `permission` when the agent publishes a session mode.
    Config {
        model: Option<&'a str>,
        effort: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        permission: Option<&'a str>,
    },
    /// `turn_end`.
    TurnEnd {
        #[serde(rename = "stopReason")]
        stop_reason: &'a str,
    },
    /// `error`.
    Error { message: &'a str },
    /// `notice`: non-error informational note (for example a skipped stored
    /// pick on cold resume).
    Notice { message: &'a str },
    /// `turbo`: the process went into Turbo (`on`: it runs with `flag`, and
    /// the agent is set to `mode`) or out of it.
    Turbo {
        on: bool,
        flag: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        mode: Option<&'a str>,
    },
    /// `mcp_notice`: the session runs without the extra MCP `servers`, for
    /// `reason`.
    McpNotice {
        reason: McpNoticeReason,
        servers: &'a [String],
    },
}

impl Record<'_> {
    /// Its `type`.
    fn kind(&self) -> &'static str {
        match self {
            Record::Session { .. } => "session",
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
    pub(crate) fn stamped(&self) -> Value {
        // Strings, numbers and the agent's own JSON cannot fail to encode, and
        // every variant is an object; a record that broke either must not be
        // written down as some other line.
        let Value::Object(mut line) = serde_json::to_value(self).expect("ACP transcript records encode") else {
            panic!("ACP transcript records are objects");
        };
        line.insert("type".into(), self.kind().into());
        line.insert("timestamp".into(), iso8601(std::time::SystemTime::now()).into());
        Value::Object(line)
    }
}

/// Turns ACP `session/update`s into transcript records.
///
/// Holds the run of deltas in progress, so the record that closes it can carry
/// the whole text.
#[derive(Debug, Default)]
pub struct Translator {
    /// `("text" | "thinking", everything streamed so far)`.
    run: Option<(&'static str, String)>,
    /// The kind each call was announced with, by id. Some agents leave the
    /// kind out of the updates that carry the call's title and input, and the
    /// line those updates write still says what the call is.
    kinds: HashMap<String, &'static str>,
}

impl Translator {
    /// The records one update adds.
    ///
    /// A user message chunk is dropped: the message this server sent is
    /// recorded when it is sent, with its attachments, and an echo of it would
    /// be the same message twice. [`Translator::replayed`] is the exception.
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
                    // Still running. An agent may announce a call with only
                    // its tool name and send the title and input in this
                    // first update (dimcode does), so they are recorded as
                    // another line for the same call, which the parser folds
                    // into the one already drawn.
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
    ///
    /// The same as a live one, except that the user's own messages are kept:
    /// a replay is the only copy of them this server will ever see. Image,
    /// resource-link, and embedded-resource blocks that carry a `file://` URI
    /// preserve their upload paths so thumbnails and file chips survive replay.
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

    /// Add a streamed piece to the run of its kind, closing a run of the other.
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

/// Whether an update is a context hand-off rather than a tool the user asked
/// for, as an agent may mark one in `_meta`.
fn is_compaction(meta: Option<&serde_json::Map<String, Value>>) -> bool {
    meta.and_then(|meta| meta.get("contextCompaction")) == Some(&Value::Bool(true))
}

/// `serde`'s skip: the `refine` key is written only on the lines that are one.
fn is_false(value: &bool) -> bool {
    !*value
}

/// Decode a `file://` URI back into a local absolute path, percent-decoding
/// any `%XX` escapes.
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

/// The text of one ACP content block.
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

/// The readable text of a tool call's `content` list.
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

/// ACP's name for a tool kind, as the transcript records it.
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

/// The tool label for a recorded tool kind, as the session view shows it.
fn tool_name(kind: &str) -> &'static str {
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

/// Display fields extracted from one ACP `tool_call` record (initial or `refine`).
struct AcpToolDisplay {
    text: Option<String>,
    meta: Option<String>,
    detail: Option<String>,
    /// Whether `text` came from structured `input` (`edit` `Path` or
    /// `toolSummary`) rather than the raw `title`, so a later `refine` without
    /// `input` does not clobber it back to raw `title`.
    from_input: bool,
}

/// Extract display fields for an ACP `tool_call` (initial or `refine`).
/// Each field is `None` when this record does not supply it, so a `refine`
/// line only overwrites fields it actually carries.
fn acp_tool_fields(name: &str, title: &str, input: Option<&Value>) -> AcpToolDisplay {
    let obj = input.and_then(Value::as_object);
    let non_empty = |key: &str| {
        obj.and_then(|map| map.get(key))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    };
    let tool_summary = non_empty("toolSummary");

    // ACP `edit` with `Path`, `Target`, and `Replacement` (not both empty):
    // lead with `Path` (matching Claude `Edit`), place any distinct
    // `toolSummary` in `meta`, and render a `- / + ` diff in `detail`.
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

    // Prefer an explicit `toolSummary` over raw `title` (on ACP `execute`,
    // `title` is often the raw multi-line `CommandLine`).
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

/// Read a transcript into the items the session view draws.
pub async fn parse_transcript(file_path: &Path) -> std::io::Result<Vec<TranscriptItem>> {
    let text = tokio::fs::read(file_path).await?;
    Ok(parse_lines(String::from_utf8_lossy(&text).lines()))
}

/// [`parse_transcript`] over lines already read.
fn parse_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<TranscriptItem> {
    let mut items = Vec::new();
    // The run of deltas no closing record has superseded yet.
    let mut run: Option<(String, String, Option<String>)> = None;
    let mut tools: HashMap<String, String> = HashMap::new();
    // Where each call's item is, so a later line for the same call can fill it
    // in rather than draw it a second time.
    let mut drawn: HashMap<String, usize> = HashMap::new();
    // Drawn item indices whose headline came from structured `input` (`edit`
    // `Path` or `toolSummary`), so a later `refine` without `input` does not
    // clobber `item.text` back to raw `title`.
    let mut structured_headlines: HashSet<usize> = HashSet::new();
    let close_run = |run: &mut Option<(String, String, Option<String>)>, items: &mut Vec<TranscriptItem>| {
        if let Some((kind, text, at)) = run.take() {
            items.push(agent_item(&kind, &text, at.as_deref()));
        }
    };
    for line in lines {
        let Some(entry) = try_parse(line) else { continue };
        let at = entry.get("timestamp").and_then(Value::as_str);
        let field = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
        match field("type") {
            "delta" => {
                let kind = if field("kind") == "thinking" { "thinking" } else { "text" };
                if run.as_ref().is_some_and(|(running, _, _)| running != kind) {
                    close_run(&mut run, &mut items);
                }
                run.get_or_insert_with(|| (kind.to_string(), String::new(), at.map(str::to_owned)))
                    .1
                    .push_str(field("text"));
            }
            kind @ ("assistant" | "thinking") => {
                let kind = if kind == "assistant" { "text" } else { "thinking" };
                // The record is the whole run: its deltas are dropped, and kept
                // only if they were a different kind it does not account for.
                let started = match run.take() {
                    Some((running, _, started)) if running == kind => started,
                    other => {
                        run = other;
                        close_run(&mut run, &mut items);
                        None
                    }
                };
                items.push(agent_item(kind, field("text"), started.as_deref().or(at)));
            }
            // Bookkeeping, not conversation: an agent reports its context usage in
            // the middle of a streamed answer, and it must not split one.
            "session" | "usage" | "config" => {}
            other => {
                close_run(&mut run, &mut items);
                match other {
                    "user" => items.push(user_item(&entry, at)),
                    "tool_call" => {
                        let id = field("id").to_string();
                        let name = tool_name(field("kind"));
                        let input = entry.get("input").filter(|input| !input.is_null());
                        let title = field("title");
                        // An agent may send a call's title and input in a
                        // `refine` line for the same id, having announced it
                        // with nothing but its tool name: fill the line
                        // already drawn instead of drawing the call twice.
                        let refine = entry.get("refine").and_then(Value::as_bool).unwrap_or(false);
                        if let Some(&index) = drawn.get(&id).filter(|_| refine && !id.is_empty()) {
                            let item = &mut items[index];
                            let effective_name = if name != "tool" {
                                name
                            } else {
                                item.tool_name.0.as_deref().unwrap_or("tool")
                            };
                            let display = acp_tool_fields(effective_name, title, input);
                            if let Some(text) = display.text {
                                if display.from_input || !structured_headlines.contains(&index) {
                                    item.text = text;
                                }
                            }
                            if display.from_input {
                                structured_headlines.insert(index);
                            }
                            if let Some(meta) = display.meta {
                                item.meta = Nullable(Some(meta));
                            }
                            if let Some(detail) = display.detail {
                                item.detail = Nullable(Some(detail));
                            }
                            if name != "tool" {
                                item.tool_name = Nullable(Some(name.to_string()));
                                tools.insert(id, name.to_string());
                            }
                            continue;
                        }
                        let display = acp_tool_fields(name, title, input);
                        tools.insert(id.clone(), name.to_string());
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
                            structured_headlines.insert(index);
                        }
                        drawn.insert(id, index);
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
                                tool_name: tools.get(&id).cloned(),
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
                        item.turbo = Some(TurboChange { on, flag: flag.to_string(), mode: mode.map(str::to_owned) });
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
                    // A record a newer build wrote: shown as nothing, and it
                    // still ends the answer before it, which is the safe side.
                    _ => {}
                }
            }
        }
    }
    close_run(&mut run, &mut items);
    items
}

/// One message, or one run of reasoning, from the agent.
fn agent_item(kind: &str, text: &str, at: Option<&str>) -> TranscriptItem {
    make_item(
        Role::Assistant,
        if kind == "thinking" { ItemKind::Thinking } else { ItemKind::Text },
        text,
        at,
    )
}

/// A message this server sent, with what was attached to it.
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
///
/// What [`AcpSessions`] reads as speech ([`droppen_sessions::Transcripts::spoken_texts`]):
/// the record that closes a run of answer text, never a delta.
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

/// How many transcripts' newest `config` record [`read_cli_choice`] remembers.
const CHOICES_MAX: usize = 256;
/// How far before the end it last read [`read_cli_choice`] reads again: the
/// line it ended on may have been half-written then. More than a `config`
/// record ever takes.
const CHOICE_OVERLAP: u64 = 4 * 1024;
/// The most [`read_cli_choice`] reads back for a transcript it has not read.
const CHOICE_SCAN_BUDGET: u64 = 256 * 1024 * 1024;

/// The newest `config` record of each transcript [`read_cli_choice`] read,
/// with how long the transcript was then.
static CHOICES: std::sync::LazyLock<droppen_sessions::util::BoundedMap<PathBuf, (u64, Option<droppen_sessions::CliChoice>)>> =
    std::sync::LazyLock::new(|| droppen_sessions::util::BoundedMap::new(CHOICES_MAX));

/// The model, effort and permission mode the session last ran on: its newest `config` record.
///
/// One is written only when the choice changes (the driver's `record_choice`),
/// so in a long session it lies far behind the end: the transcript is read
/// back as far as it takes, not a fixed tail — which a long first turn alone
/// outgrows, leaving the composer on the agent's default model. A transcript
/// only grows, so a reading is remembered with the length it was made at and
/// the next one reads only what was written since; one shorter than that is
/// read again.
pub async fn read_cli_choice(file_path: &Path) -> Option<droppen_sessions::CliChoice> {
    let len = tokio::fs::metadata(file_path).await.ok()?.len();
    cli_choice_through(file_path, len).await
}

/// [`read_cli_choice`] of the transcript's first `len` bytes: what was
/// measured, and no more. Read up to wherever the file has grown to by the
/// time it is opened, the reading would start past where the last one ended,
/// and could miss a record written in between for good.
async fn cli_choice_through(file_path: &Path, len: u64) -> Option<droppen_sessions::CliChoice> {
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
        // Parsed only when it may be one: a long transcript is mostly deltas.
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

/// The choice a `config` record states.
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
///
/// A session reopened by `session/load` is given the agent's own history only
/// when this says there is none here: replaying it over a transcript that already
/// has it would be every message twice.
pub async fn has_conversation(file_path: &Path) -> bool {
    let Ok(lines) = read_tail_lines(file_path, HEAD_BYTES as u64).await else {
        return false;
    };
    lines
        .iter()
        .filter_map(|line| try_parse(line))
        .any(|entry| entry.get("type").and_then(Value::as_str) != Some("session"))
}

/// Every archived ACP session still on disk across all agent directories.
pub async fn list_archived_sessions(paths: &Paths) -> Vec<SessionSummary> {
    let titles = droppen_sessions::custom_titles(paths, Source::Acp).await;
    let transcripts = AcpTranscripts::of(paths);
    let mut out = Vec::new();
    for agent in transcripts.agent_dirs().await {
        let dir = transcripts.dir().join(&agent).join("archived");
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { continue };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".jsonl").filter(|id| valid_id(id)) else { continue };
            if let Some(summary) = summary_of(paths, &agent, &dir.join(&name), id, &titles).await {
                out.push(summary);
            }
        }
    }
    out
}

/// Every ACP session this server made, on every agent, configured or not; the
/// order is the caller's.
pub async fn list_sessions(paths: &Paths) -> Vec<SessionSummary> {
    let titles = droppen_sessions::custom_titles(paths, Source::Acp).await;
    let transcripts = AcpTranscripts::of(paths);
    let mut out = Vec::new();
    for agent in transcripts.agent_dirs().await {
        let dir = transcripts.dir().join(&agent);
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { continue };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".jsonl").filter(|id| valid_id(id)) else { continue };
            if let Some(summary) = summary_of(paths, &agent, &dir.join(&name), id, &titles).await {
                out.push(summary);
            }
        }
    }
    out
}

/// One session's list row, or `None` when there is no such session.
pub async fn find_session(paths: &Paths, id: &str) -> Option<SessionSummary> {
    let (agent, file_path) = AcpTranscripts::of(paths).locate(id).await?;
    let titles = droppen_sessions::custom_titles(paths, Source::Acp).await;
    summary_of(paths, &agent, &file_path, id, &titles).await
}

/// The ACP transcripts this server keeps, for [`droppen_sessions::TranscriptSources`]:
/// one directory per agent under [`AcpTranscripts::dir`].
pub struct AcpSessions;

impl droppen_sessions::Transcripts for AcpSessions {
    fn source(&self) -> Source {
        Source::Acp
    }

    /// False: for the first-run guide an install has been used once it has
    /// run a Claude Code or Codex session, and an ACP session alone does not
    /// count.
    fn has_own_sessions<'a>(&'a self, _paths: &'a Paths) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    // The account store holds no ACP accounts, so no binding names an ACP
    // session.
    fn list<'a>(&'a self, paths: &'a Paths, _bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(list_sessions(paths))
    }

    fn list_archived<'a>(&'a self, paths: &'a Paths, _bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(list_archived_sessions(paths))
    }

    fn find<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<SessionSummary>> {
        Box::pin(find_session(paths, id))
    }

    fn find_file<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(async move { AcpTranscripts::of(paths).locate(id).await.map(|(_, path)| path) })
    }

    fn transcript_disk_presence<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, droppen_sessions::DiskPresence> {
        Box::pin(async move { AcpTranscripts::of(paths).disk_presence(id).await })
    }

    fn is_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { AcpTranscripts::of(paths).locate_archived(id).await.is_some() })
    }

    // An ACP session's transcript is this server's own, in no Claude root.
    fn find_root<'a>(&'a self, _paths: &'a Paths, _id: &'a str) -> BoxFuture<'a, Option<droppen_instance::paths::ClaudeRoot>> {
        Box::pin(std::future::ready(None))
    }

    fn parse<'a>(&'a self, _paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, std::io::Result<Vec<TranscriptItem>>> {
        Box::pin(parse_transcript(file_path))
    }

    // The `config` record the driver writes when the choice changes.
    fn cli_choice<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<droppen_sessions::CliChoice>> {
        Box::pin(read_cli_choice(file_path))
    }

    // The `usage` record the driver writes from the agent's own `usage_update`.
    fn context<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<droppen_sessions::context::ContextUsage>> {
        Box::pin(read_acp_context(file_path))
    }

    fn spoken_texts(&self, entry: &Map<String, Value>) -> Vec<String> {
        spoken_texts(entry)
    }

    fn external_reason(&self) -> String {
        "this ACP session was started elsewhere; continue it where it was started".to_string()
    }

    // An agent runs only under this server, so no live process of its own
    // stands between the composer and a session.
    fn live_block(&self, _status: SessionStatus) -> Option<String> {
        None
    }

    // Every row is `SessionScope::Owned`: only this server runs an ACP agent.
    fn foreign_sessions(&self) -> bool {
        false
    }

    // Owned by where its transcript is kept, so nothing records an ACP session
    // and a row naming one would be dropped on read.
    fn on_owned<'a>(&'a self, _paths: &'a Paths, _id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    // Made first, or the first ACP session would only reach the list on the
    // poll. One recursive watch covers every agent.
    fn watch_dirs<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, Vec<PathBuf>> {
        Box::pin(async move {
            let dir = AcpTranscripts::of(paths).dir();
            let _ = tokio::fs::create_dir_all(&dir).await;
            vec![dir]
        })
    }
}

/// Build the row for one transcript of `agent`'s.
async fn summary_of(paths: &Paths, agent: &str, file_path: &Path, id: &str, titles: &HashMap<String, String>) -> Option<SessionSummary> {
    let metadata = tokio::fs::metadata(file_path).await.ok()?;
    if !metadata.is_file() {
        return None;
    }
    let modified = metadata.modified().map(iso8601).unwrap_or_default();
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
    let title = titles.get(id).cloned().or(first_message).unwrap_or_else(|| "(untitled)".to_string());
    Some(SessionSummary {
        pinned: false,
        id: id.to_string(),
        source: Source::Acp,
        scope: SessionScope::Owned,
        server: ServerId::local(paths).to_string(),
        title: title_line(&title),
        cwd: Nullable(cwd),
        repo_key: Nullable(None),
        git_branch: Nullable(None),
        updated_at: modified.clone(),
        created_at: created_at.unwrap_or(modified),
        size_bytes: metadata.len(),
        file_path: file_path.to_string_lossy().into_owned(),
        // Corrected by the driver's own answer wherever this server is running
        // the session, which is the only place one of these can be running.
        status: SessionStatus::Idle,
        activity: SessionActivity::Idle,
        resident: Nullable(None),
        claude_root: None,
        acp_agent: Some(agent.to_string()),
        agent_name: None,
        account_id: None,
        attention_at: Nullable(None),
        unread: false,
        unread_count: 0,
        // Every permission request the agent makes is answered by the client,
        // so the session never stops to ask.
        asking: false,
        children: Vec::new(),
        parent_id: Nullable(None),
    })
}

/// An ACP agent's occupancy: the newest `usage` record, which is the agent's
/// own `usage_update` with the window it reported beside it.
async fn read_acp_context(file_path: &Path) -> Option<ContextUsage> {
    let lines = read_tail_lines(file_path, droppen_sessions::context::TAIL_BYTES).await.ok()?;
    lines.iter().rev().filter_map(|line| try_parse(line)).find_map(|entry| {
        if entry.get("type").and_then(Value::as_str) != Some("usage") {
            return None;
        }
        Some(ContextUsage {
            tokens: entry.get("used").and_then(Value::as_u64)?,
            window: entry.get("size").and_then(Value::as_u64).filter(|size| *size > 0),
            model: None,
        })
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// A line for the reader to read: `fields`, then `type`, then `timestamp`,
    /// as [`Record::stamped`] writes one.
    fn record(kind: &str, fields: Value) -> Value {
        let Value::Object(mut line) = fields else { panic!("a record is an object") };
        line.insert("type".into(), kind.into());
        line.insert("timestamp".into(), iso8601(std::time::SystemTime::now()).into());
        Value::Object(line)
    }

    /// A `session/update` as the wire spells it, read through its type.
    fn update(value: Value) -> SessionUpdate {
        serde_json::from_value(value).expect("a session update")
    }

    fn chunk(kind: &str, text: &str) -> SessionUpdate {
        update(json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}}))
    }

    fn lines(records: &[Value]) -> Vec<String> {
        records.iter().map(Value::to_string).collect()
    }

    #[tokio::test]
    async fn purging_deletes_only_old_archived_transcripts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let archived = AcpTranscripts::of(&paths).dir().join("agent").join("archived");
        std::fs::create_dir_all(&archived).expect("archive dir");
        let old = archived.join("old.jsonl");
        let fresh = archived.join("fresh.jsonl");
        std::fs::write(&old, b"gone").expect("old");
        std::fs::write(&fresh, b"kept").expect("fresh");
        let epoch = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .expect("open")
            .set_modified(epoch)
            .expect("mtime");

        let purged = purge_archived(&paths, droppen_base::time::now_ms() - 86_400_000, &|_| false).await;

        assert_eq!(purged.sessions, 1);
        assert_eq!(purged.bytes, 4);
        assert_eq!(purged.ids, ["old"]);
        assert!(!old.exists(), "the old transcript is gone");
        assert!(fresh.exists(), "the fresh one stays");
    }

    /// A transcript line with its stamp written as `<timestamp>`, once the
    /// stamp is seen to be one: the wall clock is the only part of a line
    /// that differs from run to run, and every other byte, key order
    /// included, is what this and other versions read back.
    pub(crate) fn unstamped(line: &str) -> String {
        const KEY: &str = r#""timestamp":""#;
        assert_eq!(line.matches(KEY).count(), 1, "one stamp: {line}");
        let start = line.find(KEY).expect("a stamp") + KEY.len();
        let end = start + line[start..].find('"').expect("a closed stamp");
        let stamp = &line[start..end];
        assert_eq!(
            stamp.replace(|c: char| c.is_ascii_digit(), "0"),
            "0000-00-00T00:00:00.000Z",
            "a UTC stamp to the millisecond: {line}"
        );
        format!("{}<timestamp>{}", &line[..start], &line[end..])
    }

    /// The lines `records` are written as, unstamped.
    fn unstamped_lines(records: &[Value]) -> Vec<String> {
        lines(records).iter().map(|line| unstamped(line)).collect()
    }

    #[test]
    fn a_record_is_its_fields_in_their_order_then_its_type_and_stamp() {
        let line = record("x", json!({"zeta": 1, "alpha": null, "mid": [""]})).to_string();
        assert_eq!(
            unstamped(&line),
            r#"{"zeta":1,"alpha":null,"mid":[""],"type":"x","timestamp":"<timestamp>"}"#
        );
    }

    #[test]
    fn streamed_pieces_and_the_messages_they_close_keep_their_bytes() {
        let mut translator = Translator::default();
        let mut records = translator.update(&chunk("agent_thought_chunk", "let me "));
        records.extend(translator.update(&chunk("agent_thought_chunk", "think")));
        // A piece of the other kind closes the run before it.
        records.extend(translator.update(&chunk("agent_message_chunk", "Hé said \"hi\"\n")));
        records.extend(translator.update(&chunk("agent_message_chunk", "\tbye")));
        records.extend(translator.flush());
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"kind":"thinking","text":"let me ","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"kind":"thinking","text":"think","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"text":"let me think","type":"thinking","timestamp":"<timestamp>"}"#,
                r#"{"kind":"text","text":"Hé said \"hi\"\n","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"kind":"text","text":"\tbye","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"text":"Hé said \"hi\"\n\tbye","type":"assistant","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[test]
    fn a_tool_call_keeps_the_agents_input_as_it_came() {
        let mut translator = Translator::default();
        let mut records = translator.update(&update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "ls -la", "kind": "execute",
            "status": "in_progress", "rawInput": {"path": "/w", "cmd": ["ls", "-la"], "timeout": 1.5, "env": {"Z": "1", "A": null}},
        })));
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "call-2", "kind": "read", "rawInput": "notes.txt"}),
        )));
        // No input, no title and no kind: an empty title, `other`, and a
        // `null` input, never a missing key.
        records.extend(translator.update(&update(json!({"sessionUpdate": "tool_call", "toolCallId": "call-3"}))));
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "call-4", "title": "x", "kind": "fetch", "rawInput": null}),
        )));
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"id":"call-1","title":"ls -la","kind":"execute","input":{"path":"/w","cmd":["ls","-la"],"timeout":1.5,"env":{"Z":"1","A":null}},"type":"tool_call","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-2","title":"","kind":"read","input":"notes.txt","type":"tool_call","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-3","title":"","kind":"other","input":null,"type":"tool_call","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-4","title":"x","kind":"fetch","input":null,"type":"tool_call","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[test]
    fn a_tool_result_keeps_its_bytes_whatever_its_output_came_as() {
        let mut translator = Translator::default();
        let result = |translator: &mut Translator, fields: Value| {
            let mut body = json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1"});
            body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            translator.update(&update(body))
        };
        let mut records = result(&mut translator, json!({"status": "in_progress", "rawOutput": "not yet"}));
        assert!(records.is_empty(), "only an ended call has a result");
        records.extend(result(
            &mut translator,
            json!({"status": "completed", "content": [
                {"type": "content", "content": {"type": "text", "text": "done"}},
                {"type": "diff", "path": "/w/a.rs", "oldText": "a", "newText": "b"},
                {"type": "terminal", "terminalId": "t"},
            ], "rawOutput": "not shown"}),
        ));
        records.extend(result(&mut translator, json!({"status": "failed", "content": [], "rawOutput": "exit 1"})));
        records.extend(result(&mut translator, json!({"status": "completed", "rawOutput": {"z": 1, "a": [true]}})));
        records.extend(result(&mut translator, json!({"status": "completed", "rawOutput": null})));
        records.extend(result(&mut translator, json!({"status": "failed"})));
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"id":"call-1","status":"completed","output":"done\nedited /w/a.rs","type":"tool_result","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","status":"failed","output":"exit 1","type":"tool_result","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","status":"completed","output":"{\n  \"z\": 1,\n  \"a\": [\n    true\n  ]\n}","type":"tool_result","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","status":"completed","output":"","type":"tool_result","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","status":"failed","output":"","type":"tool_result","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[test]
    fn a_compaction_and_a_usage_reading_keep_their_bytes() {
        let mut translator = Translator::default();
        let mut records = translator.update(&update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "t", "title": "Context compacting", "_meta": {"contextCompaction": true}}),
        ));
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "t", "status": "completed", "_meta": {"contextCompaction": true}}),
        )));
        records.extend(translator.update(&update(json!({"sessionUpdate": "usage_update", "used": 4020, "size": 128000}))));
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"type":"compact","timestamp":"<timestamp>"}"#,
                r#"{"used":4020,"size":128000,"type":"usage","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[test]
    fn a_replayed_user_message_is_its_text_alone() {
        let mut translator = Translator::default();
        let mut records = translator.replayed(&chunk("user_message_chunk", "an old question"));
        records.extend(translator.replayed(&chunk("agent_message_chunk", "an old answer")));
        // The user's next message closes the answer before it.
        records.extend(translator.replayed(&chunk("user_message_chunk", "and \"then\"?")));
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"text":"an old question","type":"user","timestamp":"<timestamp>"}"#,
                r#"{"kind":"text","text":"an old answer","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"text":"an old answer","type":"assistant","timestamp":"<timestamp>"}"#,
                r#"{"text":"and \"then\"?","type":"user","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    fn parse(records: &[Value]) -> Vec<TranscriptItem> {
        let lines = lines(records);
        parse_lines(lines.iter().map(String::as_str))
    }

    #[test]
    fn a_streamed_answer_is_one_message_once_it_ends() {
        let mut translator = Translator::default();
        let mut records = vec![record("session", json!({"id": "s", "cwd": "/w"})), record("user", json!({"text": "hi"}))];
        records.extend(translator.update(&chunk("agent_thought_chunk", "let me ")));
        records.extend(translator.update(&chunk("agent_thought_chunk", "think")));
        records.extend(translator.update(&chunk("agent_message_chunk", "Hel")));
        records.extend(translator.update(&update(json!({"sessionUpdate": "usage_update", "used": 10, "size": 100}))));
        records.extend(translator.update(&chunk("agent_message_chunk", "lo")));
        records.extend(translator.update(&update(json!({"sessionUpdate": "usage_update", "used": 12, "size": 100}))));

        // Mid-stream: the answer so far is on screen, from its deltas.
        let streaming = parse(&records);
        assert_eq!(streaming.len(), 3, "{streaming:?}");
        assert_eq!((streaming[1].kind, streaming[1].text.as_str()), (ItemKind::Thinking, "let me think"));
        assert_eq!((streaming[2].kind, streaming[2].text.as_str()), (ItemKind::Text, "Hello"));

        records.extend(translator.flush());
        records.push(record("turn_end", json!({"stopReason": "end_turn"})));
        let done = parse(&records);
        assert_eq!(done.len(), 3, "the closing record replaces its deltas: {done:?}");
        assert_eq!((done[2].role, done[2].text.as_str()), (Role::Assistant, "Hello"));
        let spoken: Vec<_> = records.iter().filter_map(|r| r.as_object()).flat_map(spoken_texts).collect();
        assert_eq!(spoken, vec!["Hello"], "one message, counted once");
    }

    #[test]
    fn a_tool_call_and_its_result_pair_up() {
        let mut translator = Translator::default();
        let mut records = translator.update(&chunk("agent_message_chunk", "Looking."));
        records.extend(translator.update(&update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "ls -la", "kind": "execute",
            "status": "in_progress", "rawInput": {"cmd": "ls -la"},
        }))));
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "in_progress"}),
        )));
        records.extend(translator.update(&update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "failed",
            "content": [{"type": "content", "content": {"type": "text", "text": "$ ls -la\n\nno such file"}}],
        }))));
        let items = parse(&records);
        assert_eq!(items.len(), 3, "{items:?}");
        assert_eq!(items[0].text, "Looking.", "a tool call closes the answer before it");
        assert_eq!((items[1].kind, items[1].tool_name.0.as_deref()), (ItemKind::ToolUse, Some("shell")));
        assert_eq!(items[1].text, "ls -la");
        assert_eq!(items[1].tool_use_id.as_deref(), Some("call-1"));
        assert_eq!((items[2].kind, items[2].result_of.as_deref()), (ItemKind::ToolResult, Some("call-1")));
        assert!(items[2].is_error);
        assert_eq!(items[2].text, "$ ls -la");
        assert_eq!(items[2].tool_name.0.as_deref(), Some("shell"));
    }

    #[test]
    fn a_progress_update_fills_in_the_title_and_input_the_call_left_out() {
        let mut translator = Translator::default();
        let mut records = translator.update(&update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "exec", "kind": "execute",
        })));
        // Neither a title nor an input: nothing new to draw.
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "in_progress"}),
        )));
        records.extend(translator.update(&update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "pending",
            "title": "List current directory", "rawInput": {"command": "ls -la"},
        }))));
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"id":"call-1","title":"exec","kind":"execute","input":null,"type":"tool_call","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","title":"List current directory","kind":"execute","input":{"command":"ls -la"},"refine":true,"type":"tool_call","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[test]
    fn a_later_line_fills_the_call_it_names_rather_than_drawing_it_twice() {
        let records = [
            record("tool_call", json!({"id": "call-1", "title": "exec", "kind": "execute", "input": null})),
            record(
                "tool_call",
                json!({"id": "call-1", "title": "List current directory", "kind": "execute", "input": {"command": "ls -la"}, "refine": true}),
            ),
        ];
        let items = parse(&records);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "List current directory");
        assert_eq!(items[0].detail.0.as_deref(), Some("{\n  \"command\": \"ls -la\"\n}"));
        assert_eq!(items[0].tool_use_id.as_deref(), Some("call-1"));
    }

    #[test]
    fn an_announced_call_reusing_an_id_is_drawn_again() {
        let records = [
            record("tool_call", json!({"id": "call-1", "title": "one", "kind": "execute", "input": null})),
            record("tool_call", json!({"id": "call-1", "title": "two", "kind": "execute", "input": null})),
        ];
        let items = parse(&records);
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].text.as_str(), items[1].text.as_str()), ("one", "two"));
    }

    #[test]
    fn a_replay_keeps_the_users_messages_and_a_live_turn_does_not_echo_them() {
        let mut translator = Translator::default();
        assert!(translator.update(&chunk("user_message_chunk", "hi")).is_empty());
        let mut records = translator.replayed(&chunk("user_message_chunk", "hi"));
        records.extend(translator.replayed(&chunk("agent_message_chunk", "hello")));
        records.extend(translator.replayed(&chunk("user_message_chunk", "again")));
        let items = parse(&records);
        let texts: Vec<_> = items.iter().map(|item| (item.role, item.text.as_str())).collect();
        assert_eq!(texts, vec![(Role::User, "hi"), (Role::Assistant, "hello"), (Role::User, "again")]);
    }

    #[test]
    fn interruptions_errors_and_compaction_are_said() {
        let mut translator = Translator::default();
        let mut records = translator.update(&update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "t", "title": "Context compacting", "_meta": {"contextCompaction": true}}),
        ));
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "t", "status": "completed", "_meta": {"contextCompaction": true}}),
        )));
        records.push(record("turn_end", json!({"stopReason": "cancelled"})));
        records.push(record("error", json!({"message": "the ACP agent exited"})));
        let items = parse(&records);
        assert_eq!(
            items.iter().map(|item| item.kind).collect::<Vec<_>>(),
            vec![ItemKind::Compact, ItemKind::Text, ItemKind::Text]
        );
        assert_eq!(items[1].text, "Interrupted");
        assert!(items[2].is_error);
    }

    /// The extra MCP servers a session runs without are a line of the
    /// session's own, with the reason and the servers a client says it in its
    /// own language from, and the English for one that does not.
    #[test]
    fn extra_mcp_servers_left_out_are_said() {
        let servers = ["example-broken".to_string()];
        let refused = Record::McpNotice { reason: McpNoticeReason::AgentRefused, servers: &servers }.stamped();
        assert_eq!(
            unstamped(&refused.to_string()),
            r#"{"reason":"agent_refused","servers":["example-broken"],"type":"mcp_notice","timestamp":"<timestamp>"}"#
        );
        let locals = ["example-local".to_string(), "example-other".to_string()];
        let local = Record::McpNotice { reason: McpNoticeReason::StdioUnsupported, servers: &locals }.stamped();
        let empty = Record::McpNotice { reason: McpNoticeReason::StdioUnsupported, servers: &[] }.stamped();
        let items = parse(&[refused, local, empty]);
        assert_eq!(items.len(), 2, "one that names no server says nothing");
        assert!(items.iter().all(|item| item.role == Role::System && item.kind == ItemKind::Text));
        assert_eq!(
            items[0].mcp_notice,
            Some(McpNotice { reason: McpNoticeReason::AgentRefused, servers: servers.to_vec() })
        );
        assert_eq!(
            items[0].text,
            "The agent could not start with the extra MCP server example-broken, so this session runs without it. Check it in Settings."
        );
        assert_eq!(items[1].mcp_notice.as_ref().map(|notice| notice.servers.clone()), Some(locals.to_vec()));
        assert!(items[1].text.contains("example-local, example-other") && items[1].text.contains("local command"), "{}", items[1].text);
    }

    /// The process going into Turbo and out of it is a line of the session's
    /// own, written as every other record is, with what a client draws it from.
    #[test]
    fn going_into_turbo_and_out_is_said() {
        let on = Record::Turbo { on: true, flag: "--dangerously-skip-permissions", mode: Some("auto") }.stamped();
        assert_eq!(
            unstamped(&on.to_string()),
            r#"{"on":true,"flag":"--dangerously-skip-permissions","mode":"auto","type":"turbo","timestamp":"<timestamp>"}"#
        );
        let off = Record::Turbo { on: false, flag: "--dangerously-skip-permissions", mode: None }.stamped();
        let items = parse(&[on, off]);
        assert_eq!(
            items.iter().map(|item| (item.role, item.kind, item.text.as_str())).collect::<Vec<_>>(),
            vec![
                (Role::System, ItemKind::Text, "Turbo on: this session's agent runs with --dangerously-skip-permissions + mode auto"),
                (Role::System, ItemKind::Text, "Turbo off: this session's agent runs without --dangerously-skip-permissions"),
            ]
        );
        assert_eq!(items[0].turbo, Some(TurboChange { on: true, flag: "--dangerously-skip-permissions".into(), mode: Some("auto".into()) }));
        assert_eq!(serde_json::to_value(&items[1]).unwrap()["turbo"], json!({"on": false, "flag": "--dangerously-skip-permissions"}));
    }

    #[test]
    fn attachments_are_shown_on_the_message_they_came_with() {
        let items = parse(&[record("user", json!({"text": "see", "images": ["/u/a.png"], "files": ["/u/notes.txt"]}))]);
        assert_eq!(items[0].images.as_deref(), Some(&["/u/a.png".to_string()][..]));
        assert_eq!(items[0].files.as_ref().map(|files| files[0].name.as_str()), Some("notes.txt"));
    }

    #[tokio::test]
    async fn a_transcript_lists_as_an_owned_session_of_its_agent() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        let dir = AcpTranscripts::of(&paths).agent_dir("mine").expect("a slug");
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let file = dir.join("abc123.jsonl");
        let body = lines(&[
            record("session", json!({"id": "abc123", "agent": "mine", "agentSessionId": "agent-1", "cwd": "/work"})),
            record("user", json!({"text": "fix the build\nplease"})),
        ])
        .join("\n");
        tokio::fs::write(&file, body + "\n").await.unwrap();
        tokio::fs::write(dir.join("not an id!.jsonl"), "").await.unwrap();
        // Neither a directory an agent id cannot name, nor a stray file, is an agent.
        tokio::fs::create_dir_all(AcpTranscripts::of(&paths).dir().join("Not An Agent")).await.unwrap();
        tokio::fs::write(AcpTranscripts::of(&paths).dir().join("Not An Agent").join("zzz.jsonl"), "").await.unwrap();
        tokio::fs::write(AcpTranscripts::of(&paths).dir().join("stray.jsonl"), "").await.unwrap();

        let listed = list_sessions(&paths).await;
        assert_eq!(listed.len(), 1, "{listed:?}");
        let row = &listed[0];
        assert_eq!((row.source, row.scope), (Source::Acp, SessionScope::Owned));
        assert_eq!(row.acp_agent.as_deref(), Some("mine"));
        assert_eq!(row.title, "fix the build");
        assert_eq!(row.cwd.0.as_deref(), Some("/work"));
        assert!(has_conversation(&file).await);
        assert!(find_session(&paths, "../abc123").await.is_none());
        assert!(find_session(&paths, "zzz").await.is_none());
        assert_eq!(find_session(&paths, "abc123").await.and_then(|row| row.acp_agent), Some("mine".into()));
        let header = read_header(&file).await.expect("a header");
        assert_eq!(header.agent_session_id.as_deref(), Some("agent-1"));
        assert_eq!(header.cwd.as_deref(), Some("/work"));
        assert!(AcpTranscripts::of(&paths).agent_dir("../x").is_none());
    }

    #[tokio::test]
    async fn sessions_of_two_agents_are_listed_with_their_own_agent() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        for (agent, id) in [("one", "s-1"), ("two", "s-2")] {
            let dir = AcpTranscripts::of(&paths).agent_dir(agent).unwrap();
            tokio::fs::create_dir_all(&dir).await.unwrap();
            // Both agents gave their session the same id; this server's ids differ.
            let header = record("session", json!({"id": id, "agent": agent, "agentSessionId": "same", "cwd": "/w"}));
            tokio::fs::write(dir.join(format!("{id}.jsonl")), format!("{header}\n")).await.unwrap();
        }
        let mut listed: Vec<(String, Option<String>)> = list_sessions(&paths).await.into_iter().map(|row| (row.id, row.acp_agent)).collect();
        listed.sort();
        assert_eq!(listed, vec![("s-1".into(), Some("one".into())), ("s-2".into(), Some("two".into()))]);
        assert_eq!(AcpTranscripts::of(&paths).locate("s-2").await.map(|(agent, _)| agent).as_deref(), Some("two"));
    }

    #[test]
    fn an_agent_id_is_a_slug() {
        for good in ["bub", "open-code", "a1", "9", &"x".repeat(MAX_AGENT_ID)] {
            assert!(valid_agent_id(good), "{good}");
        }
        for bad in ["", "-x", "Bub", "a_b", "a.b", "../x", "a/b", "é", &"x".repeat(MAX_AGENT_ID + 1)] {
            assert!(!valid_agent_id(bad), "{bad}");
        }
    }

    #[test]
    fn replayed_media_and_resource_uris_preserve_attachment_paths() {
        let mut translator = Translator::default();
        let img_update: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "image", "data": "AAAA", "mimeType": "image/png", "uri": "file:///uploads/u/my%20shot.png" }
        }))
        .unwrap();
        let link_update: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "resource_link", "name": "notes.txt", "uri": "file:///uploads/u/notes.txt" }
        }))
        .unwrap();
        let res_update: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "resource", "resource": { "uri": "file:///uploads/u/spec.md", "text": "hi" } }
        }))
        .unwrap();

        let mut records = Vec::new();
        records.extend(translator.replayed(&img_update));
        records.extend(translator.replayed(&link_update));
        records.extend(translator.replayed(&res_update));
        let lines: Vec<String> = records.into_iter().map(|r| r.to_string()).collect();
        let items = parse_lines(lines.iter().map(String::as_str));
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].images.as_deref(), Some(["/uploads/u/my shot.png".to_string()].as_slice()));
        assert_eq!(items[1].files.as_deref().unwrap()[0].path, "/uploads/u/notes.txt");
        assert_eq!(items[2].files.as_deref().unwrap()[0].path, "/uploads/u/spec.md");
    }

    #[tokio::test]
    async fn config_records_carry_permission_when_present_and_read_cli_choice_reads_it() {
        let without = Record::Config {
            model: Some("m1"),
            effort: Some("high"),
            permission: None,
        }
        .stamped()
        .to_string();
        assert_eq!(
            unstamped(&without),
            r#"{"model":"m1","effort":"high","type":"config","timestamp":"<timestamp>"}"#
        );
        let with = Record::Config {
            model: Some("m1"),
            effort: Some("high"),
            permission: Some("accept-edits"),
        }
        .stamped()
        .to_string();
        assert_eq!(
            unstamped(&with),
            r#"{"model":"m1","effort":"high","permission":"accept-edits","type":"config","timestamp":"<timestamp>"}"#
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("s.jsonl");
        tokio::fs::write(&file, format!("{without}\n{with}\n")).await.unwrap();
        let choice = read_cli_choice(&file).await.expect("cli choice");
        assert_eq!(choice.model.0.as_deref(), Some("m1"));
        assert_eq!(choice.effort.0.as_deref(), Some("high"));
        assert_eq!(choice.permission.0.as_deref(), Some("accept-edits"));
    }

    /// The choice is written down only when it changes, so a long session's
    /// is far behind the end: it is found however far back it is, and the
    /// transcript growing after it — a turn longer than any tail — does not
    /// lose it, nor hide a newer one written later.
    #[tokio::test]
    async fn the_choice_is_found_however_far_behind_the_end_it_was_written() {
        let config = |model: &str| {
            Record::Config {
                model: Some(model),
                effort: Some("high"),
                permission: None,
            }
            .stamped()
            .to_string()
        };
        let deltas = |count: usize| -> String {
            (0..count)
                .map(|n| format!("{}\n", Record::Delta { kind: "text", text: &format!("chunk {n} {}", "x".repeat(200)) }.stamped()))
                .collect()
        };
        let model = |choice: Option<droppen_sessions::CliChoice>| choice.and_then(|choice| choice.model.0);
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("long.jsonl");
        // Well past 64 KiB of answer after the one record of the choice.
        tokio::fs::write(&file, format!("{}\n{}", config("m:carbon"), deltas(1_000))).await.unwrap();
        assert!(tokio::fs::metadata(&file).await.unwrap().len() > 4 * 64 * 1024);
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:carbon"));

        // Written through before it is read, as the driver's appends are.
        let append = |text: String| {
            use std::io::Write;
            std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(text.as_bytes()).unwrap();
        };
        append(deltas(500));
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:carbon"), "still there as it grows");
        append(format!("{}\n{}", config("m:neon"), deltas(500)));
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:neon"), "the newer one wins");

        // Shorter than it was read at: not the same transcript, read again.
        tokio::fs::write(&file, deltas(10)).await.unwrap();
        assert!(read_cli_choice(&file).await.is_none());
    }

    /// A record written between two readings is found by the second, whatever
    /// was appended after the second measured the file: it reads what it
    /// measured, from where the first ended — never from past the record,
    /// which a reading up to the file's end by the time it is opened would
    /// start at, and then never look behind again.
    #[tokio::test]
    async fn a_record_is_not_skipped_by_what_was_appended_while_it_was_read() {
        let config = |model: &str| {
            Record::Config {
                model: Some(model),
                effort: Some("high"),
                permission: None,
            }
            .stamped()
            .to_string()
        };
        let model = |choice: Option<droppen_sessions::CliChoice>| choice.and_then(|choice| choice.model.0);
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("racing.jsonl");
        let append = |text: &str| {
            use std::io::Write;
            std::fs::OpenOptions::new().create(true).append(true).open(&file).unwrap().write_all(text.as_bytes()).unwrap();
        };
        append(&format!("{}\n", config("m:carbon")));
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:carbon"));
        // The next reading measures the file with the new record in it ...
        append(&format!("{}\n", config("m:neon")));
        let measured = std::fs::metadata(&file).unwrap().len();
        // ... and far more is appended before it gets to read.
        let flood: String = (0..100)
            .map(|n| format!("{}\n", Record::Delta { kind: "text", text: &format!("chunk {n} {}", "x".repeat(200)) }.stamped()))
            .collect();
        append(&flood);
        assert_eq!(model(cli_choice_through(&file, measured).await).as_deref(), Some("m:neon"));
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:neon"), "and it stays found");
    }

    /// A record read half-written is found once it is whole: the next reading
    /// starts a little before where the last one ended.
    #[tokio::test]
    async fn a_record_read_half_written_is_found_once_whole() {
        let record = Record::Config {
            model: Some("m:carbon"),
            effort: Some("high"),
            permission: None,
        }
        .stamped()
        .to_string();
        let model = |choice: Option<droppen_sessions::CliChoice>| choice.and_then(|choice| choice.model.0);
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("half.jsonl");
        let append = |text: &str| {
            use std::io::Write;
            std::fs::OpenOptions::new().create(true).append(true).open(&file).unwrap().write_all(text.as_bytes()).unwrap();
        };
        append(&format!("{}\n", Record::Delta { kind: "text", text: "before" }.stamped()));
        let (head, tail) = record.split_at(record.len() / 2);
        append(head);
        assert!(read_cli_choice(&file).await.is_none(), "nothing whole to read yet");
        append(&format!("{tail}\n"));
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:carbon"));
    }

    #[test]
    fn acp_execute_prefers_tool_summary_on_initial_and_refine() {
        let initial_only = parse(&[record(
            "tool_call",
            json!({
                "id": "call-1",
                "title": "set -euo pipefail\ncargo test --workspace",
                "kind": "execute",
                "input": {
                    "CommandLine": "set -euo pipefail\ncargo test --workspace",
                    "toolSummary": "Run unit tests",
                },
            }),
        )]);
        assert_eq!(initial_only.len(), 1);
        assert_eq!(initial_only[0].tool_name.0.as_deref(), Some("shell"));
        assert_eq!(initial_only[0].text, "Run unit tests");
        assert!(
            initial_only[0]
                .detail
                .0
                .as_deref()
                .is_some_and(|d| d.contains("cargo test --workspace")),
            "full input JSON stays in detail"
        );

        let refined = parse(&[
            record("tool_call", json!({"id": "call-2", "title": "run_command", "kind": "execute", "input": null})),
            record(
                "tool_call",
                json!({
                    "id": "call-2",
                    "title": "git status\ngit diff --stat",
                    "kind": "execute",
                    "input": {
                        "CommandLine": "git status\ngit diff --stat",
                        "toolSummary": "Git status check\nextra line",
                    },
                    "refine": true,
                }),
            ),
        ]);
        assert_eq!(refined.len(), 1);
        assert_eq!(refined[0].text, "Git status check", "only the first line of toolSummary");
        assert!(refined[0].detail.0.as_deref().is_some_and(|d| d.contains("git diff --stat")));

        let blank_summary = parse(&[record(
            "tool_call",
            json!({
                "id": "call-3",
                "title": "ls -la",
                "kind": "execute",
                "input": {"CommandLine": "ls -la", "toolSummary": "   "},
            }),
        )]);
        assert_eq!(blank_summary[0].text, "ls -la", "whitespace toolSummary falls back to title");
    }

    #[test]
    fn acp_edit_renders_path_headline_and_diff_detail() {
        let items = parse(&[
            record(
                "tool_call",
                json!({
                    "id": "edit-1",
                    "title": "edit_file",
                    "kind": "edit",
                    "input": {
                        "Path": "src/lib.rs",
                        "Target": "let a = 1;\nlet b = 2;",
                        "Replacement": "let a = 1;\nlet b = 3;",
                        "toolSummary": "Update default constant",
                    },
                }),
            ),
            record("tool_call", json!({"id": "edit-2", "title": "edit_file", "kind": "edit", "input": null})),
            record(
                "tool_call",
                json!({
                    "id": "edit-2",
                    "title": "edit_file",
                    "kind": "other",
                    "input": {
                        "Path": "src/main.rs",
                        "Target": "old_call()",
                        "Replacement": "",
                    },
                    "refine": true,
                }),
            ),
            record(
                "tool_call",
                json!({
                    "id": "edit-3",
                    "title": "No-op edit",
                    "kind": "edit",
                    "input": {
                        "Path": "src/empty.rs",
                        "Target": "",
                        "Replacement": "",
                    },
                }),
            ),
        ]);
        assert_eq!(items.len(), 3);

        assert_eq!(items[0].tool_name.0.as_deref(), Some("edit"));
        assert_eq!(items[0].text, "src/lib.rs");
        assert_eq!(items[0].meta.0.as_deref(), Some("Update default constant"));
        assert_eq!(
            items[0].detail.0.as_deref(),
            Some("- let a = 1;\n- let b = 2;\n+ let a = 1;\n+ let b = 3;")
        );

        assert_eq!(items[1].tool_name.0.as_deref(), Some("edit"));
        assert_eq!(items[1].text, "src/main.rs");
        assert_eq!(items[1].meta.0, None);
        assert_eq!(items[1].detail.0.as_deref(), Some("- old_call()\n+ "));

        // When Target and Replacement are both empty, fall back to title + pretty JSON.
        assert_eq!(items[2].text, "No-op edit");
        assert!(items[2].detail.0.as_deref().is_some_and(|d| d.contains("\"Path\"")));
    }

    #[test]
    fn acp_refine_without_input_preserves_structured_headline_and_ignores_blank_title() {
        let items = parse(&[
            record(
                "tool_call",
                json!({
                    "id": "exec-1",
                    "title": "set -euo pipefail\ncargo test",
                    "kind": "execute",
                    "input": {
                        "CommandLine": "set -euo pipefail\ncargo test",
                        "toolSummary": "Run unit tests",
                    },
                }),
            ),
            record(
                "tool_call",
                json!({
                    "id": "exec-1",
                    "title": "set -euo pipefail\ncargo test",
                    "kind": "execute",
                    "input": null,
                    "refine": true,
                }),
            ),
            record(
                "tool_call",
                json!({
                    "id": "edit-1",
                    "title": "edit_file",
                    "kind": "edit",
                    "input": {
                        "Path": "src/lib.rs",
                        "Target": "old_fn()",
                        "Replacement": "new_fn()",
                        "toolSummary": "Rename helper",
                    },
                }),
            ),
            record(
                "tool_call",
                json!({
                    "id": "edit-1",
                    "title": "edit_file",
                    "kind": "edit",
                    "input": null,
                    "refine": true,
                }),
            ),
            record("tool_call", json!({"id": "plain-1", "title": "Inspect logs", "kind": "read", "input": null})),
            record(
                "tool_call",
                json!({"id": "plain-1", "title": "   ", "kind": "read", "input": null, "refine": true}),
            ),
        ]);
        assert_eq!(items.len(), 3);

        assert_eq!(items[0].text, "Run unit tests");
        assert!(items[0].detail.0.as_deref().is_some_and(|d| d.contains("cargo test")));

        assert_eq!(items[1].text, "src/lib.rs");
        assert_eq!(items[1].meta.0.as_deref(), Some("Rename helper"));
        assert_eq!(items[1].detail.0.as_deref(), Some("- old_fn()\n+ new_fn()"));

        assert_eq!(items[2].text, "Inspect logs", "whitespace-only refine title must not blank text");
    }

    #[tokio::test]
    async fn acp_disk_presence_treats_fs_errors_as_present() {
        use droppen_sessions::DiskPresence;

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let transcripts = AcpTranscripts::of(&paths);

        // Missing root -> confirmed Missing.
        assert_eq!(transcripts.disk_presence("sess-1").await, DiskPresence::Missing);

        // Regular file where `acp-sessions/` dir belongs -> ENOTDIR -> Error (never Missing).
        std::fs::create_dir_all(transcripts.dir().parent().expect("instance dir")).expect("instance dir");
        std::fs::write(transcripts.dir(), "not-a-directory").expect("broken acp-sessions path");
        assert_eq!(transcripts.disk_presence("sess-1").await, DiskPresence::Error);

        // Healthy directory with active + archived files + stray file.
        std::fs::remove_file(transcripts.dir()).expect("remove broken path");
        let agent_dir = transcripts.dir().join("agy");
        let archived_dir = agent_dir.join("archived");
        std::fs::create_dir_all(&archived_dir).expect("archived dir");
        std::fs::write(transcripts.dir().join(".DS_Store"), "finder").expect("stray file");
        std::fs::write(agent_dir.join("active-1.jsonl"), "{}\n").expect("active transcript");
        std::fs::write(archived_dir.join("archived-1.jsonl"), "{}\n").expect("archived transcript");

        assert_eq!(transcripts.disk_presence("active-1").await, DiskPresence::Present);
        assert_eq!(transcripts.disk_presence("archived-1").await, DiskPresence::Present);
        assert_eq!(transcripts.disk_presence("gone-1").await, DiskPresence::Missing);
    }
}
