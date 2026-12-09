//! Transcript item shape and the text/file helpers the normalizers share.
//!
//! Mirrors the former TypeScript server's `util.ts`. The types here are both
//! the wire shape and the OpenAPI schema, so `TranscriptItem` is named after
//! its `.openapi()` name in the former TypeScript server's `schemas.ts` rather
//! than after the internal `NormalizedItem`.

use std::path::{Path, PathBuf};

use gotcha::Schematic;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use droppen_http::openapi_ext::Nullable;
use droppen_base::text::is_image_ext;

use crate::compressed;

/// Body text must never be cut in practice — there is no way to read the rest.
/// These are emergency backstops for pathological items, not display budgets.
pub const TEXT_LIMIT: usize = 60_000;
/// Backstop for the expanded body of a tool item.
pub const DETAIL_LIMIT: usize = 30_000;

/// Who produced a transcript item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The person driving the session.
    User,
    /// The model.
    Assistant,
    /// remote-hand's own quiet annotations (slash commands, interrupts, notices).
    System,
}

/// What kind of content an item carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// Plain body text.
    Text,
    /// Extended thinking.
    Thinking,
    /// A tool invocation.
    ToolUse,
    /// A tool's result.
    ToolResult,
    /// The CLI dropped the conversation and replaced it with a summary.
    ///
    /// `detail` carries that summary, so the UI can offer it folded. Without
    /// this kind the boundary line is not in the transcript at all and the
    /// summary arrives as an ordinary user entry — a wall of text the user
    /// never typed, with nothing saying where it came from.
    Compact,
    /// A slash command the user ran. `toolName` is the command (`/compact`),
    /// `text` its arguments, `detail` whatever it printed.
    Command,
}

/// One choice offered by an `AskUserQuestion`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct QuestionOption {
    /// The option's short label.
    pub label: String,
    /// Longer explanation, when the model supplied one.
    pub description: Nullable<String>,
}

/// A question the model is waiting on an answer for.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct QuestionEntry {
    /// The question text.
    pub question: String,
    /// Short header shown above the options.
    pub header: Nullable<String>,
    /// Whether more than one option may be picked.
    pub multi_select: bool,
    /// The options offered.
    pub options: Vec<QuestionOption>,
}

/// A file the item points at, offered to the UI as a download chip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct FileRef {
    /// Base name, shown on the chip.
    pub name: String,
    /// Absolute path on the server.
    pub path: String,
}

/// One hunk of a unified diff, as the CLI records it on an edit's result.
///
/// The shape is Claude Code's own: the top-level `toolUseResult.structuredPatch`
/// of the entry carrying an `Edit`/`MultiEdit`/`Write` result. `lines` holds the
/// raw diff rows, each already prefixed with `-`, `+` or a space, so a renderer
/// can colour them without re-deriving the diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct PatchHunk {
    /// First line of the hunk in the file as it was.
    pub old_start: u32,
    /// How many lines the hunk covered before the edit.
    pub old_lines: u32,
    /// First line of the hunk in the file as it now is.
    pub new_start: u32,
    /// How many lines the hunk covers after the edit.
    pub new_lines: u32,
    /// The diff rows, `-`/`+`/space prefixed.
    pub lines: Vec<String>,
}

