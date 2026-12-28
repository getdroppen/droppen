//! Incremental and whole-file parsing of ACP JSONL transcripts into [`TranscriptItem`]s.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use droppen_http::openapi_ext::Nullable;
use droppen_instance::paths::Paths;
use droppen_sessions::item_log::ItemLog;
use droppen_sessions::resume::{Resumable, ResumableLines, Resumed};
use droppen_sessions::tool_display::diff_of;
use droppen_sessions::util::{
    first_line_of, make_item, make_tool_item, try_parse, FileRef, ItemKind, McpNotice, Role, ToolDisplay, TranscriptItem, TurboChange,
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

/// How long a tool's one-line summary may be.
const LINE: usize = 180;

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
        let Some(raw) = try_parse(line) else { return };
        let entry = LineEntry::new(&raw);
        match entry.str("type") {
            "delta" => self.feed_delta(items, &entry),
            kind @ ("assistant" | "thinking") => self.feed_complete_run(items, kind, &entry),
            "session" | "session_switch" | "usage" | "config" => {}
            other => {
                self.close_run(items);
                self.feed_closed_event(items, other, &entry);
            }
        }
    }

    /// Dispatch a record that always closes any open streaming run first.
    /// Unrecognized types still close the open run and emit no item.
    fn feed_closed_event(&mut self, items: &mut ItemLog, event_type: &str, entry: &LineEntry<'_>) {
        match event_type {
            "user" => items.push(user_item(entry.raw, entry.at)),
            "tool_call" => self.feed_tool_call(items, entry),
            "tool_result" => self.feed_tool_result(items, entry),
            "compact" => items.push(make_item(Role::System, ItemKind::Compact, "Context compacted", entry.at)),
            "turn_end" => {
                if let Some(item) = entry.turn_end_item() {
                    items.push(item);
                }
            }
            "error" => items.push(entry.error_item()),
            "notice" => {
                if let Some(item) = entry.notice_item() {
                    items.push(item);
                }
            }
            "turbo" => items.push(entry.turbo_item()),
            "mcp_notice" => {
                if let Some(item) = McpNotice::item(entry.raw, entry.at) {
                    items.push(item);
                }
            }
            _ => {}
        }
    }

    /// Append a `delta` chunk to the open run, closing the prior run if the
    /// stream switches between `text` and `thinking`. Any `kind` other than
    /// `"thinking"` is treated as `"text"`, and the first chunk's timestamp wins.
    fn feed_delta(&mut self, items: &mut ItemLog, entry: &LineEntry<'_>) {
        let kind = if entry.str("kind") == "thinking" { "thinking" } else { "text" };
        if self.run.as_ref().is_some_and(|(running, _, _)| running != kind) {
            self.close_run(items);
        }
        self.run
            .get_or_insert_with(|| (kind.to_string(), String::new(), entry.at.map(str::to_owned)))
            .1
            .push_str(entry.str("text"));
    }

    /// Finalize an `assistant` or `thinking` record: reuse the open run's start
    /// timestamp and discard its buffered delta text when kinds match; otherwise
    /// close the mismatched run before appending the new item.
    fn feed_complete_run(&mut self, items: &mut ItemLog, record_type: &str, entry: &LineEntry<'_>) {
        let kind = if record_type == "assistant" { "text" } else { "thinking" };
        let started = match self.run.take() {
            Some((running, _, started)) if running == kind => started,
            other => {
                self.run = other;
                self.close_run(items);
                None
            }
        };
        items.push(agent_item(kind, entry.str("text"), started.as_deref().or(entry.at)));
    }

    /// Record a `tool_call`, refining an existing item in place when `refine`
    /// hits a tracked non-empty `id`. Empty ids omit `tool_use_id` but still
    /// register in `tools` and `drawn` to preserve existing parser state.
    fn feed_tool_call(&mut self, items: &mut ItemLog, entry: &LineEntry<'_>) {
        let id = entry.str("id");
        let name = tool_name(entry.str("kind"));
        if entry.bool("refine") && self.refine_tool_call(items, id, name, entry) {
            return;
        }
        let display = acp_tool_fields(name, entry.str("title"), entry.non_null("input"));
        self.tools.insert(id.to_owned(), name.to_string());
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
            entry.at,
        );
        item.tool_use_id = (!id.is_empty()).then(|| id.to_owned());
        let index = items.len();
        if display.from_input {
            self.structured_headlines.insert(index);
        }
        self.drawn.insert(id.to_owned(), index);
        items.push(item);
    }

    /// Refine an already-drawn tool call in place. Returns `true` whenever `id`
    /// hits `drawn` (even if `index` is out of bounds in `items`) so the caller
    /// does not emit a duplicate item; a generic `"tool"` kind keeps the
    /// existing tool name, and structured input headlines resist title-only overwrites.
    fn refine_tool_call(&mut self, items: &mut ItemLog, id: &str, name: &str, entry: &LineEntry<'_>) -> bool {
        if id.is_empty() {
            return false;
        }
        let Some(&index) = self.drawn.get(id) else {
            return false;
        };
        let Some(item) = items.get_mut(index) else {
            return true;
        };
        let effective_name = if name != "tool" {
            name
        } else {
            item.tool_name.0.as_deref().unwrap_or("tool")
        };
        let display = acp_tool_fields(effective_name, entry.str("title"), entry.non_null("input"));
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
            self.tools.insert(id.to_owned(), name.to_string());
        }
        true
    }

    /// Record a `tool_result`, normalizing CRLF line endings, trimming blank
    /// output to `"no output"`, and inheriting `tool_name` from `self.tools`.
    fn feed_tool_result(&mut self, items: &mut ItemLog, entry: &LineEntry<'_>) {
        let id = entry.str("id");
        let output = entry.str("output").replace("\r\n", "\n");
        let output = output.trim();
        let headline = first_line_of(output, LINE);
        let mut item = make_tool_item(
            Role::User,
            ItemKind::ToolResult,
            ToolDisplay {
                tool_name: self.tools.get(id).cloned(),
                text: if headline.is_empty() { "no output".to_string() } else { headline },
                detail: (!output.is_empty()).then(|| output.to_string()),
                is_error: entry.str("status") == "failed",
                ..ToolDisplay::default()
            },
            entry.at,
        );
        item.result_of = (!id.is_empty()).then(|| id.to_owned());
        items.push(item);
    }
}

