//! Transcript-pass tool call state tracking and `item_completed` pairing.

use std::collections::HashMap;

use droppen_base::time::parse_iso_ms;
use droppen_sessions::item_log::ItemLog;
use droppen_sessions::tool_display::{as_display_string, compact, pick_preferred, pretty, redact_encrypted};
use droppen_sessions::util::{first_line_of, make_tool_item, ItemKind, PatchHunk, Role, ToolDisplay, TranscriptItem};
use serde_json::Value;

use super::js_cell::{cell_call, inner_calls, still_running};
use super::patch::{echoed_hunks, file_call, file_changes, file_id, file_result, is_patch, parse_envelope, FileOp, PatchFile};
use super::shell::{collect_parts, command_text, plain, read_output, shell_call, verdict, Outcome};
use super::{
    base_name, display_codex_custom_tool_call, display_codex_function_call, duration_of, file_path_of, stamp_of, str_of, thumbnail, Context, Json,
    LINE, SHELL,
};

// ── items a cell produced ─────────────────────────────────────────────────

/// One call and its result, out of an `item_completed`.
struct Pair {
    id: String,
    call: ToolDisplay,
    result: ToolDisplay,
    patch: Option<Vec<PatchHunk>>,
    images: Option<Vec<String>>,
}

impl Pair {
    fn new(id: String, call: ToolDisplay, result: ToolDisplay) -> Self {
        Self {
            id,
            call,
            result,
            patch: None,
            images: None,
        }
    }
}

/// An MCP result's text, or its error.
fn mcp_result(item: &Json) -> ToolDisplay {
    let wall = duration_of(item);
    if let Some(error) = item.get("error").filter(|error| !error.is_null()) {
        let message = match error {
            Value::Object(error) => str_of(error, "message").map(str::to_owned).unwrap_or_else(|| compact(error)),
            other => as_display_string(Some(other)),
        };
        return verdict(Outcome {
            body: message,
            wall,
            failed: true,
            ..Outcome::default()
        });
    }
    let result = item.get("result").and_then(Value::as_object);
    let mut parts: Vec<String> = Vec::new();
    let mut images = 0usize;
    if let Some(content) = result.and_then(|result| result.get("content")).and_then(Value::as_array) {
        collect_parts(content, &mut parts, &mut images);
    }
    verdict(Outcome {
        body: parts.join("\n"),
        wall,
        failed: result.and_then(|result| result.get("isError")) == Some(&Value::Bool(true))
            || item.get("status").and_then(Value::as_str) == Some("failed"),
        images,
        ..Outcome::default()
    })
}