/// A single normalized transcript entry, as the web transcript renderer expects it.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptItem {
    /// Who produced the item.
    pub role: Role,
    /// What kind of content it carries.
    pub kind: ItemKind,
    /// Body for text/thinking items; a one-line summary for tool items.
    pub text: String,
    /// Expanded content for tool items (command source, diff, full output).
    pub detail: Nullable<String>,
    /// Display name of the tool, for tool items.
    pub tool_name: Nullable<String>,
    /// Small caption: wall time, exit code, description, workdir…
    pub meta: Nullable<String>,
    /// Whether the item represents a failure.
    pub is_error: bool,
    /// Structured options for an `AskUserQuestion` that is still unanswered.
    pub question: Nullable<Vec<QuestionEntry>>,
    /// ISO-8601 timestamp from the transcript entry.
    pub timestamp: Nullable<String>,
    /// Whether the body hit one of the emergency limits.
    pub truncated: bool,
    /// Subagent id on the Task tool_use that spawned it (claude only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Background work: a `run_in_background` launch, or its completion notice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<bool>,
    /// Attached image paths on a user message (rendered as thumbnails).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<String>>,
    /// Downloadable files: non-image attachments, or files the agent produced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<FileRef>>,
    /// A tool call's own id, set on `tool_use` items (claude only).
    ///
    /// Paired with `resultOf` on the matching result. Both items stay in the
    /// stream — a renderer that merges them visually does so by id, because
    /// dropping one would move every later index and invalidate the paging
    /// window and signature the client already holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// The `tool_use` id this result answers, set on `tool_result` items.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_of: Option<String>,
    /// Diff hunks the CLI recorded for an `Edit`/`MultiEdit`/`Write` result.
    ///
    /// Absent unless the entry carried exactly one result: the field sits at the
    /// top level of the transcript entry, not inside the result block, so with
    /// several results in one entry there is no way to say which it describes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_patch: Option<Vec<PatchHunk>>,
    /// The CLI's `task_id` a background-task notification is about.
    ///
    /// Set only on the notification item. Together with the three fields below
    /// it is what lets a client put "this finished" back beside the call that
    /// started it: the notification arrives as a `user` entry minutes later and
    /// anywhere in the file, so without the ids it is a floating sentence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The `tool_use` id of the call that launched the task the notice is about.
    ///
    /// The join key to the launching item's `toolUseId`. Absent on a
    /// notification the CLI wrote without one — the "no completion record was
    /// found for the previous session" shape carries no `tool-use-id` — which
    /// is why it is optional rather than the identity of the item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_tool_use_id: Option<String>,
    /// The subagent id the notice is about, when the CLI named one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_agent_id: Option<String>,
    /// How the task ended: `completed`, `failed`, `stopped`, or whatever the
    /// CLI says next. Passed through rather than parsed into an enum.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_status: Option<String>,
    /// The CLI wrote this message itself, in the model's voice.
    ///
    /// `message.model` was `<synthetic>`: a rate-limit wall, a "Not logged in",
    /// an API error the CLI phrased as an assistant turn. It is the difference
    /// between the model saying something and the CLI apologising on its behalf,
    /// and nothing else in the entry distinguishes the two.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub synthetic: Option<bool>,
    /// The model that wrote the item, when the transcript names one.
    ///
    /// Read per item rather than per session, because both CLIs downgrade
    /// silently — a rate-limit fallback, a `turn_context` that suddenly names
    /// something smaller — and the session's own `cliChoice` then describes only
    /// its last turn. Claude supplies `message.model` on every assistant entry;
    /// Codex supplies it once per turn in a `turn_context`, which is why an item
    /// takes the newest one above it.
    ///
    /// Set only on the agent's own items (text, thinking, tool calls) — never on
    /// a user turn, a tool result, or one of remote-hand's own system lines — and
    /// never on a `<synthetic>` message, where the CLI rather than a model wrote
    /// the words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The session's agent process went into Turbo — it runs with the agent's
    /// own skip-all-permissions flag — or out of it: set only on the system
    /// line that says so. `text` says the same in English, for a client that
    /// does not read this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turbo: Option<TurboChange>,
    /// The session runs without some of the instance's extra MCP servers, and
    /// why: set only on the system line that says so. `text` says the same in
    /// English, for a client that does not read this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_notice: Option<McpNotice>,
    /// The item as its transcript wrote it, kept when the mentioned-file
    /// chips changed it: what its fingerprint hashes
    /// ([`TranscriptItem::as_transcribed`]). Never on the wire: a client reads
    /// the chips themselves.
    #[serde(skip)]
    pub(crate) transcribed: Option<Box<TranscriptItem>>,
}

/// Extra MCP servers a session runs without, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpNotice {
    /// Why the session runs without them.
    pub reason: McpNoticeReason,
    /// The servers' ids.
    pub servers: Vec<String>,
}

/// Why a session runs without some of its extra MCP servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum McpNoticeReason {
    /// The agent would not open the session with them.
    AgentRefused,
    /// They run a local command (`stdio`), which sessions are not given yet.
    StdioUnsupported,
}

impl McpNotice {
    /// The notice an ACP transcript's `mcp_notice` line `entry` records, as a
    /// system item at `timestamp`: none for a line that names no server.
    pub fn item(entry: &serde_json::Map<String, serde_json::Value>, timestamp: Option<&str>) -> Option<TranscriptItem> {
        let notice = serde_json::from_value::<McpNotice>(serde_json::Value::Object(entry.clone()))
            .ok()
            .filter(|notice| !notice.servers.is_empty())?;
        let mut item = make_item(Role::System, ItemKind::Text, &notice.english(), timestamp);
        item.mcp_notice = Some(notice);
        Some(item)
    }

    /// The notice in English, as a transcript's `text`.
    pub fn english(&self) -> String {
        let names = self.servers.join(", ");
        let (noun, them) = if self.servers.len() == 1 { ("server", "it") } else { ("servers", "them") };
        match self.reason {
            McpNoticeReason::AgentRefused => format!(
                "The agent could not start with the extra MCP {noun} {names}, so this session runs without {them}. Check {them} in Settings."
            ),
            McpNoticeReason::StdioUnsupported => format!(
                "Extra MCP servers that run a local command are not supported in sessions yet, so this session runs without {names}. A later version adds them."
            ),
        }
    }
}

/// A session's agent process going into Turbo or out of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct TurboChange {
    /// `true`: from here the process runs with the flag; `false`: without it.
    pub on: bool,
    /// The flag, as the process was given it (`--dangerously-skip-permissions`).
    pub flag: String,
    /// The agent's own mode Turbo sets with it (`auto`), when going in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// What a tool call or its result should look like on screen.
///
/// The TypeScript splits this into `ToolUseDisplay` and `ToolResultDisplay`; the
/// two differ only in which fields they happen to fill, so one struct carries
/// both here and `make_tool_item` takes it whole rather than as eight arguments.
#[derive(Debug, Clone, Default)]
pub struct ToolDisplay {
    /// Display name of the tool. A result inherits it from its call.
    pub tool_name: Option<String>,
    /// One-line summary or verdict.
    pub text: String,
    /// Small caption.
    pub meta: Option<String>,
    /// Expanded body.
    pub detail: Option<String>,
    /// Whether the tool reported a failure.
    pub is_error: bool,
}

impl ToolDisplay {
    /// A call row: the tool's name, its one-line summary, a caption and a fold.
    pub fn call(tool: impl Into<String>, text: impl Into<String>, meta: Option<String>, detail: Option<String>) -> Self {
        Self {
            tool_name: Some(tool.into()),
            text: text.into(),
            meta,
            detail,
            is_error: false,
        }
    }

