//! Pure conversions from Claude JSONL blocks, envelopes, deliveries, and
//! local-command outputs into normalized [`TranscriptItem`] values.

use std::collections::HashMap;
use std::path::Path;

use droppen_http::openapi_ext::Nullable;
use droppen_sessions::chat_delivery::DeliveredAttachments;
use droppen_sessions::item_log::ItemLog;
use droppen_sessions::util::{
    clip, is_renderable_image, make_item, make_tool_item, ItemKind, PatchHunk, Role, ToolDisplay, TranscriptItem, DETAIL_LIMIT,
};
use serde_json::{Map, Value};

pub(super) type Json = Map<String, Value>;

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
pub(super) fn peer_message_item(text: &str, from: Option<&str>, timestamp: Option<&str>) -> TranscriptItem {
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
pub(super) fn compact_boundary_item(entry: &Json, timestamp: Option<&str>) -> TranscriptItem {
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
pub(super) fn model_fallback_item(block: &Json, timestamp: Option<&str>) -> TranscriptItem {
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
pub(super) fn clamped_timestamp(items: &ItemLog, timestamp: Option<&str>) -> Option<String> {
    let utc = |value: &str| value.ends_with('Z');
    let previous = items
        .items()
        .iter()
        .rev()
        .find_map(|item| item.timestamp.as_ref())
        .filter(|value| utc(value));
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
pub(super) fn attach_compact_summary(items: &mut ItemLog, summary: &str, timestamp: Option<&str>) -> Option<TranscriptItem> {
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
pub(super) enum UserLine {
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
pub(super) fn attach_command_output(items: &mut ItemLog, body: &str, failed: bool, timestamp: Option<&str>) -> Option<TranscriptItem> {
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
pub(super) fn local_command_output(content: &str) -> Option<(String, bool)> {
    static STDOUT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static STDERR: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let stdout =
        STDOUT.get_or_init(|| regex::Regex::new(r"(?s)^<local-command-stdout>(.*?)</local-command-stdout>\s*$").expect("valid stdout pattern"));
    let stderr =
        STDERR.get_or_init(|| regex::Regex::new(r"(?s)^<local-command-stderr>(.*?)</local-command-stderr>\s*$").expect("valid stderr pattern"));
    let text = content.trim();
    if let Some(caps) = stdout.captures(text) {
        let body = caps[1].trim();
        return (!body.is_empty()).then(|| (body.to_string(), false));
    }
    let caps = stderr.captures(text)?;
    let body = caps[1].trim();
    (!body.is_empty()).then(|| (body.to_string(), true))
}

/// Apply a matched delivery record onto a user item: strip CLI `[Image #N]`
/// markers and inlined chat file blocks, and merge native images/files with
/// any fallback suffix attachments already parsed from `raw_text`.
pub(super) fn apply_delivery(item: &mut TranscriptItem, delivery: &DeliveredAttachments) {
    if !delivery.images.is_empty() {
        item.text = droppen_sessions::chat_delivery::strip_image_markers(&item.text).trim().to_string();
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
pub(super) fn claude_user_item(raw_text: &str, timestamp: Option<&str>, delivery: Option<&DeliveredAttachments>) -> Option<UserLine> {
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
pub(super) fn structured_patch(entry: &Json) -> Option<Vec<PatchHunk>> {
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
pub(super) fn result_images(
    content: Option<&Value>,
    tool_use_id: Option<&str>,
    tool_paths: &HashMap<String, String>,
    home: &Path,
    cwd: Option<&str>,
) -> Option<Vec<String>> {
    if super::super::claude::tool_display::result_image_count(content) == 0 {
        return None;
    }
    let named = tool_paths.get(tool_use_id?)?;
    if !is_renderable_image(Path::new(named)) {
        return None;
    }
    let resolved = droppen_sessions::mentions::resolve_within_home(home, named, cwd.map(Path::new))?;
    Some(vec![resolved.to_string_lossy().into_owned()])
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