/// A web search, page open or find-in-page, as Claude's `WebSearch` /
/// `WebFetch` would read.
fn web_pair(id: String, item: &Json) -> Pair {
    let action = item.get("action").and_then(Value::as_object).cloned().unwrap_or_default();
    let query = str_of(item, "query").map(str::to_owned);
    let url = str_of(&action, "url").map(str::to_owned);
    let (tool, text) = match action.get("type").and_then(Value::as_str).unwrap_or("") {
        "open_page" | "openPage" => ("WebFetch", url.or(query).unwrap_or_default()),
        "find_in_page" | "findInPage" => {
            let pattern = str_of(&action, "pattern").unwrap_or("");
            (
                "WebFetch",
                match url {
                    Some(url) => format!("find “{pattern}” in {url}"),
                    None => format!("find “{pattern}”"),
                },
            )
        }
        _ => {
            let queries: Vec<String> = action
                .get("queries")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let text = if queries.is_empty() {
                str_of(&action, "query").map(str::to_owned).or(query).unwrap_or_default()
            } else {
                queries.join(" · ")
            };
            ("WebSearch", text)
        }
    };
    let results: Vec<&Json> = item
        .get("results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .collect();
    // A search is a list of hits; an opened page or a find is what it read.
    let reading = tool == "WebFetch";
    let lines: Vec<String> = results
        .iter()
        .map(|result| {
            let title = str_of(result, "title").unwrap_or("");
            let head = match str_of(result, "url") {
                Some(url) if !title.is_empty() => format!("{} — {url}", first_line_of(title, LINE)),
                Some(url) => url.to_string(),
                None => first_line_of(title, LINE),
            };
            match str_of(result, "snippet").filter(|_| reading) {
                Some(snippet) if head.is_empty() => snippet.trim().to_string(),
                Some(snippet) => format!("{head}\n{}", snippet.trim()),
                None => head,
            }
        })
        .filter(|line| !line.is_empty())
        .collect();
    let result = ToolDisplay::result(
        match (results.len(), reading) {
            (0, _) => "no results".to_string(),
            (_, true) => lines
                .first()
                .map(|line| first_line_of(line, LINE))
                .unwrap_or_else(|| "opened".to_string()),
            (1, false) => "1 result".to_string(),
            (n, false) => format!("{n} results"),
        },
        None,
        (!lines.is_empty()).then(|| lines.join(if reading { "\n\n" } else { "\n" })),
        false,
    );
    Pair::new(id, ToolDisplay::call(tool, first_line_of(&text, LINE), None, None), result)
}

/// The calls and results one `item_completed` stands for — nothing for an
/// item that is not a tool call (messages, reasoning, sub-agent activity).
fn item_pairs(item: &Json, context: Context<'_>) -> Vec<Pair> {
    let id = str_of(item, "id").unwrap_or("item").to_string();
    let status = item.get("status").and_then(Value::as_str);
    let failed_status = matches!(status, Some("failed") | Some("declined") | Some("rejected"));
    match item.get("type").and_then(Value::as_str).unwrap_or("") {
        "CommandExecution" => {
            let command = command_text(item.get("command"));
            let cwd = str_of(item, "cwd").map(file_path_of);
            let call = shell_call(&command, cwd, item.get("parsed_cmd").and_then(Value::as_array));
            let output = ["aggregated_output", "formatted_output"]
                .iter()
                .find_map(|key| item.get(*key).and_then(Value::as_str).filter(|out| !out.is_empty()))
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    [str_of(item, "stdout"), str_of(item, "stderr")]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join("\n")
                });
            let result = verdict(Outcome {
                body: output,
                exit: item.get("exit_code").and_then(Value::as_i64),
                wall: duration_of(item),
                failed: failed_status,
                ..Outcome::default()
            });
            vec![Pair::new(id, call, result)]
        }
        "FileChange" => {
            let failure = failed_status.then(|| {
                [str_of(item, "stderr"), str_of(item, "stdout"), status]
                    .into_iter()
                    .flatten()
                    .next()
                    .unwrap_or("failed")
                    .to_string()
            });
            file_changes(item.get("changes"))
                .into_iter()
                .enumerate()
                .map(|(n, file)| {
                    let mut pair = Pair::new(file_id(&id, n), file_call(&file), file_result(&file, failure.as_deref()));
                    if let FileOp::Update { hunks, .. } = &file.op {
                        pair.patch = hunks.clone();
                    }
                    pair
                })
                .collect()
        }
        "McpToolCall" => {
            let server = str_of(item, "server").unwrap_or("mcp");
            let tool = str_of(item, "tool").unwrap_or("tool");
            let args = item.get("arguments").and_then(Value::as_object).cloned().unwrap_or_default();
            let redacted = redact_encrypted(&args);
            // `node_repl`'s whole argument is a program; it reads as one.
            let detail = match str_of(&args, "code") {
                Some(code) => code.to_string(),
                None => pretty(&redacted),
            };
            let text = if args.is_empty() {
                String::new()
            } else {
                first_line_of(&pick_preferred(&redacted).unwrap_or_else(|| compact(&redacted)), LINE)
            };
            let call = ToolDisplay::call(&format!("{server}:{tool}"), text, None, (!args.is_empty()).then_some(detail));
            vec![Pair::new(id, call, mcp_result(item))]
        }
        "WebSearch" => vec![web_pair(id, item)],
        "Extension" => match item.get("kind").and_then(Value::as_str) {
            Some("web.search") => vec![web_pair(id, item)],
            Some("image_gen.generation") => {
                let prompt = str_of(item, "revisedPrompt").unwrap_or("").to_string();
                let saved = str_of(item, "savedPath").map(str::to_owned);
                let failure = item
                    .get("failure")
                    .filter(|failure| !failure.is_null())
                    .map(|f| as_display_string(Some(f)));
                let result = match (&failure, &saved) {
                    (Some(failure), _) => verdict(Outcome {
                        body: failure.clone(),
                        failed: true,
                        ..Outcome::default()
                    }),
                    (None, Some(saved)) => verdict(plain(format!("generated {}", base_name(saved)))),
                    (None, None) => verdict(Outcome {
                        failed: failed_status,
                        ..Outcome::default()
                    }),
                };
                let mut pair = Pair::new(
                    id,
                    ToolDisplay::call("image_gen", first_line_of(&prompt, LINE), None, Some(prompt)),
                    result,
                );
                // Never `result`: it is the image itself, base64, megabytes of it.
                pair.images = saved.as_deref().and_then(|saved| thumbnail(saved, context));
                vec![pair]
            }
            // `clock.sleep` and anything newer: the direct call it belongs to
            // already has a row, or there is nothing to say about it.
            _ => Vec::new(),
        },
        "ImageView" => {
            let path = str_of(item, "path").map(file_path_of).unwrap_or_default();
            let mut pair = Pair::new(
                id,
                ToolDisplay::call("view_image", path.clone(), None, None),
                verdict(plain(format!("viewed {}", base_name(&path)))),
            );
            pair.images = thumbnail(&path, context);
            vec![pair]
        }
        _ => Vec::new(),
    }
}

