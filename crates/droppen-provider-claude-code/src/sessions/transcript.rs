//! Claude JSONL -> normalized transcript items.
//!
//! Port of `parseClaudeTranscript` in the former TypeScript server's
//! `claude.ts`. The parse is deliberately tolerant: every line goes through
//! `serde_json::Value`, so an unknown block type is skipped rather than failing
//! the file, and a line that does not parse at all (a half-written tail while
//! the CLI is mid-write) is ignored exactly as the TypeScript does.
//!
//! A parse can go on from an earlier one rather than read the file from its
//! start ([`Resumable::resume`]): it keeps what reading an entry needs of the
//! entries before it (`ClaudeParse`), reads only the lines appended since,
//! and says how far back it changed an item it had made
//! ([`Resumed::changed_from`]). Whatever it went on from, the items are the
//! ones a parse from the start would make; the tests in
//! `transcript_resume_tests` hold it to that.

use std::any::Any;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

use droppen_sessions::chat_delivery::{ChatDeliveries, DeliveredAttachments};
use droppen_sessions::item_log::ItemLog;
use droppen_sessions::mentions::Mentions;
use droppen_sessions::resume::{Resumable, ResumableLines, Resumed};
use droppen_sessions::sidecars::{AgentEntry, SubagentMeta, Subagents};
use droppen_sessions::{chats_cwd, Source};
use super::claude::tool_display::{display_claude_tool_result, display_claude_tool_use};
use droppen_sessions::tool_display::{extract_questions, shorten_tool_name};
use droppen_sessions::util::{
    clip, is_renderable_image, make_item, make_tool_item, try_parse, ItemKind, PatchHunk, Role, ToolDisplay, TranscriptItem, DETAIL_LIMIT,
};
use droppen_http::openapi_ext::Nullable;

type Json = Map<String, Value>;

/// Content blocks of a `message`, normalizing the string shorthand.
pub fn content_blocks(message: Option<&Value>) -> Vec<Json> {
    let Some(Value::Object(message)) = message else { return vec![] };
    match message.get("content") {
        Some(Value::String(text)) => {
            let mut block = Map::new();
            block.insert("type".into(), Value::String("text".into()));
            block.insert("text".into(), Value::String(text.clone()));
            vec![block]
        }
        Some(Value::Array(blocks)) => blocks.iter().filter_map(Value::as_object).cloned().collect(),
        _ => vec![],
    }
}

