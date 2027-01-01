//! How a Claude tool call and its result read on screen.
//!
//! Port of the former TypeScript server's `tool-display.ts`. A Claude
//! `tool_use` block carries a parsed JSON object, so everything here starts
//! from one. Codex hands over the *source text* of a JavaScript cell or a
//! JSON-encoded argument string, and records what actually ran somewhere else
//! entirely; that half lives in `droppen_provider_codex::sessions::codex_tools`. Both borrow the
//! generic helpers in [`droppen_sessions::tool_display`], so that a tool
//! nothing knows by name reads the same from either CLI.

use serde_json::{Map, Value};

use droppen_sessions::tool_display::{
    as_display_string, compact, diff_of, pick_preferred_with_key, pretty, redact_encrypted, shorten_tool_name, ChecklistLinesExt, QuestionLinesExt,
};
use droppen_sessions::util::{first_line_of, ToolDisplay};

type Json = Map<String, Value>;

/// A `$ command` summary, with an ellipsis when more lines follow.
fn command_line(command: &str) -> String {
    format!("$ {}{}", first_line_of(command, 180), if command.contains('\n') { " ⋯" } else { "" })
}

/// Display fields of a tool call before attaching the shortened tool name.
struct CallView {
    text: String,
    meta: Option<String>,
    detail: Option<String>,
}

impl CallView {
    fn new(text: impl Into<String>, meta: Option<String>, detail: Option<String>) -> Self {
        Self {
            text: text.into(),
            meta,
            detail,
        }
    }
}

/// Borrowed `tool_use` input map with field readers and per-tool formatters.
#[derive(Clone, Copy)]
struct ToolInput<'a>(&'a Json);

impl<'a> ToolInput<'a> {
    fn string(self, key: &str) -> Option<String> {
        self.0.get(key).and_then(Value::as_str).map(str::to_owned)
    }

    /// String field at `key`, treating whitespace-only strings as absent.
    fn non_blank(self, key: &str) -> Option<String> {
        self.string(key).filter(|value| !value.trim().is_empty())
    }

    fn display(self, key: &str) -> String {
        as_display_string(self.0.get(key))
    }

    /// The task a call names, under either spelling the tools use: `TaskUpdate`
    /// writes `taskId` and `TaskStop` writes `task_id`, on the same board.
    fn task_id(self) -> Option<String> {
        self.string("taskId")
            .or_else(|| self.string("task_id"))
            .filter(|id| !id.trim().is_empty())
    }

    /// A description says what the call is *for*, which reads better in a
    /// collapsed list than the shell line, so it takes the row and the
    /// command drops to the caption. The caption is clipped to a third of the
    /// row, so the fold becomes the only place the command reads in full:
    /// with a description it is always there, even for a one-liner.
    fn shell(self) -> CallView {
        let command = self.string("command").unwrap_or_default();
        match self.non_blank("description") {
            Some(description) => CallView::new(description, Some(command_line(&command)), Some(command)),
            None => {
                // Nothing to unfold when the row already shows the whole command.
                let detail = command.contains('\n').then(|| command.clone());
                CallView::new(command_line(&command), None, detail)
            }
        }
    }

    fn read(self) -> CallView {
        let has_range = self.0.contains_key("offset") || self.0.contains_key("limit");
        let range = has_range.then(|| {
            let offset = self
                .0
                .get("offset")
                .filter(|v| !v.is_null())
                .map(number_text)
                .unwrap_or_else(|| "0".to_string());
            match self.0.get("limit").filter(|v| !v.is_null()) {
                Some(limit) => format!("@{offset}+{}", number_text(limit)),
                None => format!("@{offset}"),
            }
        });
        CallView::new(self.display("file_path"), range, None)
    }

    fn edit(self) -> CallView {
        let old_string = self.string("old_string").unwrap_or_default();
        let new_string = self.string("new_string").unwrap_or_default();
        CallView::new(
            self.display("file_path"),
            (self.0.get("replace_all") == Some(&Value::Bool(true))).then(|| "replace_all".to_string()),
            Some(diff_of(&old_string, &new_string)),
        )
    }