    /// A result row, which inherits the tool name from the call it answers.
    pub fn result(text: impl Into<String>, meta: Option<String>, detail: Option<String>, is_error: bool) -> Self {
        Self {
            tool_name: None,
            text: text.into(),
            meta,
            detail,
            is_error,
        }
    }
}

/// Build a text/thinking item, applying the emergency clip.
pub fn make_item(role: Role, kind: ItemKind, raw_text: &str, timestamp: Option<&str>) -> TranscriptItem {
    let (text, truncated) = clip(raw_text.trim(), TEXT_LIMIT);
    TranscriptItem {
        role,
        kind,
        text,
        detail: Nullable(None),
        tool_name: Nullable(None),
        meta: Nullable(None),
        is_error: false,
        question: Nullable(None),
        timestamp: Nullable(timestamp.map(str::to_owned)),
        truncated,
        agent: None,
        background: None,
        images: None,
        files: None,
        tool_use_id: None,
        result_of: None,
        structured_patch: None,
        task_id: None,
        task_tool_use_id: None,
        task_agent_id: None,
        task_status: None,
        synthetic: None,
        model: None,
        turbo: None,
        mcp_notice: None,
        transcribed: None,
    }
}

/// Build a tool_use/tool_result item from a display description.
pub fn make_tool_item(role: Role, kind: ItemKind, display: ToolDisplay, timestamp: Option<&str>) -> TranscriptItem {
    let detail_clip = display.detail.as_deref().map(|d| clip(d, DETAIL_LIMIT));
    TranscriptItem {
        role,
        kind,
        text: strip_ansi(&display.text),
        detail: Nullable(detail_clip.as_ref().map(|(t, _)| t.clone())),
        tool_name: Nullable(display.tool_name),
        meta: Nullable(display.meta),
        is_error: display.is_error,
        question: Nullable(None),
        timestamp: Nullable(timestamp.map(str::to_owned)),
        truncated: detail_clip.map(|(_, t)| t).unwrap_or(false),
        agent: None,
        background: None,
        images: None,
        files: None,
        tool_use_id: None,
        result_of: None,
        structured_patch: None,
        task_id: None,
        task_tool_use_id: None,
        task_agent_id: None,
        task_status: None,
        synthetic: None,
        model: None,
        turbo: None,
        mcp_notice: None,
        transcribed: None,
    }
}

/// Whether a name looks like an image: the tail after its last `.`, as
/// `name.rsplit('.')` finds it, so a name with no dot is not one.
pub fn is_image_name(name: &str) -> bool {
    match name.rsplit('.').next() {
        Some(ext) if name.contains('.') => is_image_ext(ext),
        _ => false,
    }
}

/// Whether a browser would draw this file in an `<img>`.
///
/// The count of image blocks in a result is not enough on its own to name the
/// call's file as a thumbnail. `Read` answers with image blocks for a *PDF*
/// too — it rasterises the pages — and the path on that call is the `.pdf`,
/// which an `<img>` renders as a broken-image icon. That is strictly worse than
/// the `[N images]` line it replaced, so the extension has to agree before a
/// path is offered.
///
/// The extraction is `Path::extension`, which has no extension for a dotfile
/// (`.png`); the allowlist is shared with the other image sites.
pub fn is_renderable_image(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(is_image_ext)
}