/// The text a block carries, following the `text` / `content` shapes Claude emits.
pub fn block_text(block: &Json) -> String {
    if let Some(text) = block.get("text").and_then(Value::as_str) {
        return text.to_string();
    }
    match block.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|part| part.as_object().and_then(|p| p.get("text")).and_then(Value::as_str).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn tag_value(text: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)?;
    let value = text[start..start + end].trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// A background task (background bash, async agent) finished.
///
/// The payload is a `<task-notification>` envelope: routing metadata — the ids
/// that say *which* task, where its output went — wrapped around a `<summary>`
/// and the child's whole final report in `<result>`.
///
/// Both halves are kept, in different places. The ids become fields, because
/// stripping them (which is what this used to do) left the notice unable to
/// point at anything: it arrives as a plain `user` entry minutes after the call
/// it answers, so without `taskToolUseId` a client cannot put "this finished"
/// back beside the launch that started it, and the completion of every async
/// agent read as a sentence from nowhere. The report becomes `detail`, so the
/// row itself stays one line — these bodies run to twenty thousand characters
/// of Markdown tables — and a reader can open it.
fn task_notification_item(text: &str, timestamp: Option<&str>) -> TranscriptItem {
    static ROUTING: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static ENVELOPE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static BLANKS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let routing = ROUTING.get_or_init(|| {
        regex::Regex::new(r"(?s)<(usage|task-id|tool-use-id|prompt-id|agent-id|output-file|note|status|summary)>.*?</(?:usage|task-id|tool-use-id|prompt-id|agent-id|output-file|note|status|summary)>")
            .expect("valid routing pattern")
    });
    let envelope = ENVELOPE.get_or_init(|| regex::Regex::new(r"</?(?:task-notification|result|task|output)>").expect("valid envelope pattern"));
    let blanks = BLANKS.get_or_init(|| regex::Regex::new(r"\n{3,}").expect("valid blank-run pattern"));

    let status = tag_value(text, "status");
    let summary = tag_value(text, "summary");
    let result = tag_value(text, "result");
    let headline = summary.unwrap_or_else(|| "background task finished".to_string());
    let label = match status.as_deref() {
        Some(status) if status != "completed" => format!("{headline} · {status}"),
        _ => headline,
    };
    let body = result.unwrap_or_else(|| {
        // Unknown shape: keep everything except the routing metadata rather than drop it.
        let stripped = routing.replace_all(text, "");
        let stripped = envelope.replace_all(&stripped, "");
        blanks.replace_all(&stripped, "\n\n").trim().to_string()
    });
    let mut item = make_tool_item(
        Role::System,
        ItemKind::Text,
        ToolDisplay {
            text: format!("⏱ {label}"),
            detail: (!body.is_empty()).then_some(body),
            ..ToolDisplay::default()
        },
        timestamp,
    );
    item.background = Some(true);
    item.task_id = tag_value(text, "task-id");
    item.task_tool_use_id = tag_value(text, "tool-use-id");
    item.task_agent_id = tag_value(text, "agent-id");
    item.task_status = status;
    item
}

/// A report another agent handed back to this session.
///
/// It reaches the CLI through the same queue a person's mid-turn message does —
/// a `queued_command` attachment with `commandMode: "prompt"` — so the mode
/// alone cannot tell them apart, and every subagent hand-back rendered as a
/// bubble the user had typed. What does tell them apart is the attachment's
/// `origin.kind: "peer"` (it also carries `isMeta: true`) and the
/// `<agent-message from="…">` envelope around the text. It becomes a quiet
/// system row, like a task notification: one line naming the sender, the
/// report itself as `detail`, which the harness indents by two spaces under a
/// fixed preamble that ends in "The report follows:".
fn peer_message_item(text: &str, from: Option<&str>, timestamp: Option<&str>) -> TranscriptItem {
    static FROM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static ENVELOPE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let from_attr = FROM.get_or_init(|| regex::Regex::new(r#"^\s*<agent-message\s+from="([^"]+)""#).expect("valid from pattern"));
    let envelope =
        ENVELOPE.get_or_init(|| regex::Regex::new(r"(?s)^\s*<agent-message[^>]*>\n?|\n?</agent-message>\s*$").expect("valid envelope pattern"));

    let sender = from
        .map(str::to_string)
        .or_else(|| from_attr.captures(text).map(|caps| caps[1].to_string()));
    let inner = envelope.replace_all(text, "").to_string();
    let hand_back = inner.trim_start().starts_with("[Subagent hand-back]");
    let body = match inner.find("The report follows:") {
        Some(at) if hand_back => {
            let after = &inner[at + "The report follows:".len()..];
            after
                .trim_start_matches('\n')
                .lines()
                .map(|line| line.strip_prefix("  ").unwrap_or(line))
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string()
        }
        _ => inner.trim().to_string(),
    };
    let headline = if hand_back { "subagent report" } else { "message from another agent" };
    let label = match sender.as_deref() {
        Some(sender) => format!("↩ {headline} · {sender}"),
        None => format!("↩ {headline}"),
    };
    let mut item = make_tool_item(
        Role::System,
        ItemKind::Text,
        ToolDisplay {
            text: label,
            detail: (!body.is_empty()).then_some(body),
            ..ToolDisplay::default()
        },
        timestamp,
    );
    item.background = Some(true);
    item.task_agent_id = sender;
    item
}

/// The CLI dropped the conversation and replaced it with a summary.
///
/// The boundary entry is the only thing in the file that says a compact
/// happened — the summary that follows it is an ordinary-looking `user` entry —
/// so it becomes an item of its own and [`attach_compact_summary`] hangs the
/// summary off it rather than letting it render as a turn the user never typed.
fn compact_boundary_item(entry: &Json, timestamp: Option<&str>) -> TranscriptItem {
    let label = entry
        .get("content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|content| !content.is_empty())
        .unwrap_or("Conversation compacted");
    let meta = entry.get("compactMetadata").and_then(Value::as_object).map(|metadata| {
        let trigger = metadata.get("trigger").and_then(Value::as_str).unwrap_or("compacted");
        let tokens = |key: &str| metadata.get(key).and_then(Value::as_u64);
        match (tokens("preTokens"), tokens("postTokens")) {
            (Some(before), Some(after)) => format!("{trigger} · {before} → {after} tokens"),
            _ => trigger.to_string(),
        }
    });
    make_tool_item(
        Role::System,
        ItemKind::Compact,
        ToolDisplay {
            text: label.to_string(),
            meta,
            ..ToolDisplay::default()
        },
        timestamp,
    )
}

/// The turn moved to another model mid-flight.
///
/// Claude Code writes it as a content block of its own —
/// `{"type":"fallback","from":{"model":…},"to":{"model":…}}` — carrying no text,
/// which is why the block whitelist dropped it: in `9e3ca634` one such block at
/// line 4508 is the entire record of the next hundred and five answers coming
/// from `claude-opus-4-8` instead of the model that was asked for. A quiet
/// system line is the smallest thing that makes it visible.
fn model_fallback_item(block: &Json, timestamp: Option<&str>) -> TranscriptItem {
    let model = |key: &str| {
        block
            .get(key)
            .and_then(Value::as_object)
            .and_then(|side| side.get("model"))
            .and_then(Value::as_str)
    };
    let text = match (model("from"), model("to")) {
        (Some(from), Some(to)) => format!("model fallback: {from} → {to}"),
        (None, Some(to)) => format!("model fallback: → {to}"),
        (Some(from), None) => format!("model fallback: {from} → ?"),
        (None, None) => "model fallback".to_string(),
    };
    make_item(Role::System, ItemKind::Text, &text, timestamp)
}

/// A timestamp that cannot be earlier than the item before it.
///
/// The CLI stamps a `compact_boundary` with the moment it *decided* to compact,
/// not the moment it wrote the entry, and the two are minutes apart: in
/// `76f842ae` the boundary is 135 seconds behind the entry directly above it,
/// and `9e3ca634` has seven such inversions. Every renderer that groups items by
/// time — bubbles, day separators, "n minutes later" captions — reads that as the
/// conversation running backwards. Clamping costs the boundary nothing, since it
/// marks a seam rather than an event with a duration, and keeps the stream
/// monotonic for everyone downstream.
///
/// Only compares timestamps written the same way (UTC, `Z`-suffixed), which is
/// the only shape Claude Code writes; anything else is left exactly as it came.
fn clamped_timestamp(items: &ItemLog, timestamp: Option<&str>) -> Option<String> {
    let utc = |value: &str| value.ends_with('Z');
    let previous = items.items().iter().rev().find_map(|item| item.timestamp.as_ref()).filter(|value| utc(value));
    match (timestamp, previous) {
        (Some(now), Some(before)) if utc(now) && now < before.as_str() => Some(before.clone()),
        (now, _) => now.map(str::to_owned),
    }
}

/// Fold a compact summary into the boundary entry it belongs to.
///
/// The two are separate entries and the summary carries no marker in its own
/// content, so on its own it is indistinguishable from a message the user
/// typed — which is how a compact used to arrive as an unexplained wall of
/// English. Falls back to a boundary of its own when the real one is not in
/// this window, because dropping it would lose the summary entirely.
fn attach_compact_summary(items: &mut ItemLog, summary: &str, timestamp: Option<&str>) -> Option<TranscriptItem> {
    if items.attach_detail(ItemKind::Compact, summary) {
        return None;
    }
    Some(make_tool_item(
        Role::System,
        ItemKind::Compact,
        ToolDisplay {
            text: "Conversation compacted".to_string(),
            detail: Some(summary.to_string()),
            ..ToolDisplay::default()
        },
        timestamp,
    ))
}

/// Fold a CLI's follow-up entry onto the item it answers.
trait AttachDetailExt {
    /// Hang `body` on the last item when it is an unanswered `kind` chip, and
    /// report whether it was folded so the caller can supply its own fallback.
    ///
    /// A CLI writes the summary or the output as an entry of its own, right
    /// after the line it answers. Folded there it reads as one event; a separate
    /// item would put the text on a row that never says what it belongs to.
    fn attach_detail(&mut self, kind: ItemKind, body: &str) -> bool;
}

impl AttachDetailExt for ItemLog {
    // Looked at before it is touched: only an item the body lands on counts
    // as changed.
    fn attach_detail(&mut self, kind: ItemKind, body: &str) -> bool {
        if self.last().is_none_or(|last| last.kind != kind || last.detail.0.is_some()) {
            return false;
        }
        let (detail, truncated) = clip(body.trim(), DETAIL_LIMIT);
        let Some(last) = self.last_mut() else { return false };
        last.detail = Nullable(Some(detail));
        last.truncated = truncated;
        true
    }
}

/// What one text block of a `user` entry turned into.
enum UserLine {
    /// A finished item, ready to append. Boxed because it dwarfs the other
    /// variant, and every user text block goes through this type.
    Item(Box<TranscriptItem>),
    /// `<local-command-stdout>`: the output of the command entry before it,
    /// which the CLI writes as a separate entry of its own.
    CommandOutput(String),
}

/// Hang a command's output off the command it answers.
///
/// Two items would put the output on a row that never says which command
/// printed it; folded into the command's own chip it reads as one event.
/// `failed` marks stderr: a `/compact` that hit a wall has to look like one,
/// not like a command whose answer happened to be the error sentence.
fn attach_command_output(items: &mut ItemLog, body: &str, failed: bool, timestamp: Option<&str>) -> Option<TranscriptItem> {
    if items.attach_detail(ItemKind::Command, body) {
        if failed {
            if let Some(last) = items.last_mut() {
                last.is_error = true;
            }
        }
        return None;
    }
    // Output whose command fell outside this window still has to show up.
    let mut item = make_item(Role::System, ItemKind::Text, body, timestamp);
    item.is_error = failed;
    Some(item)
}

/// The text of a `system` `local_command` entry, and whether it is stderr.
///
/// The CLI answers a local command this way — `/compact` above all, whose
/// failure it writes as `<local-command-stderr>`. stdout is the command's own
/// answer; stderr is why it did nothing, and both belong on the command's chip.
fn local_command_output(content: &str) -> Option<(String, bool)> {
    static STDOUT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static STDERR: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let stdout = STDOUT.get_or_init(|| {
        regex::Regex::new(r"(?s)^<local-command-stdout>(.*?)</local-command-stdout>\s*$").expect("valid stdout pattern")
    });
    let stderr = STDERR.get_or_init(|| {
        regex::Regex::new(r"(?s)^<local-command-stderr>(.*?)</local-command-stderr>\s*$").expect("valid stderr pattern")
    });
    let text = content.trim();
    if let Some(caps) = stdout.captures(text) {
        let body = caps[1].trim();
        return (!body.is_empty()).then(|| (body.to_string(), false));
    }
    let caps = stderr.captures(text)?;
    let body = caps[1].trim();
    (!body.is_empty()).then(|| (body.to_string(), true))
}

/// The text of a message that was sitting in the CLI's input queue.
///
/// `prompt` is either a bare string or the block list of a user message, and a
/// block list may carry inline base64 images beside the text. Only the text
/// blocks are joined: the images are megabytes of data URI that no transcript
/// row could show, and the CLI already writes an `[Image #N]` marker into the
/// text block for each one, so nothing the reader can see is lost.
fn queued_prompt_text(attachment: &Json) -> Option<String> {
    match attachment.get("prompt")? {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => Some(
            blocks
                .iter()
                .filter_map(Value::as_object)
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .map(block_text)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

/// Whether a `queued_command` prompt block list carried native `image` or
/// `document` blocks.
fn queued_prompt_has_media(attachment: &Json) -> bool {
    attachment
        .get("prompt")
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks.iter().filter_map(Value::as_object).any(|block| {
                matches!(block.get("type").and_then(Value::as_str), Some("image" | "document"))
            })
        })
}

/// The message a `queued_command` attachment carries, when it is somebody's.
///
/// The CLI's input queue holds the user's steers, slash commands, its own task
/// notifications, and other agents' hand-backs. The notifications are the one
/// thing that must stay invisible; everything else is a message.
struct QueuedMessage {
    /// The message text, with the inline base64 images dropped (the CLI's
    /// `[Image #N]` markers remain).
    text: String,
    /// Whether the prompt carried native `image` or `document` content blocks.
    has_media: bool,
    /// The `from` of a peer origin, when another agent wrote it. `Some(None)`
    /// is a peer that did not name itself; `None` is the user.
    peer_from: Option<Option<String>>,
}

impl QueuedMessage {
    /// Read the message `entry` carries, when it is a `queued_command` that is
    /// somebody's rather than the CLI's own bookkeeping.
    fn from_entry(entry: &Json) -> Option<Self> {
        let attachment = entry.get("attachment").and_then(Value::as_object)?;
        if attachment.get("type").and_then(Value::as_str) != Some("queued_command")
            || attachment.get("commandMode").and_then(Value::as_str) == Some("task-notification")
        {
            return None;
        }
        let text = queued_prompt_text(attachment)?;
        let has_media = queued_prompt_has_media(attachment);
        let peer_from = attachment
            .get("origin")
            .and_then(Value::as_object)
            .filter(|origin| origin.get("kind").and_then(Value::as_str) == Some("peer"))
            .map(|origin| origin.get("from").and_then(Value::as_str).map(str::to_owned));
        Some(Self { text, has_media, peer_from })
    }

    /// Whether another agent wrote this rather than the user: its origin says
    /// so, or it is wrapped in the `<agent-message` envelope.
    fn from_peer(&self) -> bool {
        self.peer_from.is_some() || self.text.trim_start().starts_with("<agent-message")
    }
}

/// A message that reached the CLI while a turn was already in flight.
///
/// The CLI absorbs such a message into the running turn as a steer, and never
/// writes a `user` entry for it: the queue records `enqueue` then `remove`, and
/// this `attachment` is the only place the text survives. Skipping it — which
/// is what the blanket "attachments are chatter" rule did — deleted the message
/// from the rendered transcript while the turn's answer still reflected it, so
/// the user watched their own words vanish. It renders where it sits, which is
/// mid-turn, because mid-turn is where it landed.
///
/// A message that instead *waited* for the turn to finish is `dequeue`d and
/// arrives as a real `user` entry, and no attachment is written for it — so
/// materializing every queued command cannot double-render one. The CLI feeds
/// its own task-notifications through the same queue and does write attachments
/// for them; those carry `commandMode: "task-notification"` and are the one
/// thing here that must stay invisible.
fn queued_command_line(
    entry: &Json,
    parse: &mut ClaudeParse,
    paths: &droppen_instance::paths::Paths,
    timestamp: Option<&str>,
) -> Option<UserLine> {
    let queued = QueuedMessage::from_entry(entry)?;
    // Another agent's report rides the same queue with the same mode; its
    // `origin` is what says it is not the user. See `peer_message_item`.
    if queued.from_peer() {
        let from = queued.peer_from.flatten();
        return Some(UserLine::Item(Box::new(peer_message_item(&queued.text, from.as_deref(), timestamp))));
    }
    // The queue also carries slash commands and, defensively, notification text
    // under some other mode; `claude_user_item` already classifies all of those.
    let delivery = if parse.is_chat || queued.has_media {
        parse
            .ensure_deliveries(paths)
            .and_then(|deliveries| deliveries.lookup(&queued.text, timestamp))
    } else {
        None
    };
    claude_user_item(&queued.text, timestamp, delivery.as_ref())
}

/// The words of a person's message the CLI folded into a running turn, when
/// `entry` is the record of one.
///
/// The same `queued_command` attachment [`queued_command_line`] renders as the
/// user speaking mid-turn, minus everything else that rides the CLI's input
/// queue without being somebody's message: its own task notifications, another
/// agent's hand-back, and meta prompts. A sidechain entry is a subagent's, not
/// the session's.
///
/// What the resident driver reads to learn that a steered message has been
/// *taken in* rather than left waiting for a turn of its own: claude writes
/// nothing on stdout when it folds one, and this entry is the only record of
/// it — see `droppen_provider_claude_code::resident::Driver::absorb`.
pub(crate) fn absorbed_prompt(entry: &Value) -> Option<String> {
    let entry = entry.as_object()?;
    if entry.get("type").and_then(Value::as_str) != Some("attachment")
        || entry.get("isSidechain") == Some(&Value::Bool(true))
        || entry
            .get("attachment")
            .and_then(Value::as_object)
            .and_then(|attachment| attachment.get("isMeta"))
            == Some(&Value::Bool(true))
    {
        return None;
    }
    let queued = QueuedMessage::from_entry(entry)?;
    (!queued.from_peer()).then_some(queued.text)
}

/// Apply a matched delivery record onto a user item: strip CLI `[Image #N]`
/// markers and inlined chat file blocks, and merge native images/files with
/// any fallback suffix attachments already parsed from `raw_text`.
fn apply_delivery(item: &mut TranscriptItem, delivery: &DeliveredAttachments) {
    if !delivery.images.is_empty() {
        item.text = droppen_sessions::chat_delivery::strip_image_markers(&item.text)
            .trim()
            .to_string();
    }
    if !delivery.files.is_empty() {
        item.text = droppen_sessions::util::strip_chat_file_blocks(&item.text, &delivery.files)
            .trim()
            .to_string();
    }
    if !delivery.images.is_empty() {
        let mut merged = delivery.images.clone();
        if let Some(existing) = item.images.take() {
            for path in existing {
                if !merged.contains(&path) {
                    merged.push(path);
                }
            }
        }
        item.images = Some(merged);
    }
    if !delivery.files.is_empty() {
        let mut merged: Vec<droppen_sessions::util::FileRef> = delivery
            .files
            .iter()
            .map(|path| droppen_sessions::util::FileRef {
                name: Path::new(path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                path: path.clone(),
            })
            .collect();
        if let Some(existing) = item.files.take() {
            for file in existing {
                if !merged.iter().any(|seen| seen.path == file.path) {
                    merged.push(file);
                }
            }
        }
        item.files = Some(merged);
    }
}

/// User entries carry several kinds of machine chatter (slash-command metadata,
/// task notifications, interrupt markers, attached-image suffixes). Turn them
/// into quiet system lines / thumbnails instead of raw XML walls.
fn claude_user_item(raw_text: &str, timestamp: Option<&str>, delivery: Option<&DeliveredAttachments>) -> Option<UserLine> {
    static COMMAND: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static COMMAND_STDOUT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static INTERRUPT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let command = COMMAND.get_or_init(|| {
        regex::Regex::new(
            r"(?s)^<command-name>(.*?)</command-name>\s*(?:<command-message>.*?</command-message>)?\s*(?:<command-args>(.*?)</command-args>)?\s*$",
        )
        .expect("valid command pattern")
    });
    let command_stdout = COMMAND_STDOUT
        .get_or_init(|| regex::Regex::new(r"(?s)^<local-command-stdout>(.*?)</local-command-stdout>\s*$").expect("valid stdout pattern"));
    let interrupt = INTERRUPT.get_or_init(|| regex::Regex::new(r"^\[Request interrupted by user[^\]]*\]$").expect("valid interrupt pattern"));

    let has_delivery_attachments = delivery.is_some_and(|d| !d.images.is_empty() || !d.files.is_empty());
    let text = raw_text.trim();
    if text.is_empty() && !has_delivery_attachments {
        return None;
    }
    if let Some(caps) = command.captures(text) {
        return Some(UserLine::Item(Box::new(make_tool_item(
            Role::System,
            ItemKind::Command,
            ToolDisplay {
                tool_name: Some(caps[1].trim().to_string()),
                text: caps.get(2).map(|args| args.as_str().trim()).unwrap_or("").to_string(),
                ..ToolDisplay::default()
            },
            timestamp,
        ))));
    }
    if let Some(caps) = command_stdout.captures(text) {
        let body = caps[1].trim();
        return (!body.is_empty()).then(|| UserLine::CommandOutput(body.to_string()));
    }
    if interrupt.is_match(text) {
        let inner = &text[1..text.len() - 1];
        return Some(UserLine::Item(Box::new(make_item(Role::System, ItemKind::Text, inner, timestamp))));
    }
    if text.starts_with("<agent-message") {
        return Some(UserLine::Item(Box::new(peer_message_item(text, None, timestamp))));
    }
    if text.starts_with("<task-notification>") {
        return Some(UserLine::Item(Box::new(task_notification_item(text, timestamp))));
    }
    let mut item = TranscriptItem::user_text(raw_text, timestamp);
    // Only a delivery record turns inline blocks into thumbnails / chips and
    // strips CLI `[Image #N]` markers or inlined file blocks. Text alone never
    // does, so a message cannot forge either in any session's view.
    if let Some(delivery) = delivery {
        apply_delivery(&mut item, delivery);
    }
    Some(UserLine::Item(Box::new(item)))
}

/// The diff hunks a transcript entry recorded alongside its tool result.
///
/// `toolUseResult` is a sibling of `message`, not part of the result block, so it
/// describes the entry as a whole — which is only unambiguous when the entry
/// carries exactly one result. The caller enforces that; this only reads.
///
/// A malformed hunk is dropped rather than failing the entry, and a `Write` that
/// creates a file records an empty patch, which is `None` here: there is no diff
/// to show, and an empty list would only make every renderer test for it.
fn structured_patch(entry: &Json) -> Option<Vec<PatchHunk>> {
    let rows = entry
        .get("toolUseResult")
        .and_then(Value::as_object)?
        .get("structuredPatch")
        .and_then(Value::as_array)?;
    let hunks: Vec<PatchHunk> = rows
        .iter()
        .filter_map(|row| serde_json::from_value::<PatchHunk>(row.clone()).ok())
        .collect();
    (!hunks.is_empty()).then_some(hunks)
}

/// Subagent transcripts live next to the session file: `<dir>/<sid>/subagents/agent-<id>.jsonl`.
pub fn subagent_dir(session_file: &Path) -> PathBuf {
    let stem = session_file.to_string_lossy();
    let base = stem.strip_suffix(".jsonl").unwrap_or(&stem).to_string();
    PathBuf::from(base).join("subagents")
}

/// One subagent's transcript file.
pub fn subagent_path(session_file: &Path, agent_id: &str) -> PathBuf {
    subagent_dir(session_file).join(format!("agent-{agent_id}.jsonl"))
}

/// What one file under a session's `subagents/` directory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentFileKind {
    /// `agent-<id>.jsonl`, the agent's own transcript.
    Transcript,
    /// `agent-<id>.meta.json`, the sidecar naming its parent and spawn call.
    Meta,
}

/// One file the CLI wrote under a session's `subagents/` directory.
#[derive(Debug, Clone)]
pub struct SubagentFile {
    /// The agent's id, taken from the file name.
    pub agent_id: String,
    /// Which of the agent's two files this is.
    pub kind: SubagentFileKind,
    /// Where it is.
    pub path: PathBuf,
}

/// `agent-<id>.jsonl` / `agent-<id>.meta.json` -> the id and the kind.
fn parse_agent_file_name(name: &str) -> Option<(String, SubagentFileKind)> {
    let rest = name.strip_prefix("agent-")?;
    if let Some(id) = rest.strip_suffix(".jsonl") {
        return Some((id.to_string(), SubagentFileKind::Transcript));
    }
    let id = rest.strip_suffix(".meta.json")?;
    Some((id.to_string(), SubagentFileKind::Meta))
}

/// The files under a session's `subagents/` directory.
pub trait SubagentFilesExt {
    /// Every agent transcript and meta at the top level and one level down, in a
    /// stable order.
    ///
    /// An ordinary subagent is written at the top level, but the CLI files an
    /// agent spawned by a workflow one level down
    /// (`subagents/workflows/agent-<id>.jsonl`), so that level is searched too.
    /// Every reader goes through this one walk, so no reader can miss a class of
    /// agent another one sees.
    fn subagent_files(&self) -> impl std::future::Future<Output = Vec<SubagentFile>> + Send;
}

impl SubagentFilesExt for Path {
    async fn subagent_files(&self) -> Vec<SubagentFile> {
        let dir = subagent_dir(self);
        let mut dirs = vec![dir.clone()];
        if let Ok(mut entries) = tokio::fs::read_dir(&dir).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                if entry.file_type().await.map(|kind| kind.is_dir()).unwrap_or(false) {
                    dirs.push(entry.path());
                }
            }
        }
        let mut files = Vec::new();
        for dir in dirs {
            let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { continue };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some((agent_id, kind)) = parse_agent_file_name(&name) else { continue };
                files.push(SubagentFile {
                    agent_id,
                    kind,
                    path: entry.path(),
                });
            }
        }
        // Stable order, so a sweep that finds two agents replays the same way on
        // every machine.
        files.sort_by(|a, b| a.path.cmp(&b.path));
        files
    }
}

/// The transcript of one agent, wherever under `subagents/` it was written.
///
/// Normally that is the directory itself, but the CLI also files an agent under
/// a subdirectory of its own — `subagents/workflows/agent-<id>.jsonl` for one
/// spawned by a workflow — and a reader that only looks at the top level answers
/// "no such agent" for work that is sitting right there, silently skipping a
/// whole class of children. One level of subdirectory is what the CLI uses and what this searches.
pub async fn find_subagent_file(session_file: &Path, agent_id: &str) -> Option<PathBuf> {
    let file = session_file
        .subagent_files()
        .await
        .into_iter()
        .find(|file| file.kind == SubagentFileKind::Transcript && file.agent_id == agent_id)?;
    // A dangling link is not a transcript: answering with its path would turn
    // the route's 404 into an empty 200.
    tokio::fs::metadata(&file.path).await.ok().map(|_| file.path)
}

/// Claude Code's `agent-<id>.meta.json` beside a subagent's transcript, read
/// into the [`SubagentMeta`] the sessions core keeps.
trait SubagentMetaExt: Sized {
    /// The meta at `path`, or `None` when it is missing or half-written.
    ///
    /// A *subagent's* children are metas in the same directory as the subagent
    /// itself — they name it in `parentAgentId` rather than living under a
    /// directory of their own — so tagging a subagent's transcript reads the same
    /// folder from a different file.
    async fn read(path: &Path, agent_id: String) -> Option<Self>;
}

impl SubagentMetaExt for SubagentMeta {
    async fn read(path: &Path, agent_id: String) -> Option<Self> {
        let raw = tokio::fs::read_to_string(path).await.ok()?;
        let Value::Object(meta) = serde_json::from_str::<Value>(&raw).ok()? else {
            return None;
        };
        let string = |key: &str| meta.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            agent_id,
            tool_use_id: string("toolUseId"),
            description: string("description"),
            agent_type: string("agentType"),
            spawn_depth: meta.get("spawnDepth").and_then(Value::as_u64).map(|depth| depth as u32),
            parent_agent_id: string("parentAgentId"),
            model: string("model"),
        })
    }
}