    fn todo_write(self) -> CallView {
        let todos = self.0.get("todos").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let lines = todos
            .iter()
            .map(|todo| {
                let todo = todo.as_object();
                let status = todo.and_then(|t| t.get("status")).and_then(Value::as_str).unwrap_or("");
                (status, as_display_string(todo.and_then(|t| t.get("content"))))
            })
            .checklist_lines(&["in_progress"]);
        CallView::new(format!("{} todos", todos.len()), None, (!lines.is_empty()).then_some(lines))
    }

    fn agent(self) -> CallView {
        let parts: Vec<String> = ["subagent_type", "model"].iter().filter_map(|key| self.string(key)).collect();
        CallView::new(
            self.display("description"),
            (!parts.is_empty()).then(|| parts.join(" · ")),
            self.string("prompt"),
        )
    }

    fn send_message(self) -> CallView {
        // `content` repeats `message` on every recorded call; either may be
        // the fernet blob `redact_encrypted` exists for.
        let redacted_map = redact_encrypted(self.0);
        let redacted = ToolInput(&redacted_map);
        let body = redacted.string("message").or_else(|| redacted.string("content")).unwrap_or_default();
        let summary = self.non_blank("summary").unwrap_or_else(|| body.clone());
        CallView::new(
            first_line_of(&summary, 180),
            self.string("to").or_else(|| self.string("recipient")).map(|to| format!("→ {to}")),
            (!body.is_empty()).then_some(body),
        )
    }

    fn task_update(self) -> CallView {
        let status = self.string("status");
        let text = match (self.task_id(), &status) {
            (Some(id), Some(status)) => format!("task {id} → {status}"),
            (Some(id), None) => format!("task {id}"),
            (None, Some(status)) => status.clone(),
            (None, None) => compact(self.0),
        };
        // The blocking edges live nowhere else on the row.
        CallView::new(text, None, Some(pretty(self.0)))
    }