/// Strip CSI escape sequences, which leak in from CLI stdout captures.
pub fn strip_ansi(text: &str) -> String {
    static ANSI: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = ANSI.get_or_init(|| regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").expect("valid ANSI pattern"));
    re.replace_all(text, "").into_owned()
}

/// Strip ANSI and cut to `limit` characters, reporting whether anything was lost.
pub fn clip(text: &str, limit: usize) -> (String, bool) {
    let text = strip_ansi(text);
    if text.chars().count() <= limit {
        return (text, false);
    }
    (text.chars().take(limit).collect(), true)
}

/// First line of `text`, ellipsised past `limit` characters.
pub fn first_line_of(text: &str, limit: usize) -> String {
    let line = text.trim_start().split('\n').next().unwrap_or("");
    if line.chars().count() > limit {
        format!("{}…", line.chars().take(limit).collect::<String>())
    } else {
        line.to_string()
    }
}

/// First line of a picked title, ellipsised the way the session list expects.
///
/// A message another session sent this one carries a `<cross-session-message
/// …>` envelope on its first line, and as a title that is the whole of it: the
/// envelope is all a list row would say. The sender's own words are taken
/// instead.
pub fn title_line(text: &str) -> String {
    first_line_of(cross_session_body(text), 120)
}

/// `text` without a leading cross-session envelope and its closing tag.
///
/// Anything that does not open with the envelope is handed back untouched, and
/// so is a line whose opening tag is never closed — the title then says what
/// the message says, envelope and all, rather than nothing.
fn cross_session_body(text: &str) -> &str {
    let rest = text.trim_start();
    let Some(rest) = rest.strip_prefix("<cross-session-message") else {
        return text;
    };
    let Some(end) = rest.find('>') else { return text };
    let body = rest[end + 1..].trim();
    body.strip_suffix("</cross-session-message>")
        .map(str::trim_end)
        .unwrap_or(body)
}

/// What an attachment suffix on a user message decomposes into.
#[derive(Debug, Default)]
pub struct AttachmentSplit {
    /// The message with the suffix removed.
    pub text: String,
    /// Attached image paths.
    pub images: Vec<String>,
    /// Attached non-image files.
    pub files: Vec<FileRef>,
}

/// The delimiter that inlines one text attachment into a tool-less claude
/// chat's prompt.
///
/// The content is what the model reads; the path names the file to the model
/// and to the transcript parser, which strips the whole block and shows the
/// file as an attachment chip. A chat has no Read tool, so this is the only
/// way a text file's bytes reach it.
pub fn chat_file_block(path: &str, content: &str) -> String {
    format!("\n\n----- BEGIN ATTACHED FILE: {path} -----\n{content}\n----- END ATTACHED FILE: {path} -----")
}

/// Remove the inlined text blocks the server wrote for exactly `files`.
///
/// The transcript parser calls this only with the paths its delivery record
/// names, so text that merely looks like a block — in any session, or in a
/// chat turn with no such attachment — is never hidden behind a chip. Each
/// path is looked for once, linearly; a block that is not there (the CLI
/// changed the text) is simply left alone.
pub fn strip_chat_file_blocks(text: &str, files: &[String]) -> String {
    let mut stripped = text.to_string();
    for path in files {
        let begin = format!("\n\n----- BEGIN ATTACHED FILE: {path} -----\n");
        let end = format!("\n----- END ATTACHED FILE: {path} -----");
        let Some(start) = stripped.find(&begin) else { continue };
        let body = start + begin.len();
        let Some(close) = stripped[body..].find(&end) else { continue };
        let finish = body + close + end.len();
        stripped.replace_range(start..finish, "");
    }
    stripped
}

/// Strip the attachment suffix from a message and classify its paths.
///
/// This is the suffix a session's CLI is given — "view with the Read tool" —
/// at the very end of the message. It is also the codex chat's file form. The
/// older "image file(s)" wording still parses.
///
/// A tool-less claude chat's inlined blocks are deliberately *not* parsed
/// here: they are stripped, and turned into chips, only when the delivery
/// record says the server wrote them into this turn (see
/// [`crate::chat_delivery`]). Parsing the text alone would let any message
/// forge a chip in every session's view.
pub fn parse_attachment_suffix(raw_text: &str) -> AttachmentSplit {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"(?s)\n\n\[\d+ attached (?:image )?file\(s\)(?: — view with the Read tool)?:\]\n((?:- .+\n?)+)$")
            .expect("valid attachment pattern")
    });
    let Some(caps) = re.captures(raw_text) else {
        return AttachmentSplit {
            text: raw_text.to_string(),
            ..Default::default()
        };
    };
    let whole = caps.get(0).expect("group 0 always present");
    let mut images = Vec::new();
    let mut files = Vec::new();
    for line in caps[1].split('\n') {
        let path = line.strip_prefix("- ").unwrap_or(line).trim();
        if path.is_empty() {
            continue;
        }
        if is_image_name(path) {
            images.push(path.to_string());
        } else {
            files.push(FileRef {
                name: Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                path: path.to_string(),
            });
        }
    }
    AttachmentSplit {
        text: raw_text[..whole.start()].to_string(),
        images,
        files,
    }
}

/// Read at most `max_bytes` from the tail of a file and return complete JSONL lines.
///
/// The transcript in the form it is on disk ([`crate::compressed`]): a
/// compressed one is decoded from its start to reach its tail, and the tail
/// kept for the next ask.
pub async fn read_tail_lines(path: &Path, max_bytes: u64) -> std::io::Result<Vec<String>> {
    let (found, mut file) = compressed::open(path).await?;
    let (buf, cut) = if compressed::is_compressed(&found) {
        compressed::tail(&found, file, max_bytes).await?
    } else {
        let size = file.metadata().await?.len();
        let start = size.saturating_sub(max_bytes);
        file.seek(std::io::SeekFrom::Start(start)).await?;
        let mut buf = Vec::with_capacity((size - start) as usize);
        file.read_to_end(&mut buf).await?;
        (buf, start > 0)
    };
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // The first line is almost certainly cut in half unless we read from 0.
    if cut && !lines.is_empty() {
        lines.remove(0);
    }
    Ok(lines.into_iter().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect())
}

/// The first chunk [`BackwardLines`] reads, and the size every fixed-window
/// tail reader in this crate uses: the common case is one read of this much.
const BACKWARD_FIRST_CHUNK: usize = 64 * 1024;
/// The ceiling the chunk size doubles to once the first one was not enough.
const BACKWARD_MAX_CHUNK: usize = 1024 * 1024;

/// Complete JSONL lines from the end of a file backwards, newest first.
///
/// A fixed-size tail window answers "what happened last" only when the last
/// interesting entry is *small*. Real Claude transcripts are not: a single
/// `tool_result` line can be 1.35 MB and a pair of `queue-operation` entries can
/// be 88 KB, so any question answered by scanning back to the first entry that
/// settles it needs a window that grows until the answer is found rather than
/// one measured in bytes.
///
/// The read policy is what keeps that affordable. The first chunk is
/// [`BACKWARD_FIRST_CHUNK`] — the same single read a 64 KiB tail costs — and
/// only a caller whose answer is *not* in it pays for a second, doubling to
/// [`BACKWARD_MAX_CHUNK`]. `budget` caps the total read; once it is spent
/// [`BackwardLines::next_line`] answers `None` and [`BackwardLines::capped`]
/// says why, so a caller can tell "the file ended" from "I stopped looking".
pub struct BackwardLines {
    file: tokio::fs::File,
    /// Offset of the earliest byte read so far; everything below is unread.
    cursor: u64,
    /// The leading fragment of the last chunk, whose start lies below `cursor`.
    pending: Vec<u8>,
    /// Complete lines from the last chunk, newest first, not yet handed out.
    ready: Vec<String>,
    /// Total bytes read, against `budget`.
    scanned: u64,
    budget: u64,
    /// Set when `budget` ran out with the file not fully read.
    capped: bool,
    step: usize,
}