/// Borrowed JSONL record with its parsed timestamp and typed field readers,
/// avoiding passing `(entry, at)` and lookup closures across event handlers.
struct LineEntry<'a> {
    raw: &'a Map<String, Value>,
    at: Option<&'a str>,
}

impl<'a> LineEntry<'a> {
    /// Wrap a parsed JSON object and extract its optional `timestamp`.
    fn new(raw: &'a Map<String, Value>) -> Self {
        let at = raw.get("timestamp").and_then(Value::as_str);
        Self { raw, at }
    }

    /// Read a string field, defaulting to `""` when missing or non-string.
    fn str(&self, key: &str) -> &'a str {
        self.raw.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    /// Read a boolean field, defaulting to `false` when missing or non-boolean.
    fn bool(&self, key: &str) -> bool {
        self.raw.get(key).and_then(Value::as_bool).unwrap_or(false)
    }

    /// Read a field only when present and not JSON `null`.
    fn non_null(&self, key: &str) -> Option<&'a Value> {
        self.raw.get(key).filter(|value| !value.is_null())
    }

    /// Map a `turn_end` stop reason to a system notice, returning `None` for
    /// normal endings and unrecognized reasons.
    fn turn_end_item(&self) -> Option<TranscriptItem> {
        let message = match self.str("stopReason") {
            "cancelled" => "Interrupted",
            "max_tokens" => "Stopped: the model's output limit was reached",
            "max_turn_requests" => "Stopped: too many model requests in one turn",
            "refusal" => "The agent refused to continue",
            _ => return None,
        };
        Some(make_item(Role::System, ItemKind::Text, message, self.at))
    }

    /// Build a system error row from an `error` record.
    fn error_item(&self) -> TranscriptItem {
        let mut item = make_item(Role::System, ItemKind::Text, self.str("message"), self.at);
        item.is_error = true;
        item
    }

    /// Build a system notice row, omitting records whose `message` is empty.
    fn notice_item(&self) -> Option<TranscriptItem> {
        let text = self.str("message");
        (!text.is_empty()).then(|| make_item(Role::System, ItemKind::Text, text, self.at))
    }

    /// Build a system row describing a Turbo mode transition with its
    /// structured [`TurboChange`] payload; when `on` is false, the text omits
    /// `mode` while the payload preserves any non-empty value.
    fn turbo_item(&self) -> TranscriptItem {
        let on = self.bool("on");
        let flag = self.str("flag");
        let mode = Some(self.str("mode")).filter(|mode| !mode.is_empty());
        let text = match (on, mode) {
            (true, Some(mode)) => format!("Turbo on: this session's agent runs with {flag} + mode {mode}"),
            (true, None) => format!("Turbo on: this session's agent runs with {flag}"),
            (false, _) => format!("Turbo off: this session's agent runs without {flag}"),
        };
        let mut item = make_item(Role::System, ItemKind::Text, &text, self.at);
        item.turbo = Some(TurboChange {
            on,
            flag: flag.to_string(),
            mode: mode.map(str::to_owned),
        });
        item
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

#[cfg(test)]
mod tests;