    fn ask_user_question(self) -> CallView {
        let questions = self.0.get("questions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let first = questions.first().and_then(Value::as_object);
        let fallback = self.string("__unparsedToolInput").unwrap_or_default();
        let lines = questions
            .iter()
            .filter_map(Value::as_object)
            .question_lines(|question| ToolInput(question).display("question"), Self::format_question_option);
        let headline = match first.and_then(|q| q.get("question")).filter(|value| !value.is_null()) {
            Some(question) => as_display_string(Some(question)),
            None => fallback.clone(),
        };
        let detail = lines.join("\n");
        CallView::new(
            first_line_of(&headline, 180),
            (questions.len() > 1).then(|| format!("{} questions", questions.len())),
            if detail.is_empty() {
                (!fallback.is_empty()).then_some(fallback)
            } else {
                Some(detail)
            },
        )
    }

    fn format_question_option(option: &Value) -> Option<String> {
        let option = option.as_object()?;
        let description = match option.get("description").and_then(Value::as_str).filter(|d| !d.is_empty()) {
            Some(description) => format!(" — {description}"),
            None => String::new(),
        };
        Some(format!("◦ {}{description}", as_display_string(option.get("label"))))
    }

    fn grep(self) -> CallView {
        let pattern = self.non_blank("pattern");
        let path = self.non_blank("path");
        let (text, include_path_in_meta) = match pattern {
            Some(pattern) => (first_line_of(&pattern, 180), true),
            None => (path.as_deref().map(|p| first_line_of(p, 180)).unwrap_or_default(), false),
        };
        let mut parts = Vec::new();
        if include_path_in_meta {
            if let Some(path) = path {
                parts.push(path);
            }
        }
        for key in ["glob", "type"] {
            if let Some(value) = self.non_blank(key) {
                parts.push(value);
            }
        }
        CallView::new(
            text,
            (!parts.is_empty()).then(|| parts.join(" · ")),
            (!self.0.is_empty()).then(|| pretty(self.0)),
        )
    }

    fn web_search(self) -> CallView {
        let has_extra = self.0.keys().any(|key| key != "query");
        CallView::new(first_line_of(&self.display("query"), 180), None, has_extra.then(|| pretty(self.0)))
    }

    fn fallback(self) -> CallView {
        if self.0.is_empty() {
            return CallView::new(String::new(), None, None);
        }
        let redacted_map = redact_encrypted(self.0);
        let redacted = ToolInput(&redacted_map);
        let (picked_key, text) = match pick_preferred_with_key(&redacted_map) {
            Some((key, value)) => (Some(key), first_line_of(&value, 180)),
            None => (None, first_line_of(&compact(&redacted_map), 180)),
        };
        let meta = if picked_key != Some("target") {
            ["target", "to", "recipient"]
                .iter()
                .find_map(|key| redacted.non_blank(key))
                .map(|target| format!("→ {target}"))
        } else {
            None
        };
        CallView::new(text, meta, Some(pretty(&redacted_map)))
    }
}

/// Claude `tool_use` blocks: `{name, input}`.
pub fn display_claude_tool_use(name: &str, input: &Json) -> ToolDisplay {
    let input = ToolInput(input);
    let view = match name {
        "Bash" | "Monitor" => input.shell(),
        "Read" => input.read(),
        "Write" => CallView::new(input.display("file_path"), None, input.string("content")),
        "Edit" => input.edit(),
        "TodoWrite" => input.todo_write(),
        "Agent" | "Task" => input.agent(),
        // The agent-orchestration family: a message to a running child, and the
        // task board beside it. Every one of these calls is mostly routing — an
        // agent id, a task id, a status — with the one readable field buried in
        // the middle, so the generic key sweep found nothing and the row fell
        // through to `JSON.stringify(input)`. Measured on the recorded sessions:
        // 159 `SendMessage`, 57 `TaskUpdate` and 29 `TaskStop` rows that all read
        // `{"to":"a5ceb2dbf3bd2fb99","summary":…,"message":…}` instead of saying
        // what was sent to whom.
        "SendMessage" => input.send_message(),
        "TaskCreate" => CallView::new(
            first_line_of(&input.display("subject"), 180),
            input.string("activeForm"),
            input.string("description"),
        ),
        "TaskUpdate" => input.task_update(),
        "TaskStop" | "TaskGet" => CallView::new(
            input.task_id().map(|id| format!("task {id}")).unwrap_or_default(),
            None,
            // An id is the whole call; anything else it carries is worth a fold.
            (input.0.len() > 1).then(|| pretty(input.0)),
        ),
        "AskUserQuestion" => input.ask_user_question(),
        "Grep" => input.grep(),
        "Glob" => CallView::new(input.display("pattern"), input.non_blank("path"), None),
        "WebFetch" => CallView::new(input.display("url"), None, input.non_blank("prompt")),
        "WebSearch" => input.web_search(),
        _ => input.fallback(),
    };
    ToolDisplay::call(shorten_tool_name(name), view.text, view.meta, view.detail)
}

/// JS renders a JSON number without a trailing `.0`.
fn number_text(value: &Value) -> String {
    match value {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// How many `image` blocks a `tool_result`'s content carries.
///
/// The blocks themselves are base64 payloads a quarter of a megabyte each — far
/// too much to put on the wire, and the transcript records no path beside them —
/// so the display keeps its `[N image]` note and the parser uses this count to
/// decide whether the *call's* file is worth offering as a thumbnail. See
/// `transcript::parse_claude_transcript`.
pub fn result_image_count(content: Option<&Value>) -> usize {
    let Some(Value::Array(blocks)) = content else { return 0 };
    blocks
        .iter()
        .filter_map(Value::as_object)
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("image"))
        .count()
}

/// Claude `tool_result` content: a string, or an array of blocks.
pub fn display_claude_tool_result(content: Option<&Value>, is_error_flag: bool) -> ToolDisplay {
    static SYSTEM_REMINDER: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TOOL_USE_ERROR: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static UPDATED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static CREATED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static NO_OUTPUT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let system_reminder = SYSTEM_REMINDER.get_or_init(|| regex::Regex::new(r"(?s)<system-reminder>.*?</system-reminder>").expect("valid"));
    let tool_use_error = TOOL_USE_ERROR.get_or_init(|| regex::Regex::new(r"(?s)^<tool_use_error>(.*?)</tool_use_error>$").expect("valid"));
    let updated = UPDATED.get_or_init(|| regex::Regex::new(r"^The file (\S+) has been updated").expect("valid"));
    let created = CREATED.get_or_init(|| regex::Regex::new(r"^File created successfully at: (\S+)").expect("valid"));
    let no_output = NO_OUTPUT.get_or_init(|| regex::Regex::new(r"^\(?[A-Za-z]+ completed with no output\)?\.?$").expect("valid"));

    let mut body = String::new();
    let mut extras: Vec<String> = Vec::new();
    match content {
        Some(Value::String(text)) => body = text.clone(),
        Some(Value::Array(blocks)) => {
            let mut texts: Vec<&str> = Vec::new();
            let mut tool_refs: Vec<&str> = Vec::new();
            let mut images = 0usize;
            for block in blocks.iter().filter_map(Value::as_object) {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            texts.push(text);
                        }
                    }
                    Some("tool_reference") => {
                        if let Some(name) = block.get("tool_name").and_then(Value::as_str) {
                            tool_refs.push(name);
                        }
                    }
                    Some("image") => images += 1,
                    _ => {}
                }
            }
            body = texts.join("\n");
            if !tool_refs.is_empty() {
                extras.push(format!("tools: {}", tool_refs.join(", ")));
            }
            if images > 0 {
                extras.push(format!("[{images} image{}]", if images > 1 { "s" } else { "" }));
            }
        }
        _ => {}
    }

    body = system_reminder.replace_all(&body, "").trim().to_string();
    let mut is_error = is_error_flag;
    if let Some(caps) = tool_use_error.captures(&body) {
        body = caps[1].trim().to_string();
        is_error = true;
    }
    if !extras.is_empty() {
        body = std::iter::once(body.clone())
            .chain(extras)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
    }

    // Boilerplate success messages collapse to a short verdict; full text stays in detail.
    let mut text = first_line_of(&body, 180);
    if text.is_empty() {
        text = "(empty)".to_string();
    }
    if let Some(caps) = updated.captures(&body) {
        text = format!("updated {}", caps[1].rsplit('/').next().unwrap_or(&caps[1]));
    } else if let Some(caps) = created.captures(&body) {
        text = format!("created {}", caps[1].rsplit('/').next().unwrap_or(&caps[1]));
    } else if no_output.is_match(body.trim()) {
        text = "no output".to_string();
    }

    ToolDisplay::result(
        text,
        None,
        // A result inherits the tool name from its call; the transcript parser
        // fills it in once it has matched the `tool_use_id`.
        (!body.is_empty()).then_some(body),
        is_error,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(value: serde_json::Value) -> Json {
        value.as_object().cloned().expect("object literal")
    }

    #[test]
    fn bash_leads_with_its_description_and_captions_the_command() {
        let display = display_claude_tool_use("Bash", &json(serde_json::json!({"command": "ls -a\ncd /tmp", "description": "look"})));
        assert_eq!(display.text, "look");
        assert_eq!(display.meta.as_deref(), Some("$ ls -a ⋯"));
        assert_eq!(display.detail.as_deref(), Some("ls -a\ncd /tmp"));
    }

    #[test]
    fn a_described_bash_call_folds_even_a_one_line_command() {
        let display = display_claude_tool_use("Bash", &json(serde_json::json!({"command": "ls -a", "description": "look"})));
        assert_eq!(display.text, "look");
        assert_eq!(display.meta.as_deref(), Some("$ ls -a"));
        assert_eq!(
            display.detail.as_deref(),
            Some("ls -a"),
            "the caption is clipped, so only the fold reads in full"
        );
    }

    #[test]
    fn an_undescribed_bash_call_keeps_the_command_on_the_row() {
        let display = display_claude_tool_use("Bash", &json(serde_json::json!({"command": "ls -a\ncd /tmp"})));
        assert_eq!(display.text, "$ ls -a ⋯");
        assert_eq!(display.meta, None);
        assert_eq!(display.detail.as_deref(), Some("ls -a\ncd /tmp"));

        let blank = display_claude_tool_use("Bash", &json(serde_json::json!({"command": "ls -a", "description": "  "})));
        assert_eq!(blank.text, "$ ls -a", "a whitespace description is no summary");
        assert_eq!(blank.detail, None, "nothing to unfold: the row holds the whole command");
    }

    #[test]
    fn read_renders_its_range() {
        let display = display_claude_tool_use("Read", &json(serde_json::json!({"file_path": "/a/b.rs", "offset": 10, "limit": 5})));
        assert_eq!(display.text, "/a/b.rs");
        assert_eq!(display.meta.as_deref(), Some("@10+5"));
    }

    #[test]
    fn tool_result_collapses_boilerplate_and_lifts_errors() {
        let ok = display_claude_tool_result(Some(&serde_json::json!("The file /x/y.ts has been updated. Here is …")), false);
        assert_eq!(ok.text, "updated y.ts");
        assert!(!ok.is_error);

        let err = display_claude_tool_result(Some(&serde_json::json!("<tool_use_error>File not found</tool_use_error>")), false);
        assert_eq!(err.text, "File not found");
        assert!(err.is_error, "a tool_use_error envelope marks the item failed even without the flag");
    }

    #[test]
    fn tool_result_strips_system_reminders_and_counts_images() {
        let result = display_claude_tool_result(
            Some(&serde_json::json!([
                {"type": "text", "text": "done<system-reminder>noise</system-reminder>"},
                {"type": "image"},
                {"type": "image"},
            ])),
            false,
        );
        assert_eq!(result.detail.as_deref(), Some("done\n[2 images]"));
    }

    /// The shape of a real `SendMessage`, which used to render as its own JSON.
    #[test]
    fn a_message_to_an_agent_reads_as_a_summary_and_a_recipient() {
        let display = display_claude_tool_use(
            "SendMessage",
            &json(serde_json::json!({
                "to": "a5ceb2dbf3bd2fb99",
                "summary": "恢复竞品调研任务",
                "message": "进程刚才中断了,请继续。",
                "type": "message",
                "recipient": "a5ceb2dbf3bd2fb99",
                "content": "进程刚才中断了,请继续。",
            })),
        );
        assert_eq!(display.text, "恢复竞品调研任务");
        assert_eq!(display.meta.as_deref(), Some("→ a5ceb2dbf3bd2fb99"));
        assert_eq!(display.detail.as_deref(), Some("进程刚才中断了,请继续。"));
        assert!(!display.text.contains('{'), "never the raw object");
    }

    /// No summary written: the message itself is the next best line, and an
    /// encrypted body must not be it.
    #[test]
    fn a_message_without_a_summary_leads_with_its_own_text() {
        let plain = display_claude_tool_use("SendMessage", &json(serde_json::json!({"to": "a1", "message": "ship it\nplease"})));
        assert_eq!(plain.text, "ship it", "the row is one line; the fold has the rest");
        assert_eq!(plain.detail.as_deref(), Some("ship it\nplease"));

        let sealed = display_claude_tool_use("SendMessage", &json(serde_json::json!({"to": "a1", "message": "gAAAAABmZ2FrZQ"})));
        assert_eq!(sealed.text, "<encrypted 14 chars>", "a fernet blob is unreadable either way");
    }

    #[test]
    fn the_task_board_says_which_task_and_what_happened_to_it() {
        let created = display_claude_tool_use(
            "TaskCreate",
            &json(serde_json::json!({"subject": "WP-A: PWA install assets", "description": "the long brief", "activeForm": "Generating assets"})),
        );
        assert_eq!(created.text, "WP-A: PWA install assets");
        assert_eq!(created.meta.as_deref(), Some("Generating assets"));
        assert_eq!(created.detail.as_deref(), Some("the long brief"));

        let updated = display_claude_tool_use("TaskUpdate", &json(serde_json::json!({"taskId": "8", "status": "in_progress"})));
        assert_eq!(updated.text, "task 8 → in_progress");
        assert!(updated.detail.is_some(), "the blocking edges stay in the fold");

        // The same board, the other spelling of the same field.
        let stopped = display_claude_tool_use("TaskStop", &json(serde_json::json!({"task_id": "b8jt0re3r"})));
        assert_eq!(stopped.text, "task b8jt0re3r");
        assert_eq!(stopped.detail, None, "an id is the whole call");
    }

    /// A tool nothing here knows by name still has to say something: the sweep
    /// reaches an id before it gives up and prints the object.
    #[test]
    fn an_unknown_tool_prefers_a_summary_then_an_id_over_raw_json() {
        let summarised = display_claude_tool_use(
            "Whatever",
            &json(serde_json::json!({"summary": "did a thing", "description": "the long one"})),
        );
        assert_eq!(summarised.text, "did a thing", "a summary outranks a description");

        let handle = display_claude_tool_use("Whatever", &json(serde_json::json!({"taskId": "t-9", "flag": true})));
        assert_eq!(handle.text, "t-9");

        let nothing = display_claude_tool_use("Whatever", &json(serde_json::json!({"flag": true})));
        assert_eq!(nothing.text, r#"{"flag":true}"#, "with nothing readable, the object is still the truth");
    }

    #[test]
    fn image_blocks_in_a_result_are_counted_but_not_carried() {
        let content = serde_json::json!([
            {"type": "text", "text": "here it is"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "BBBB"}},
        ]);
        assert_eq!(result_image_count(Some(&content)), 2);
        assert_eq!(result_image_count(Some(&serde_json::json!("plain text"))), 0);
        assert_eq!(result_image_count(None), 0);

        let display = display_claude_tool_result(Some(&content), false);
        assert!(
            display.detail.as_deref().expect("a body").contains("[2 images]"),
            "the count stays as the fallback line: {display:?}"
        );
        assert!(!display.detail.as_deref().expect("a body").contains("AAAA"), "never the base64");
    }

    #[test]
    fn grep_and_glob_surface_pattern_and_scope() {
        let grep = display_claude_tool_use(
            "Grep",
            &json(serde_json::json!({"pattern": "fn main", "path": "src/", "glob": "*.ts"})),
        );
        assert_eq!(grep.text, "fn main");
        assert_eq!(grep.meta.as_deref(), Some("src/ · *.ts"));
        assert!(grep.detail.as_deref().is_some_and(|d| d.contains("fn main")));

        let grep_extra = display_claude_tool_use(
            "Grep",
            &json(serde_json::json!({"pattern": "TODO", "path": "src/", "type": "rs", "output_mode": "content"})),
        );
        assert_eq!(grep_extra.text, "TODO");
        assert_eq!(grep_extra.meta.as_deref(), Some("src/ · rs"));
        assert!(grep_extra.detail.as_deref().is_some_and(|d| d.contains("output_mode")));

        let grep_path_only = display_claude_tool_use("Grep", &json(serde_json::json!({"path": "src/", "glob": "*.rs"})));
        assert_eq!(grep_path_only.text, "src/");
        assert_eq!(grep_path_only.meta.as_deref(), Some("*.rs"));
        assert!(grep_path_only.detail.as_deref().is_some_and(|d| d.contains("*.rs")));

        let glob = display_claude_tool_use("Glob", &json(serde_json::json!({"pattern": "**/*.rs", "path": "crates/"})));
        assert_eq!(glob.text, "**/*.rs");
        assert_eq!(glob.meta.as_deref(), Some("crates/"));
        assert_eq!(glob.detail, None);
    }

    #[test]
    fn web_fetch_and_web_search_show_url_and_query() {
        let fetch = display_claude_tool_use(
            "WebFetch",
            &json(serde_json::json!({"url": "https://example.com/docs", "prompt": "Summarize section 2"})),
        );
        assert_eq!(fetch.text, "https://example.com/docs");
        assert_eq!(fetch.meta, None);
        assert_eq!(fetch.detail.as_deref(), Some("Summarize section 2"));

        let search = display_claude_tool_use("WebSearch", &json(serde_json::json!({"query": "rust trait objects"})));
        assert_eq!(search.text, "rust trait objects");
        assert_eq!(search.meta, None);
        assert_eq!(search.detail, None);

        let search_filtered = display_claude_tool_use(
            "WebSearch",
            &json(serde_json::json!({"query": "rust trait objects", "allowed_domains": ["doc.rust-lang.org"]})),
        );
        assert_eq!(search_filtered.text, "rust trait objects");
        assert_eq!(search_filtered.meta, None);
        assert!(search_filtered.detail.as_deref().is_some_and(|d| d.contains("allowed_domains")));
    }

    #[test]
    fn mcp_calls_prefer_intent_and_keep_target_in_meta() {
        let sent = display_claude_tool_use(
            "mcp__droppen-agents__send_message",
            &json(serde_json::json!({"target": "claude/abc-123", "message": "Please review PR #42"})),
        );
        assert_eq!(sent.tool_name.as_deref(), Some("droppen-agents:send_message"));
        assert_eq!(sent.text, "Please review PR #42");
        assert_eq!(sent.meta.as_deref(), Some("→ claude/abc-123"));
        assert!(sent.detail.as_deref().is_some_and(|d| d.contains("Please review PR #42")));

        let with_summary = display_claude_tool_use(
            "mcp__droppen-agents__send_message",
            &json(serde_json::json!({
                "target": "claude/abc-123",
                "toolSummary": "Request code review",
                "message": "Long body here",
            })),
        );
        assert_eq!(with_summary.text, "Request code review");
        assert_eq!(with_summary.meta.as_deref(), Some("→ claude/abc-123"));

        let upsert = display_claude_tool_use(
            "mcp__tracker__upsert_issue",
            &json(serde_json::json!({"repo": "example/repo", "title": "Support dark mode", "description": "Details"})),
        );
        assert_eq!(upsert.tool_name.as_deref(), Some("tracker:upsert_issue"));
        assert_eq!(upsert.text, "Support dark mode");
        assert_eq!(upsert.meta, None);

        let bare_target = display_claude_tool_use(
            "mcp__droppen-agents__read_session",
            &json(serde_json::json!({"target": "claude/abc-123", "limit": 5})),
        );
        assert_eq!(bare_target.text, "claude/abc-123");
        assert_eq!(bare_target.meta, None, "do not duplicate target in meta when target is the headline");

        let sealed = display_claude_tool_use(
            "mcp__droppen-agents__send_message",
            &json(serde_json::json!({"target": "claude/abc-123", "message": "gAAAAABmZ2FrZQ"})),
        );
        assert_eq!(sealed.text, "<encrypted 14 chars>");
        assert_eq!(sealed.meta.as_deref(), Some("→ claude/abc-123"));
        assert!(
            sealed.detail.as_deref().is_some_and(|d| !d.contains("gAAAAAB")),
            "encrypted blob must stay redacted in detail too"
        );
    }
}

#[cfg(test)]
mod tool_use_tests;