// ── the transcript pass ───────────────────────────────────────────────────

/// What a call left to be answered.
#[derive(Debug)]
enum Pending {
    /// One row; its result inherits `tool_name`, and a `view_image` offers its
    /// picture.
    Single { tool_name: Option<String>, image: Option<String> },
    /// An `apply_patch`, one row per file.
    Patch(Vec<PatchFile>),
}

/// The cell whose output has not arrived yet.
#[derive(Debug)]
pub(super) struct OpenCell {
    call_id: String,
    /// Where its own row is in the items: always after what it produced.
    index: usize,
    /// How many inner calls it has produced rows for.
    inner: usize,
    /// When it was called, in epoch milliseconds; see [`OpenCell::made`].
    called_ms: Option<i64>,
    /// The tools its source calls; see [`OpenCell::made`].
    tools: Vec<String>,
    /// Its source, for naming the commands still running when it returns.
    source: String,
    /// What its own `CommandExecution`s ran.
    done: Vec<String>,
}

/// Pairs codex's calls with their results across one pass over a rollout.
///
/// Every call is matched to its output by `call_id`, which is what makes the
/// web draw them as one row. Code-mode cells are folded into the calls they
/// make; see the module docs.
///
/// Kept whole between the parses of a live rollout (the loader's checkpoint),
/// so what it holds lasts as long as the rollout is read: `answered` gains an
/// entry for every output with a `call_id` and never loses one (a call's own
/// item can come after its answer at any distance), and `pending` keeps the
/// calls an interrupted turn never answered, a patch's files included. About
/// a megabyte per ten thousand calls.
#[derive(Debug, Default)]
pub struct CodexTools {
    pending: HashMap<String, Pending>,
    cell: Option<OpenCell>,
    /// A direct `apply_patch`'s own `FileChange`, which knows the line numbers
    /// the envelope does not.
    echoes: HashMap<String, Vec<PatchFile>>,
    /// Direct calls already answered, and whether the answer said the call was
    /// still running — so that call's own item, arriving after the answer, is
    /// either its finish or an echo, and never a second row under its id.
    answered: HashMap<String, bool>,
}

impl CodexTools {
    /// Nothing pending: the start of a rollout.
    pub fn new() -> Self {
        Self::default()
    }