/// Read the agent metas in one directory.
pub async fn list_agent_metas(dir: &Path) -> Vec<SubagentMeta> {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return vec![];
    };
    let mut metas = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((agent_id, SubagentFileKind::Meta)) = parse_agent_file_name(&name) else {
            continue;
        };
        if let Some(meta) = SubagentMeta::read(&entry.path(), agent_id).await {
            metas.push(meta);
        }
    }
    metas
}

/// Read the subagent metas that sit beside a session file.
pub async fn list_subagents(session_file: &Path) -> Vec<SubagentMeta> {
    let mut metas = Vec::new();
    for SubagentFile { agent_id, kind, path } in session_file.subagent_files().await {
        if kind != SubagentFileKind::Meta {
            continue;
        }
        if let Some(meta) = SubagentMeta::read(&path, agent_id).await {
            metas.push(meta);
        }
    }
    metas
}

/// Every agent that ever wrote under a session, however deep and however filed.
///
/// [`list_subagents`] answers "which metas are here"; this answers "what work
/// exists", which is a different question in three ways that each cost a real
/// session its visibility:
///
/// * an agent with a transcript and **no meta at all** (a Skill spawns these) is
///   listed, because 800 KB of work with no sidecar is still work;
/// * an agent under a **subdirectory** of `subagents/` is listed, for the same
///   reason [`find_subagent_file`] looks there;
/// * every agent is listed **whatever its depth**, since a depth-2 child cannot
///   be reached from the main transcript by its `toolUseId` and would otherwise
///   have no entry point anywhere in the UI.
///
/// Cheap by construction — one `read_dir`, one `stat` and one small meta read
/// per agent, no transcript parsing — because it is the index a client opens
/// before deciding which child is worth loading.
pub async fn list_session_agents(session_file: &Path) -> Vec<AgentEntry> {
    let mut found: HashMap<String, AgentEntry> = HashMap::new();
    for SubagentFile { agent_id, kind, path } in session_file.subagent_files().await {
        match kind {
            SubagentFileKind::Meta => {
                let Some(meta) = SubagentMeta::read(&path, agent_id).await else { continue };
                let entry = found.entry(meta.agent_id.clone()).or_insert_with(|| AgentEntry::new(&meta.agent_id));
                entry.absorb(meta);
            }
            SubagentFileKind::Transcript => {
                // Not following the link: the entry names the agent's own file,
                // and a symlink there is described by its own stat, as a
                // directory listing describes it.
                let stat = tokio::fs::symlink_metadata(&path).await.ok();
                let entry = found.entry(agent_id.clone()).or_insert_with(|| AgentEntry::new(&agent_id));
                entry.has_transcript = true;
                entry.transcript_path = Some(path);
                entry.bytes = stat.as_ref().map(std::fs::Metadata::len).unwrap_or(0);
                entry.updated_at = stat.and_then(|stat| stat.modified().ok()).map(droppen_base::time::iso8601);
            }
        }
    }
    let mut agents: Vec<AgentEntry> = found.into_values().collect();
    // Newest work first, and stable for agents whose mtime is unreadable.
    agents.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.agent_id.cmp(&b.agent_id)));
    agents
}