impl BackwardLines {
    /// Open `path` for backwards reading, reading at most `budget` bytes.
    pub async fn open(path: &Path, budget: u64) -> std::io::Result<Self> {
        Self::open_until(path, u64::MAX, budget).await
    }

    /// [`BackwardLines::open`], from `end` back rather than from the end the
    /// file has when it is opened: a caller that measured the file reads what
    /// it measured, not also what was appended since — which would push the
    /// start of its budget past what it meant to read.
    pub async fn open_until(path: &Path, end: u64, budget: u64) -> std::io::Result<Self> {
        let file = tokio::fs::File::open(path).await?;
        let size = file.metadata().await?.len().min(end);
        Ok(Self {
            file,
            cursor: size,
            pending: Vec::new(),
            ready: Vec::new(),
            scanned: 0,
            budget,
            capped: false,
            step: BACKWARD_FIRST_CHUNK,
        })
    }

    /// Whether the walk stopped at its byte budget rather than at the file's start.
    pub fn capped(&self) -> bool {
        self.capped
    }

    /// How many bytes have been read so far.
    pub fn scanned(&self) -> u64 {
        self.scanned
    }

    /// The next line back from the end, without its terminator.
    ///
    /// `None` means either the start of the file or the budget; ask
    /// [`BackwardLines::capped`] which. Blank lines are skipped, matching
    /// [`read_tail_lines`].
    pub async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        loop {
            if let Some(line) = self.ready.pop() {
                return Ok(Some(line));
            }
            if self.cursor == 0 {
                // The last thing left is the file's first line, which is whole.
                let first = std::mem::take(&mut self.pending);
                if first.iter().any(|byte| !byte.is_ascii_whitespace()) {
                    return Ok(Some(String::from_utf8_lossy(&first).into_owned()));
                }
                return Ok(None);
            }
            if self.scanned >= self.budget {
                self.capped = true;
                return Ok(None);
            }
            self.read_chunk().await?;
        }
    }

    /// Read one more chunk below `cursor` and split it into lines.
    async fn read_chunk(&mut self) -> std::io::Result<()> {
        let step = self.step.min(usize::try_from(self.budget - self.scanned).unwrap_or(usize::MAX)).max(1);
        let start = self.cursor.saturating_sub(step as u64);
        let len = (self.cursor - start) as usize;
        self.file.seek(std::io::SeekFrom::Start(start)).await?;
        let mut buf = vec![0u8; len];
        self.file.read_exact(&mut buf).await?;
        self.cursor = start;
        self.scanned += len as u64;
        self.step = self.step.saturating_mul(2).min(BACKWARD_MAX_CHUNK);

        // The fragment held from last time completes the chunk's final line: it
        // ran up to a newline that was consumed when that chunk was split.
        buf.append(&mut self.pending);
        let mut parts = buf.split(|byte| *byte == b'\n');
        // The first piece starts below `start`, so it is only whole at offset 0.
        let parts_head = parts.next().unwrap_or_default().to_vec();
        // The rest are kept in file order: `next_line` pops from the end, the
        // newest of them. The fragment is held back — at offset 0 it is the
        // file's own first line and `next_line` yields it last of all.
        self.ready = parts
            .filter(|part| part.iter().any(|byte| !byte.is_ascii_whitespace()))
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect();
        self.pending = parts_head;
        Ok(())
    }
}

/// Read at most `max_bytes` from the head of a file and return complete JSONL lines.
///
/// The transcript in the form it is on disk ([`crate::compressed`]): a
/// compressed one is decoded only as far as that.
pub async fn read_head_lines(path: &Path, max_bytes: usize) -> std::io::Result<Vec<String>> {
    let mut buf = Vec::new();
    compressed::open_text(path, compressed::PART_READ)
        .await?
        .take(max_bytes as u64)
        .read_to_end(&mut buf)
        .await?;
    let read = buf.len();
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // Drop the final partial line unless we read the whole file.
    if read == max_bytes {
        lines.pop();
    }
    Ok(lines.into_iter().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect())
}

/// A JSONL reader that decodes lossily, so bad bytes cost one line, not the file.
///
/// [`tokio::io::AsyncBufReadExt::lines`] answers `Err(InvalidData)` for a line
/// that is not valid UTF-8, and every caller propagates that with `?` — so a
/// single stray byte anywhere in a transcript abandons the rest of the walk and
/// blanks the session. Reading raw bytes and decoding each line with
/// [`String::from_utf8_lossy`] is what [`read_tail_lines`] and
/// [`read_head_lines`] already do; this is the streaming form of it, for files
/// far too large to hold in memory.
///
/// Only a genuine I/O error is still an error.
pub struct LossyLines<R> {
    reader: R,
    buffer: Vec<u8>,
}