    /// A `function_call`, `custom_tool_call` or `local_shell_call`.
    pub fn call(&mut self, items: &mut ItemLog, payload: &Json, timestamp: Option<&str>, model: Option<&str>) {
        let call_id = str_of(payload, "call_id").or_else(|| str_of(payload, "id")).map(str::to_owned);
        let name = str_of(payload, "name").unwrap_or("tool");
        let display = match payload.get("type").and_then(Value::as_str) {
            Some("custom_tool_call") => {
                let input = payload.get("input").and_then(Value::as_str).unwrap_or("");
                if is_patch(input) {
                    if self.patch_rows(items, call_id.as_deref(), input, timestamp, model) {
                        return;
                    }
                } else if name == "exec" {
                    let display = cell_call(input);
                    if let Some(id) = &call_id {
                        self.cell = Some(OpenCell {
                            call_id: id.clone(),
                            index: items.len(),
                            inner: 0,
                            called_ms: timestamp.and_then(parse_iso_ms),
                            tools: inner_calls(input).into_iter().map(|inner| inner.name).collect(),
                            source: input.to_string(),
                            done: Vec::new(),
                        });
                        self.pending.insert(
                            id.clone(),
                            Pending::Single {
                                tool_name: display.tool_name.clone(),
                                image: None,
                            },
                        );
                    }
                    push_call(items, display, call_id, timestamp, model);
                    return;
                }
                display_codex_custom_tool_call(name, input)
            }
            Some("local_shell_call") => {
                let action = payload.get("action").and_then(Value::as_object).cloned().unwrap_or_default();
                let command = command_text(action.get("command"));
                shell_call(&command, str_of(&action, "working_directory").map(str::to_owned), None)
            }
            _ => {
                let args = payload.get("arguments").and_then(Value::as_str).unwrap_or("{}");
                if name == "apply_patch" {
                    let envelope = serde_json::from_str::<Value>(args).ok().and_then(|args| {
                        ["input", "patch"]
                            .iter()
                            .find_map(|key| args.get(*key).and_then(Value::as_str).map(str::to_owned))
                    });
                    if let Some(envelope) = envelope.filter(|envelope| is_patch(envelope)) {
                        if self.patch_rows(items, call_id.as_deref(), &envelope, timestamp, model) {
                            return;
                        }
                    }
                }
                display_codex_function_call(name, payload.get("namespace").and_then(Value::as_str), args)
            }
        };
        if let Some(id) = &call_id {
            let image = (display.tool_name.as_deref() == Some("view_image")).then(|| display.text.clone());
            self.pending.insert(
                id.clone(),
                Pending::Single {
                    tool_name: display.tool_name.clone(),
                    image,
                },
            );
        }
        push_call(items, display, call_id, timestamp, model);
    }

    /// One row per file an `apply_patch` envelope touches; `false` when it
    /// names none, and the caller shows the envelope as it is.
    fn patch_rows(&mut self, items: &mut ItemLog, call_id: Option<&str>, envelope: &str, timestamp: Option<&str>, model: Option<&str>) -> bool {
        let files = parse_envelope(envelope);
        if files.is_empty() {
            return false;
        }
        for (n, file) in files.iter().enumerate() {
            push_call(items, file_call(file), call_id.map(|id| file_id(id, n)), timestamp, model);
        }
        if let Some(id) = call_id {
            self.pending.insert(id.to_string(), Pending::Patch(files));
        }
        true
    }

    /// A `function_call_output` or `custom_tool_call_output`.
    pub fn output(&mut self, items: &mut ItemLog, payload: &Json, timestamp: Option<&str>, context: Context<'_>) {
        let call_id = str_of(payload, "call_id").map(str::to_owned);
        let outcome = read_output(payload.get("output"));

        if let Some(cell) = self.cell.take_if(|cell| Some(&cell.call_id) == call_id.as_ref()) {
            if is_last_row(items, &cell) && !outcome.failed && !outcome.cell_running {
                // Its inner calls, and the commands it left running, said
                // everything a finished cell has to say. Only ever the last
                // item goes, so nothing a client holds moves.
                let yielded = outcome.printed.iter().filter(|printed| printed.session.is_some()).count();
                let running = match yielded {
                    0 => Some(Vec::new()),
                    n => still_running(&cell.source, &cell.done, n),
                };
                if let Some(running) = running.filter(|running| cell.inner + running.len() > 0) {
                    self.pending.remove(&cell.call_id);
                    let own = items.pop().expect("the cell's row is the last item");
                    let printed = outcome.printed.into_iter().filter(|printed| printed.session.is_some());
                    for ((command, workdir), printed) in running.into_iter().zip(printed) {
                        let id = format!("{}#{}", cell.call_id, printed.session.as_deref().unwrap_or_default());
                        push_call(
                            items,
                            shell_call(&command, workdir, None),
                            Some(id.clone()),
                            own.timestamp.0.as_deref(),
                            own.model.as_deref(),
                        );
                        let mut result = verdict(printed);
                        result.tool_name = Some(SHELL.to_string());
                        let mut item = make_tool_item(Role::User, ItemKind::ToolResult, result, timestamp);
                        item.result_of = Some(id);
                        items.push(item);
                    }
                    return;
                }
            }
        }
        if let Some(id) = &call_id {
            self.answered.insert(id.clone(), outcome.exit.is_none() && outcome.session.is_some());
        }

        match call_id.as_ref().and_then(|id| self.pending.remove(id)) {
            Some(Pending::Patch(files)) => {
                let id = call_id.unwrap_or_default();
                let echo = self.echoes.remove(&id).unwrap_or_default();
                let display = verdict(outcome);
                let failed = display.is_error
                    || (display.meta.is_none() && {
                        let head = display.text.to_lowercase();
                        head.contains("error") || head.contains("failed")
                    });
                let failure = failed.then(|| display.detail.clone().unwrap_or_else(|| display.text.clone()));
                for (n, file) in files.iter().enumerate() {
                    let mut result = file_result(file, failure.as_deref());
                    result.tool_name = file_call(file).tool_name;
                    let mut item = make_tool_item(Role::User, ItemKind::ToolResult, result, timestamp);
                    item.result_of = Some(file_id(&id, n));
                    item.structured_patch = match &file.op {
                        FileOp::Update { .. } if !failed => echoed_hunks(&echo, &file.path),
                        _ => None,
                    };
                    items.push(item);
                }
            }
            pending => {
                let (tool_name, image) = match pending {
                    Some(Pending::Single { tool_name, image }) => (tool_name, image),
                    _ => (None, None),
                };
                let mut display = verdict(outcome);
                display.tool_name = tool_name;
                let mut item = make_tool_item(Role::User, ItemKind::ToolResult, display, timestamp);
                item.images = image.and_then(|path| thumbnail(&path, context));
                item.result_of = call_id;
                items.push(item);
            }
        }
    }