/// Claude Code's subagents, for [`droppen_sessions::Transcripts::subagents`]: the
/// transcripts under each session's `subagents/` directory.
impl Subagents for super::claude::ClaudeCodeSessions {
    fn agents<'a>(&'a self, session_file: &'a Path) -> BoxFuture<'a, Vec<AgentEntry>> {
        Box::pin(list_session_agents(session_file))
    }

    fn agent_file<'a>(&'a self, session_file: &'a Path, agent_id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(find_subagent_file(session_file, agent_id))
    }

    fn agent_metas<'a>(&'a self, dir: &'a Path) -> BoxFuture<'a, Vec<SubagentMeta>> {
        Box::pin(list_agent_metas(dir))
    }

    // The sidechain kept: an agent's own transcript is all sidechain.
    fn agent_items<'a>(
        &'a self,
        paths: &'a droppen_instance::paths::Paths,
        file_path: &'a Path,
    ) -> BoxFuture<'a, std::io::Result<Vec<TranscriptItem>>> {
        Box::pin(parse_claude_transcript(paths, file_path, true))
    }
}

/// The file to show as a thumbnail for a result that came back as an image.
///
/// The transcript's own image blocks are inline base64 — a quarter of a megabyte
/// each, with no path anywhere in the entry — so they can be counted but not
/// sent. What *can* be shown is the file the call named: every image result on
/// record (166 of them, all `Read`) answers a call carrying the `file_path` of
/// the image itself, and `/api/fs/download` serves that file already.
///
/// One entry per file rather than per block, because a `Read` of a multi-page
/// document answers with many images from one path and a list of identical
/// thumbnails is not a better answer than one.
///
/// `None` whenever the path cannot be offered — no call in this window, no path
/// on it, a path outside the home directory (which the download route refuses),
/// or a file no `<img>` can render — and the display's own `[N image]` note
/// stays as the fallback.
fn result_images(
    content: Option<&Value>,
    tool_use_id: Option<&str>,
    tool_paths: &HashMap<String, String>,
    home: &Path,
    cwd: Option<&str>,
) -> Option<Vec<String>> {
    if super::claude::tool_display::result_image_count(content) == 0 {
        return None;
    }
    let named = tool_paths.get(tool_use_id?)?;
    if !is_renderable_image(Path::new(named)) {
        return None;
    }
    let resolved = droppen_sessions::mentions::resolve_within_home(home, named, cwd.map(Path::new))?;
    Some(vec![resolved.to_string_lossy().into_owned()])
}