impl LossyLines<Box<dyn tokio::io::AsyncBufRead + Send + Unpin>> {
    /// Open `path` for line-by-line lossy reading, in the form it is on disk:
    /// a compressed transcript ([`crate::compressed`]) as the text it decodes
    /// to.
    ///
    /// A plain one is read [`compressed::WHOLE_READ`] at a time: what reads a
    /// transcript line by line reads all of it, and a long one read 8 KiB at a
    /// time spent most of its parse waiting on the reads.
    pub async fn open(path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            reader: compressed::open_text(path, compressed::WHOLE_READ).await?,
            buffer: Vec::new(),
        })
    }
}

impl<R: tokio::io::AsyncBufRead + Unpin> LossyLines<R> {
    /// The next line without its terminator, or `None` at end of file.
    pub async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        use tokio::io::AsyncBufReadExt;

        self.buffer.clear();
        if self.reader.read_until(b'\n', &mut self.buffer).await? == 0 {
            return Ok(None);
        }
        Ok(Some(line_text(&self.buffer)))
    }
}

/// A line as read, its terminator included if it has one, as text: without
/// the terminator, and decoded lossily ([`LossyLines`]).
pub(crate) fn line_text(raw: &[u8]) -> String {
    let mut end = raw.len();
    if end > 0 && raw[end - 1] == b'\n' {
        end -= 1;
    }
    // A file written on Windows keeps the carriage return out of the JSON.
    if end > 0 && raw[end - 1] == b'\r' {
        end -= 1;
    }
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

/// A finite JSON number, or zero — Node's `typeof v === "number" && isFinite(v)`.
pub fn num(value: Option<&serde_json::Value>) -> f64 {
    value.and_then(serde_json::Value::as_f64).filter(|n| n.is_finite()).unwrap_or(0.0)
}

/// UTC calendar day of an entry's `timestamp`, or `None` when it has none.
pub fn date_of(entry: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    entry
        .get("timestamp")
        .and_then(serde_json::Value::as_str)
        .and_then(|ts| ts.get(..10))
        .map(str::to_owned)
}

/// Whether `path` names a JSONL file.
pub fn is_jsonl(path: &Path) -> bool {
    path.file_name().map(|name| name.to_string_lossy().ends_with(".jsonl")).unwrap_or(false)
}

/// Parse one JSONL line into an object, or `None` for anything else.
///
/// Unparseable lines are skipped rather than failing the transcript: a
/// half-written tail line is normal while a CLI is mid-write.
pub fn try_parse(line: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    match serde_json::from_str::<serde_json::Value>(line) {
        Ok(serde_json::Value::Object(map)) => Some(map),
        _ => None,
    }
}

impl TranscriptItem {
    /// A user's text as one item, with the CLI's attachment suffix turned into
    /// the image thumbnails and file chips it names.
    ///
    /// Both CLIs append the same suffix to a message that carried files, and the
    /// paths in it are the only record of what was attached.
    pub fn user_text(raw_text: &str, timestamp: Option<&str>) -> Self {
        let split = parse_attachment_suffix(raw_text);
        let mut item = make_item(Role::User, ItemKind::Text, &split.text, timestamp);
        if !split.images.is_empty() {
            item.images = Some(split.images);
        }
        if !split.files.is_empty() {
            item.files = Some(split.files);
        }
        item
    }
}

/// A map whose entries are dropped wholesale when it reaches a cap.
///
/// An LRU needs a second structure to maintain, and being wrong here only costs
/// a lookup that falls through to the durable tier or a re-read.
pub struct BoundedMap<K, V> {
    entries: std::sync::Mutex<std::collections::HashMap<K, V>>,
    max: usize,
}

impl<K: std::hash::Hash + Eq, V> BoundedMap<K, V> {
    /// A map that empties itself once it holds `max` entries.
    pub fn new(max: usize) -> Self {
        Self {
            entries: std::sync::Mutex::new(std::collections::HashMap::new()),
            max,
        }
    }

    /// The value held for `key`, when there is one.
    pub fn get<Q>(&self, key: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
        V: Clone,
    {
        self.entries.lock().expect("bounded map poisoned").get(key).cloned()
    }

    /// Hold `value` for `key`.
    ///
    /// At the cap the whole map is emptied first — unless `key` is already in
    /// it: refreshing an entry already held must never trigger the clear, or a
    /// list of live rows would empty the map on every refresh and never hit it
    /// again.
    pub fn insert(&self, key: K, value: V) {
        let mut entries = self.entries.lock().expect("bounded map poisoned");
        if entries.len() >= self.max && !entries.contains_key(&key) {
            entries.clear();
        }
        entries.insert(key, value);
    }

    /// How many entries are held. Tests and observability only.
    pub fn len(&self) -> usize {
        self.entries.lock().expect("bounded map poisoned").len()
    }

    /// Forget every entry. Tests only: the restart a real near tier would see.
    pub fn clear(&self) {
        self.entries.lock().expect("bounded map poisoned").clear();
    }
}

/// A bounded, process-local cache of a value derived from a file, invalidated
/// by the file's mtime and size.
///
/// The near tier in front of [`crate::index`]: a hit is a map lookup, and a
/// miss falls through to the durable answer or a re-read. Both CLIs build their
/// list rows this way, and both check the same two fields because those are
/// what the durable tier's watermark is made of.
pub struct FileCache<T> {
    entries: BoundedMap<PathBuf, (f64, u64, T)>,
}

impl<T: Clone> FileCache<T> {
    /// A cache holding at most `max` files' answers.
    pub fn new(max: usize) -> Self {
        Self {
            entries: BoundedMap::new(max),
        }
    }

    /// The value remembered for `path`, when it was read at this mtime and size.
    pub fn get(&self, path: &Path, mtime: f64, size: u64) -> Option<T> {
        let (cached_mtime, cached_size, value) = self.entries.get(path)?;
        (cached_mtime == mtime && cached_size == size).then_some(value)
    }

    /// Hold `value` for `path`, read at this mtime and size.
    pub fn put(&self, path: &Path, mtime: f64, size: u64, value: T) {
        self.entries.insert(path.to_path_buf(), (mtime, size, value));
    }

    /// Forget every file. Tests only: the restart a real near tier would see.
    pub fn clear(&self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cross-session envelope is not what a title is for: the sender's words
    /// are. The envelope spans lines, so a title taken off the first line alone
    /// would read `<cross-session-message from="uds:/tmp/droppen-ff.sock"
    /// from-name="droppen-ff" from-mode="prompting">` and nothing else.
    #[test]
    fn a_cross_session_envelope_is_taken_off_a_title() {
        let text = "<cross-session-message from=\"uds:/tmp/droppen-ff.sock\" from-name=\"droppen-ff\" from-mode=\"prompting\">\n\nThe cursor argument is agreed; keep the row blocked.\n</cross-session-message>";
        assert_eq!(title_line(text), "The cursor argument is agreed; keep the row blocked.");

        let bus = "<cross-session-message from=\"acp/sess-1\" from-name=\"agy: Fix auth\" hop=\"1\">\n\nPlease inspect the failing middleware test.\n</cross-session-message>";
        assert_eq!(title_line(bus), "Please inspect the failing middleware test.");
    }

    #[test]
    fn an_envelope_without_its_closing_tag_still_loses_its_opening_one() {
        let text = "<cross-session-message from-name=\"droppen-ff\">\n\nRun the soak again.";
        assert_eq!(title_line(text), "Run the soak again.");
    }

    #[test]
    fn a_title_that_is_not_an_envelope_is_untouched() {
        assert_eq!(title_line("Fix the relay timeout"), "Fix the relay timeout");
        // An unclosed opening tag leaves the message as it is rather than
        // swallowing it.
        let tag_only = "<cross-session-message from-name=\"droppen-ff\"";
        assert_eq!(title_line(tag_only), tag_only);
    }

    /// A path's extension, not its name's tail: `.png` is a dotfile.
    #[test]
    fn a_dotfile_is_not_a_renderable_image() {
        assert!(is_renderable_image(Path::new("photo.png")));
        assert!(is_renderable_image(Path::new("photo.PNG")));
        assert!(!is_renderable_image(Path::new(".png")), "Path::extension has none for a dotfile");
        assert!(!is_renderable_image(Path::new("notes.txt")));
    }

    async fn backwards(bytes: &[u8], budget: u64) -> (Vec<String>, bool) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("f.jsonl");
        tokio::fs::write(&path, bytes).await.expect("write");
        let mut scan = BackwardLines::open(&path, budget).await.expect("open");
        let mut lines = Vec::new();
        while let Some(line) = scan.next_line().await.expect("read") {
            lines.push(line);
        }
        (lines, scan.capped())
    }

    /// The chunk boundary is the whole risk: a line the reader met in halves has
    /// to come back out in one piece, in the right place in the order.
    #[tokio::test]
    async fn backward_lines_reassemble_across_chunks_newest_first() {
        // Each line is far bigger than the first chunk, so every one of them is
        // split by the reader and rejoined from two reads.
        let body: String = (0..4).map(|n| format!("{}{n}\n", "x".repeat(200_000))).collect();
        let (lines, capped) = backwards(body.as_bytes(), u64::MAX).await;
        assert!(!capped, "the whole file fits in an unbounded budget");
        assert_eq!(lines.len(), 4);
        for (index, line) in lines.iter().enumerate() {
            assert_eq!(line.len(), 200_001, "line {index} came back whole");
            assert!(line.ends_with(&(3 - index).to_string()), "newest first");
        }
    }

    #[tokio::test]
    async fn backward_lines_handle_the_small_and_the_empty() {
        let (lines, _) = backwards(b"a\nb\nc", u64::MAX).await;
        assert_eq!(lines, vec!["c", "b", "a"], "an unterminated last line still counts");

        let (lines, _) = backwards(b"only\n", u64::MAX).await;
        assert_eq!(lines, vec!["only"]);

        let (lines, capped) = backwards(b"", u64::MAX).await;
        assert!(lines.is_empty() && !capped, "an empty file is not a capped one");

        let (lines, _) = backwards(b"a\n\n\nb\n", u64::MAX).await;
        assert_eq!(lines, vec!["b", "a"], "blank lines are skipped like the tail reader's");
    }

    /// The transcript splitter's extraction is the tail after the last dot.
    #[test]
    fn an_image_name_keeps_its_own_extraction() {
        assert!(is_image_name("photo.PNG"));
        assert!(is_image_name("dir/photo.png"));
        assert!(is_image_name(".png"), "the tail after the last dot is png");
        // No dot: not an image here. (The upload route extracts differently and
        // does count a name that is only an extension.)
        assert!(!is_image_name("png"));
        // A trailing separator, or `/.`, leaves a tail that is not an extension.
        assert!(!is_image_name("dir/"));
        assert!(!is_image_name("dir/."));
    }

    /// A recorded inlined block is the one thing the transcript strips; the
    /// user's own words are what is left.
    #[test]
    fn a_recorded_inline_block_is_stripped_from_the_message() {
        let prompt = format!(
            "what is this?{}{}",
            chat_file_block("/uploads/u/notes.txt", "line one\nline two"),
            chat_file_block("/uploads/u/list.md", "- a\n- b")
        );
        let files = vec!["/uploads/u/notes.txt".to_string(), "/uploads/u/list.md".to_string()];
        assert_eq!(strip_chat_file_blocks(&prompt, &files), "what is this?");
    }

    /// The session suffix is still the session suffix: a reader with a Read
    /// tool is unchanged.
    #[test]
    fn a_session_suffix_still_classifies_images_and_files() {
        let prompt = "look\n\n[2 attached file(s) — view with the Read tool:]\n- /u/a.png\n- /u/notes.txt";
        let split = parse_attachment_suffix(prompt);
        assert_eq!(split.text, "look");
        assert_eq!(split.images, ["/u/a.png"]);
        assert_eq!(split.files[0].path, "/u/notes.txt");
    }

    /// Text alone never becomes a chip, and only the paths the delivery record
    /// names are stripped: a forged block in any message stays visible.
    #[test]
    fn only_recorded_blocks_are_stripped_and_text_never_infers_a_chip() {
        let forged = "hi\n\n----- BEGIN ATTACHED FILE: /u/a.txt -----\nbody\n----- END ATTACHED FILE: /u/a.txt -----";
        let split = parse_attachment_suffix(forged);
        assert_eq!(split.text, forged);
        assert!(split.files.is_empty(), "no chip from text alone");
        assert_eq!(
            strip_chat_file_blocks(forged, &["/u/other.txt".to_string()]),
            forged,
            "an unrecorded path is left alone"
        );
        assert_eq!(strip_chat_file_blocks(forged, &["/u/a.txt".to_string()]), "hi");
    }

    /// The old chat parser sliced at byte 2 of every message; a leading CJK or
    /// emoji character is not a character boundary there.
    #[test]
    fn a_leading_multibyte_message_parses_without_panicking() {
        for text in [
            "所以结论呢我们应该怎么办",
            "😀 emoji first",
            "a你好世界 mixed",
            "日本語のメッセージです、これはテストです",
        ] {
            let split = parse_attachment_suffix(text);
            assert_eq!(split.text, text);
            assert!(split.files.is_empty());
        }
    }

    /// Opener-heavy text is scanned once, not from every opener.
    #[test]
    fn opener_heavy_text_parses_within_a_time_bound() {
        let text = "----- BEGIN ATTACHED FILE: /u/a.txt -----\n".repeat(8_000);
        assert!(text.len() > 300_000);
        let started = std::time::Instant::now();
        let split = parse_attachment_suffix(&text);
        assert_eq!(split.text, text);
        assert!(split.files.is_empty());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "300 KB took {:?}",
            started.elapsed()
        );
    }

    /// The head, the tail and the whole of a compressed transcript, read by its
    /// plain name, are the lines its plain form gives, cut where the plain
    /// form's are cut.
    #[tokio::test]
    async fn a_compressed_transcript_reads_as_its_plain_form() {
        let dir = tempfile::tempdir().expect("tempdir");
        let plain = dir.path().join("plain.jsonl");
        let body: String = (0..3_000)
            .map(|n| format!("{{\"n\":{n},\"pad\":\"{}\"}}\n", "z".repeat(n % 50)))
            .collect();
        std::fs::write(&plain, &body).expect("plain");
        // Only the compressed form is on disk; it is named as the plain one.
        let compressed = dir.path().join("rollout-1-a.jsonl");
        std::fs::write(compressed::compressed_path(&compressed), compressed::compress(body.as_bytes())).expect("zst");

        // In an order that has the kept tail answer some asks and not others.
        for budget in [1_000u64, 64 * 1024, 1_000, 10 * 1024 * 1024, 64 * 1024] {
            assert_eq!(
                read_tail_lines(&compressed, budget).await.expect("tail"),
                read_tail_lines(&plain, budget).await.expect("tail"),
                "a tail of {budget} bytes"
            );
            let budget = budget as usize;
            assert_eq!(
                read_head_lines(&compressed, budget).await.expect("head"),
                read_head_lines(&plain, budget).await.expect("head"),
                "a head of {budget} bytes"
            );
        }

        async fn all(path: &Path) -> Vec<String> {
            let mut lines = LossyLines::open(path).await.expect("open");
            let mut all = Vec::new();
            while let Some(line) = lines.next_line().await.expect("line") {
                all.push(line);
            }
            all
        }
        assert_eq!(all(&compressed).await, all(&plain).await);
    }

    /// The budget stops the walk without pretending the file ended.
    #[tokio::test]
    async fn backward_lines_report_a_spent_budget() {
        let body: String = (0..40).map(|n| format!("{}{n}\n", "y".repeat(50_000))).collect();
        let (lines, capped) = backwards(body.as_bytes(), 200_000).await;
        assert!(capped, "the file is 2 MB and the budget was 200 KB");
        assert!(!lines.is_empty() && lines.len() < 40, "some of the tail, not all of the file");
        assert!(lines[0].ends_with("39"), "and it started from the end");
    }
}