    /// An `event_msg` `item_completed`: the record of a call a cell made.
    pub fn item_completed(&mut self, items: &mut ItemLog, event: &Json, timestamp: Option<&str>, model: Option<&str>, context: Context<'_>) {
        let Some(item) = event.get("item").and_then(Value::as_object) else {
            return;
        };
        let mut renamed: Option<Json> = None;
        if let Some(id) = str_of(item, "id") {
            if let Some(pending) = self.pending.get(id) {
                // A direct call's own item: the call already has its row. A
                // patch's is worth keeping for the line numbers it carries.
                if matches!(pending, Pending::Patch(_)) && item.get("type").and_then(Value::as_str) == Some("FileChange") {
                    self.echoes.insert(id.to_string(), file_changes(item.get("changes")));
                }
                return;
            }
            match self.answered.get_mut(id) {
                // Answered "still running": this is it finishing, which is news,
                // under an id of its own beside the call's.
                Some(running) if *running => {
                    *running = false;
                    let mut finished = item.clone();
                    finished.insert("id".to_string(), Value::String(format!("{id}#finished")));
                    renamed = Some(finished);
                }
                // Answered already: an echo that lost the race to the answer.
                Some(_) => return,
                None => {}
            }
        }
        let item = renamed.as_ref().unwrap_or(item);
        let pairs = item_pairs(item, context);
        if pairs.is_empty() {
            return;
        }
        let started_ms = event.get("started_at_ms").and_then(Value::as_i64);
        let ours = self.cell.as_ref().is_some_and(|cell| cell.made(item, started_ms));
        let ran = (ours && item.get("type").and_then(Value::as_str) == Some("CommandExecution")).then(|| command_text(item.get("command")));
        let started = stamp_of(event.get("started_at_ms")).or_else(|| timestamp.map(str::to_owned));
        let finished = stamp_of(event.get("completed_at_ms")).or_else(|| timestamp.map(str::to_owned));
        let mut rows: Vec<TranscriptItem> = Vec::with_capacity(pairs.len() * 2);
        for pair in pairs {
            let tool_name = pair.call.tool_name.clone();
            let mut use_item = make_tool_item(Role::Assistant, ItemKind::ToolUse, pair.call, started.as_deref());
            use_item.tool_use_id = Some(pair.id.clone());
            use_item.model = model.map(str::to_owned);
            let mut result = pair.result;
            result.tool_name = tool_name;
            let mut result_item = make_tool_item(Role::User, ItemKind::ToolResult, result, finished.as_deref());
            result_item.result_of = Some(pair.id);
            result_item.structured_patch = pair.patch;
            result_item.images = pair.images;
            rows.push(use_item);
            rows.push(result_item);
        }
        match self.cell.as_mut().filter(|cell| is_last_row(items, cell)) {
            // Ahead of the cell's own row, which stays the newest item.
            Some(cell) => {
                let count = rows.len();
                items.insert(cell.index, rows);
                cell.index += count;
                if ours {
                    cell.inner += 1;
                    cell.done.extend(ran);
                }
            }
            // No cell, or one that something else has since been written
            // after — an interrupted turn's, whose output is never coming.
            // What finishes now is news in its own right, at the end.
            None => {
                self.cell = None;
                for row in rows {
                    items.push(row);
                }
            }
        }
    }