/// The metas describing the children of the transcript being parsed.
///
/// Two different questions behind one name: for a session file it is "which
/// agents did this session spawn", answered by the metas under its own
/// `subagents/` directory; for a subagent's file it is "which agents did *this
/// agent* spawn", answered by the metas beside it that name it as their parent.
async fn agent_metas_for(file_path: &Path, sidechain: bool) -> Vec<SubagentMeta> {
    if !sidechain {
        return list_subagents(file_path).await;
    }
    let name = file_path.file_name().map(|name| name.to_string_lossy().into_owned());
    let Some(me) = name
        .as_deref()
        .and_then(|name| name.strip_prefix("agent-"))
        .and_then(|name| name.strip_suffix(".jsonl"))
    else {
        return vec![];
    };
    let Some(dir) = file_path.parent() else { return vec![] };
    list_agent_metas(dir)
        .await
        .into_iter()
        .filter(|meta| meta.parent_agent_id.as_deref() == Some(me))
        .collect()
}

/// A parse of a Claude transcript under way: what reading one entry needs to
/// know of the entries before it. A parse that goes on from this one takes it
/// over whole ([`Resumed::state`]).
struct ClaudeParse {
    /// Whether entries marked `isSidechain` are kept (they are the subagent's
    /// own transcript, browsed separately).
    sidechain: bool,
    /// The session's id, which a chat's delivery records are filed under.
    session_id: String,
    /// tool_use id -> the tool's short name, which its result is labelled with.
    tool_names: HashMap<String, String>,
    /// tool_use id -> index of its item, so subagent metas can tag their spawning Task call.
    tool_items: HashMap<String, usize>,
    /// The same, for the result that answers it: a subagent's verdict is a
    /// `tool_result` like any other and would otherwise fold into a step group.
    result_items: HashMap<String, usize>,
    /// Question items stay interactive until their tool_result arrives.
    pending_questions: HashMap<String, usize>,
    /// tool_use id -> the file it named, so a result that came back as an image
    /// can offer that file as a thumbnail. See `result_images`.
    tool_paths: HashMap<String, String>,
    /// Session cwd resolves relative file mentions in assistant output.
    cwd: Option<String>,
    /// Whether this transcript belongs to an instant chat (cwd == chats_cwd).
    is_chat: bool,
    /// Native attachment links are read lazily from the delivery rows the
    /// driver wrote: eagerly for chats, and on demand when a coding session's
    /// user entry contains inline `image` or `document` blocks. An ordinary
    /// text-only coding session never constructs this, doing no database work.
    deliveries: Option<ChatDeliveries>,
    deliveries_ready: bool,
    /// The delivery rows as they stood before the first was looked up
    /// ([`ChatDeliveries::rows`]): a parse can go on from this one only while
    /// they still stand so ([`ClaudeParse::current`]).
    deliveries_rows: Option<(i64, i64)>,
    /// The items the subagents' metas tagged last time, and with which agent.
    tagged: HashMap<usize, String>,
    /// The mentioned-file chips.
    mentions: Mentions,
    /// How many items the parse made: a parse goes on from those items alone.
    made: usize,
}

impl ClaudeParse {
    /// Nothing read yet.
    fn new(file_path: &Path, sidechain: bool) -> Self {
        Self {
            sidechain,
            session_id: file_path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default(),
            tool_names: HashMap::new(),
            tool_items: HashMap::new(),
            result_items: HashMap::new(),
            pending_questions: HashMap::new(),
            tool_paths: HashMap::new(),
            cwd: None,
            is_chat: false,
            deliveries: None,
            deliveries_ready: false,
            deliveries_rows: None,
            tagged: HashMap::new(),
            mentions: Mentions::new(),
            made: 0,
        }
    }

    /// Lazily open the delivery store for this session (never for sidechain
    /// subagents), snapshotting `deliveries_rows` before the first lookup.
    fn ensure_deliveries(&mut self, paths: &droppen_instance::paths::Paths) -> Option<&mut ChatDeliveries> {
        if self.sidechain {
            return None;
        }
        if self.deliveries.is_none() {
            let deliveries = ChatDeliveries::new(paths, Source::Claude, &self.session_id);
            self.deliveries_rows = deliveries.rows();
            self.deliveries = Some(deliveries);
        }
        self.deliveries.as_mut()
    }

    /// Whether a parse can go on from this one: the session's delivery rows
    /// are as they were before this parse looked any up. A row recorded since
    /// may belong to an entry already read without it (the driver records a
    /// delivery after it sends the message), and one pruned since is gone
    /// from a parse from the start; either way the session is read whole.
    fn current(&self) -> bool {
        self.deliveries.as_ref().is_none_or(|deliveries| deliveries.rows() == self.deliveries_rows)
    }