    /// A `web_search_call` response item: the hosted search, which has no output
    /// of its own to pair with.
    pub fn web_search_call(&mut self, items: &mut ItemLog, payload: &Json, timestamp: Option<&str>, model: Option<&str>) {
        // Pairing is by id, so a search the CLI wrote without one still gets
        // one of its own.
        let id = str_of(payload, "id")
            .or_else(|| str_of(payload, "call_id"))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("web_search@{}", items.len()));
        let pair = web_pair(id, payload);
        let tool_name = pair.call.tool_name.clone();
        push_call(items, pair.call, Some(pair.id.clone()), timestamp, model);
        if let Some(status) = str_of(payload, "status").filter(|status| *status != "in_progress") {
            // The result names the tool the search call did, unlike most
            // results, which inherit it when the transcript parser pairs them.
            let result = ToolDisplay {
                tool_name,
                ..ToolDisplay::result(status.to_string(), None, None, matches!(status, "failed" | "incomplete"))
            };
            let mut item = make_tool_item(Role::User, ItemKind::ToolResult, result, timestamp);
            item.result_of = Some(pair.id);
            items.push(item);
        }
    }
}

impl OpenCell {
    /// Whether this cell made the call an `item_completed` reports, rather than
    /// an earlier call finishing while it happens to be open.
    ///
    /// A command an earlier cell left running completes whenever it completes,
    /// often while a later cell — a `write_stdin` poll, a plan update — is
    /// open. Counting it as that cell's would have the cell's own row taken for
    /// redundant and dropped, and with it the only record of what the poll saw.
    /// Two tests tell them apart, both measured on every rollout on this
    /// machine:
    ///
    /// * **When it started.** The event's `started_at_ms` is when the *call*
    ///   started. All 6 336 items a cell made started at or after the cell was
    ///   called; all 522 that started before it were an earlier call's, nearly
    ///   all a session an earlier cell had already reported running.
    /// * **What the cell calls.** Each kind of item comes from one tool — a
    ///   `CommandExecution` from `exec_command`, a `FileChange` from
    ///   `apply_patch` — and every item a cell made came from a tool its source
    ///   names. A cell that only updates a plan did not run a command.
    ///
    /// Either test failing keeps the cell's row, which costs a row and never
    /// loses one.
    pub(super) fn made(&self, item: &Json, started_ms: Option<i64>) -> bool {
        if let (Some(called), Some(started)) = (self.called_ms, started_ms) {
            if started < called {
                return false;
            }
        }
        let calls = |prefix: &str| self.tools.iter().any(|name| name.starts_with(prefix));
        match item.get("type").and_then(Value::as_str).unwrap_or("") {
            "CommandExecution" => calls("exec_command"),
            "FileChange" => calls("apply_patch"),
            "ImageView" => calls("view_image"),
            "McpToolCall" => calls("mcp__"),
            "WebSearch" => calls("web__"),
            "Extension" => match item.get("kind").and_then(Value::as_str) {
                Some("web.search") => calls("web__"),
                Some("image_gen.generation") => calls("image_gen"),
                _ => true,
            },
            _ => true,
        }
    }
}

/// Whether the open cell's own row is still the newest item.
fn is_last_row(items: &ItemLog, cell: &OpenCell) -> bool {
    cell.index + 1 == items.len()
        && items
            .get(cell.index)
            .is_some_and(|row| row.tool_use_id.as_deref() == Some(cell.call_id.as_str()))
}

fn push_call(items: &mut ItemLog, display: ToolDisplay, id: Option<String>, timestamp: Option<&str>, model: Option<&str>) {
    let mut item = make_tool_item(Role::Assistant, ItemKind::ToolUse, display, timestamp);
    item.tool_use_id = id;
    item.model = model.map(str::to_owned);
    items.push(item);
}