    /// Read one line of the transcript into `items`.
    fn line(&mut self, paths: &droppen_instance::paths::Paths, line: &str, items: &mut ItemLog) {
        if line.trim().is_empty() {
            return;
        }
        let Some(entry) = try_parse(line) else { return };
        if entry.get("isSidechain") == Some(&Value::Bool(true)) && !self.sidechain {
            return;
        }
        if self.cwd.is_none() {
            self.cwd = entry.get("cwd").and_then(Value::as_str).map(str::to_owned);
        }
        if !self.deliveries_ready {
            if let Some(cwd) = self.cwd.as_deref() {
                self.deliveries_ready = true;
                if !self.sidechain && Path::new(cwd) == chats_cwd(paths) {
                    self.is_chat = true;
                    let _ = self.ensure_deliveries(paths);
                }
            }
        }
        let timestamp = entry.get("timestamp").and_then(Value::as_str).map(str::to_owned);
        let timestamp = timestamp.as_deref();
        let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");

        if entry_type == "system" {
            // The two `system` subtypes with anything to show; the rest is
            // routing chatter the CLI keeps for itself.
            let subtype = entry.get("subtype").and_then(Value::as_str);
            if subtype == Some("compact_boundary") {
                let at = clamped_timestamp(items, timestamp);
                items.push(compact_boundary_item(&entry, at.as_deref()));
            } else if subtype == Some("local_command") {
                // A local command's own answer, or the reason it did not work
                // (a `/compact` over the image limit says so only here).
                let content = entry.get("content").and_then(Value::as_str).unwrap_or("");
                if let Some((body, failed)) = local_command_output(content) {
                    let at = clamped_timestamp(items, timestamp);
                    if let Some(item) = attach_command_output(items, &body, failed, at.as_deref()) {
                        items.push(item);
                    }
                }
            }
        } else if entry_type == "assistant" {
            // `<synthetic>` is the CLI writing in the model's voice: a rate-limit
            // wall, a "Not logged in", an API error. Marked rather than dropped,
            // because a reader who cannot tell those from the model's own words
            // reads a session limit as the agent giving up.
            let named = entry
                .get("message")
                .and_then(Value::as_object)
                .and_then(|message| message.get("model"))
                .and_then(Value::as_str);
            let synthetic = named == Some("<synthetic>");
            // Which model actually answered, per entry rather than per session:
            // a rate limit or a fallback moves the conversation to another model
            // mid-way and only the entries themselves say where it went. Nothing
            // to attribute on a `<synthetic>` line, since no model wrote it.
            let model = named.filter(|_| !synthetic).filter(|model| !model.trim().is_empty());
            let mark = |mut item: TranscriptItem| {
                if synthetic {
                    item.synthetic = Some(true);
                }
                // Only the agent's own items: a `tool_result` is the user turn
                // that carries it, and a system line is remote-hand's own voice.
                if item.role == Role::Assistant {
                    item.model = model.map(str::to_owned);
                }
                item
            };
            for block in content_blocks(entry.get("message")) {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let text = block_text(&block);
                        if !text.trim().is_empty() {
                            items.push(mark(make_item(Role::Assistant, ItemKind::Text, &text, timestamp)));
                        }
                    }
                    Some("thinking") => {
                        if let Some(thinking) = block.get("thinking").and_then(Value::as_str) {
                            if !thinking.trim().is_empty() {
                                items.push(mark(make_item(Role::Assistant, ItemKind::Thinking, thinking, timestamp)));
                            }
                        }
                    }
                    // The CLI silently moved the turn to another model. Its own
                    // block type, with no text in it, so the block whitelist used
                    // to drop it — and a hundred answers came back from a
                    // different model than the one that was asked, with nothing
                    // anywhere saying so.
                    Some("fallback") => items.push(model_fallback_item(&block, timestamp)),
                    Some("tool_use") => {
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("tool").to_string();
                        let id = block.get("id").and_then(Value::as_str).map(str::to_owned);
                        if let Some(id) = &id {
                            self.tool_names.insert(id.clone(), shorten_tool_name(&name));
                        }
                        let input = block.get("input").and_then(Value::as_object).cloned().unwrap_or_default();
                        if let Some(id) = &id {
                            if let Some(named) = ["file_path", "path"]
                                .iter()
                                .find_map(|key| input.get(*key).and_then(Value::as_str))
                                .filter(|path| !path.trim().is_empty())
                            {
                                self.tool_paths.insert(id.clone(), named.to_string());
                            }
                        }
                        let display = display_claude_tool_use(&name, &input);
                        let mut item = make_tool_item(Role::Assistant, ItemKind::ToolUse, display, timestamp);
                        // Launched in the background: keep it visible instead of folding it
                        // into a step group, since its result lands much later.
                        if input.get("run_in_background") == Some(&Value::Bool(true)) {
                            item.background = Some(true);
                        }
                        if name == "AskUserQuestion" {
                            item.question = Nullable(extract_questions(&input));
                            if let Some(id) = &id {
                                self.pending_questions.insert(id.clone(), items.len());
                            }
                        }
                        if let Some(id) = &id {
                            self.tool_items.insert(id.clone(), items.len());
                        }
                        item.tool_use_id = id;
                        items.push(mark(item));
                    }
                    _ => {}
                }
            }
        } else if entry_type == "user" && entry.get("isMeta") != Some(&Value::Bool(true)) {
            // Written as a user turn, but nobody typed it: it is the compact's
            // own output, and belongs to the boundary entry just before it.
            if entry.get("isCompactSummary") == Some(&Value::Bool(true)) {
                let summary = content_blocks(entry.get("message")).iter().map(block_text).collect::<Vec<_>>().join("\n");
                if !summary.trim().is_empty() {
                    if let Some(item) = attach_compact_summary(items, &summary, timestamp) {
                        items.push(item);
                    }
                }
                return;
            }
            let blocks = content_blocks(entry.get("message"));
            // Attachment links come from the delivery record the driver wrote,
            // keyed by this exact text. Chats always check (for inlined text
            // files too); coding sessions only check when the entry actually
            // carries native `image` or `document` content blocks.
            let has_media_blocks = blocks.iter().any(|block| {
                matches!(block.get("type").and_then(Value::as_str), Some("image" | "document"))
            });
            let joined = blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .map(block_text)
                .collect::<Vec<_>>()
                .join("\n");
            let mut pending_delivery = if self.is_chat || has_media_blocks {
                self.ensure_deliveries(paths)
                    .and_then(|deliveries| deliveries.lookup(&joined, timestamp))
            } else {
                None
            };
            let results = blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
                .count();
            // Entry-level, so it can only be attributed when there is one result.
            let patch = (results == 1).then(|| structured_patch(&entry)).flatten();
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => match claude_user_item(&block_text(&block), timestamp, pending_delivery.as_ref()) {
                        Some(UserLine::Item(item)) => {
                            if item.role == Role::User {
                                pending_delivery = None;
                            }
                            items.push(*item);
                        }
                        Some(UserLine::CommandOutput(body)) => {
                            if let Some(item) = attach_command_output(items, &body, false, timestamp) {
                                items.push(item);
                            }
                        }
                        None => {}
                    },
                    Some("tool_result") => {
                        let tool_use_id = block.get("tool_use_id").and_then(Value::as_str).map(str::to_owned);
                        let name = tool_use_id.as_ref().and_then(|id| self.tool_names.get(id)).cloned();
                        if let Some(id) = &tool_use_id {
                            if let Some(index) = self.pending_questions.remove(id) {
                                if let Some(asked) = items.get_mut(index) {
                                    asked.question = Nullable(None); // answered: back to plain display
                                }
                            }
                        }
                        let is_error = block.get("is_error") == Some(&Value::Bool(true));
                        let mut display = display_claude_tool_result(block.get("content"), is_error);
                        display.tool_name = name;
                        let mut item = make_tool_item(Role::User, ItemKind::ToolResult, display, timestamp);
                        item.images = result_images(block.get("content"), tool_use_id.as_deref(), &self.tool_paths, &paths.home, self.cwd.as_deref());
                        if let Some(id) = &tool_use_id {
                            self.result_items.insert(id.clone(), items.len());
                        }
                        item.result_of = tool_use_id;
                        item.structured_patch = patch.clone();
                        items.push(item);
                    }
                    _ => {}
                }
            }
            // Attachment-only user turns (e.g., an image or PDF sent with no
            // text block at all) still emit a user item carrying thumbnails/chips.
            if let Some(delivery) = pending_delivery {
                if !delivery.images.is_empty() || !delivery.files.is_empty() {
                    let mut item = make_item(Role::User, ItemKind::Text, "", timestamp);
                    apply_delivery(&mut item, &delivery);
                    items.push(item);
                }
            }
        } else if entry_type == "attachment" {
            // Almost every attachment is a reminder the CLI wrote to itself, but
            // one shape — a queued command absorbed into a running turn — is the
            // only record of something the user said. See `queued_command_line`.
            match queued_command_line(&entry, self, paths, timestamp) {
                Some(UserLine::Item(item)) => items.push(*item),
                Some(UserLine::CommandOutput(body)) => {
                    if let Some(item) = attach_command_output(items, &body, false, timestamp) {
                        items.push(item);
                    }
                }
                None => {}
            }
        }
    }

    /// What a parse adds once the lines are read, from more than the
    /// transcript: the subagents' tags and the mentioned-file chips. Done
    /// again whenever a parse goes on, since either can change with no line
    /// written, and left as a parse from the start would leave them.
    async fn finish(&mut self, paths: &droppen_instance::paths::Paths, file_path: &Path, items: &mut ItemLog) {
        // Tag Task tool_use items with the subagent they spawned, so the UI can
        // offer the drill-down. Metas land on disk right when the agent starts.
        //
        // The *result* is tagged too. It is the child's verdict — the one line that
        // says how the whole delegated job went — and untagged it is an anonymous
        // `tool_result` that a renderer folds into the step group of whatever ran
        // next, so the end of a subagent had no marker anywhere while its launch had
        // one. Same id on both ends, which is also what pairs them.
        //
        // A subagent's own transcript gets the same treatment, against the children
        // that name *it* as their parent. Those metas sit in the same directory as
        // the agent's own file and their `toolUseId` points into this transcript
        // rather than the session's, which is why looking for them in the main file
        // finds nothing: without this, a grandchild — 116 of them in one recorded
        // session — has no entry point anywhere in the UI.
        let mut tags: HashMap<usize, String> = HashMap::new();
        for meta in agent_metas_for(file_path, self.sidechain).await {
            let Some(tool_use_id) = meta.tool_use_id else { continue };
            for index in [self.tool_items.get(&tool_use_id), self.result_items.get(&tool_use_id)].into_iter().flatten() {
                tags.insert(*index, meta.agent_id.clone());
            }
        }
        // Nothing else writes a tag, so the items tagged are exactly these:
        // one whose meta went, or names another agent now, is put right, and
        // only an item whose tag moves counts as changed.
        for (index, agent) in &tags {
            if items.get(*index).is_some_and(|item| item.agent.as_deref() != Some(agent.as_str())) {
                if let Some(item) = items.get_mut(*index) {
                    item.agent = Some(agent.clone());
                }
            }
        }
        for index in self.tagged.keys().filter(|index| !tags.contains_key(*index)) {
            if items.get(*index).is_some_and(|item| item.agent.is_some()) {
                if let Some(item) = items.get_mut(*index) {
                    item.agent = None;
                }
            }
        }
        self.tagged = tags;

        // Claude Code has no file markup of its own: every file it names is
        // found in its prose.
        self.mentions
            .annotate(&paths.home, items, self.cwd.as_deref(), droppen_sessions::mentions::no_citations)
            .await;
    }
}

/// Normalize a Claude session transcript into renderable items.
///
/// `sidechain` controls whether entries marked `isSidechain` are kept (they are
/// the subagent's own transcript, browsed separately).
///
/// `paths` is threaded through for the mentioned-file annotation, which resolves
/// relative paths against the session's own `cwd` and refuses anything outside
/// the home directory.
pub async fn parse_claude_transcript(paths: &droppen_instance::paths::Paths, file_path: &Path, sidechain: bool) -> std::io::Result<Vec<TranscriptItem>> {
    let parsed = read_claude_transcript(paths, file_path, sidechain).await?;
    Ok(parsed.items.into_iter().map(Arc::unwrap_or_clone).collect())
}

/// [`parse_claude_transcript`], as shared items, with what a later parse goes
/// on from ([`Resumable::resume`], which goes on from a subagent's own
/// transcript too: whether the sidechain is kept is in the state).
pub async fn read_claude_transcript(paths: &droppen_instance::paths::Paths, file_path: &Path, sidechain: bool) -> std::io::Result<Resumed> {
    let lines = ResumableLines::open(file_path).await?;
    run(paths, file_path, lines, ClaudeParse::new(file_path, sidechain), ItemLog::new()).await
}

/// The main chain's parse, which the loader goes on from.
impl Resumable for super::claude::ClaudeCodeSessions {
    fn read<'a>(&'a self, paths: &'a droppen_instance::paths::Paths, file_path: &'a Path, lines: ResumableLines) -> BoxFuture<'a, std::io::Result<Resumed>> {
        Box::pin(run(paths, file_path, lines, ClaudeParse::new(file_path, false), ItemLog::new()))
    }

    // Not when the items are not the ones the parse made, nor when a chat's
    // delivery rows moved since it looked them up ([`ClaudeParse::current`]).
    fn resume<'a>(
        &'a self,
        paths: &'a droppen_instance::paths::Paths,
        file_path: &'a Path,
        lines: ResumableLines,
        items: Vec<Arc<TranscriptItem>>,
        state: Box<dyn Any + Send>,
    ) -> BoxFuture<'a, std::io::Result<Option<Resumed>>> {
        Box::pin(async move {
            let Ok(parse) = state.downcast::<ClaudeParse>() else {
                return Ok(None);
            };
            if items.len() != parse.made || !parse.current() {
                return Ok(None);
            }
            run(paths, file_path, lines, *parse, ItemLog::resume(items)).await.map(Some)
        })
    }

    // The subagents' metas, which tag the items, and a chat's delivery rows,
    // which give its messages their attachments.
    fn inputs<'a>(&'a self, paths: &'a droppen_instance::paths::Paths, file_path: &'a Path) -> BoxFuture<'a, u64> {
        Box::pin(async move {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            // Sorted: the metas come in the order a directory lists them.
            let mut metas: Vec<(String, Option<String>)> =
                agent_metas_for(file_path, false).await.into_iter().map(|meta| (meta.agent_id, meta.tool_use_id)).collect();
            metas.sort();
            metas.hash(&mut hasher);
            let session = file_path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
            ChatDeliveries::new(paths, Source::Claude, &session).rows().hash(&mut hasher);
            hasher.finish()
        })
    }
}

/// Read `lines` into `items` with `parse`, and finish.
async fn run(
    paths: &droppen_instance::paths::Paths,
    file_path: &Path,
    mut lines: ResumableLines,
    mut parse: ClaudeParse,
    mut items: ItemLog,
) -> std::io::Result<Resumed> {
    while let Some(line) = lines.next_line().await? {
        parse.line(paths, &line, &mut items);
    }
    parse.finish(paths, file_path, &mut items).await;
    parse.made = items.len();
    let point = lines.point();
    let (items, changed_from) = items.into_parts();
    Ok(Resumed {
        items,
        changed_from,
        point,
        state: Box::new(parse),
    })
}

/// Plain user-typed text, ignoring command wrappers and injected reminders.
pub fn user_title_candidate(entry: &Json) -> Option<String> {
    if entry.get("type").and_then(Value::as_str) != Some("user")
        || entry.get("isMeta") == Some(&Value::Bool(true))
        || entry.get("isSidechain") == Some(&Value::Bool(true))
    {
        return None;
    }
    for block in content_blocks(entry.get("message")) {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let text = block_text(&block);
        let text = text.trim();
        if !text.is_empty() && !text.starts_with('<') && !text.starts_with("Caveat:") {
            return Some(text.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests;
