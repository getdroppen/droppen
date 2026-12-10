//! Codex tool calls, read into the shapes Claude's tools already render as.
//!
//! Codex records a tool call in two quite different ways, and which one a
//! rollout uses depends on whether *code mode* is on — which it is for nearly
//! every rollout this machine's CLI has written since 0.148:
//!
//! * **Code mode.** The model has one freeform tool, `exec`, whose input is a
//!   JavaScript cell that calls the real tools — `tools.exec_command(…)`,
//!   `tools.apply_patch(…)`, `tools.mcp__server__tool(…)`, any number of them per
//!   cell. The `custom_tool_call` says nothing structured about what ran, and its
//!   output is whatever the cell printed. What ran is written separately: one
//!   `event_msg` `item_completed` per inner call — `CommandExecution`,
//!   `FileChange`, `McpToolCall`, `WebSearch`, `ImageView`, `Extension` — between
//!   the cell and its output. Those items are the record, and they are what
//!   Codex's own app draws.
//! * **Direct calls.** `function_call` / `custom_tool_call` / `local_shell_call`
//!   (`exec_command`, `shell`, `apply_patch`, `update_plan`, the collaboration
//!   tools…), each answered by an output carrying the same `call_id`. Code-mode
//!   rollouts still use these for the tools that live outside the cell, and a
//!   client that leaves code mode off gets nothing else.
//!
//! Either way what comes out is the pair a Claude `tool_use` makes: a call with
//! `toolUseId` and a result with `resultOf`, named and summarised the way the web
//! already draws Claude's tools. A command reads as what it did — codex's own
//! `parsed_cmd` says "Read ledger.rs" where it can, and the command line says it
//! otherwise — with its working directory as the caption and the exit code and
//! wall time on the result. An edit is an `Edit` / `MultiEdit` / `Write` per
//! file, with the hunks codex recorded as the result's `structuredPatch`. A plan
//! is a checklist.
//!
//! # A cell is the calls inside it
//!
//! A cell's own row can only say "some JavaScript ran", so it is shown for as
//! long as that is all there is to say. It is kept *after* everything the cell
//! has produced so far — always the newest item while the cell runs, which is
//! what keeps the step in flight visible, and means a live delta only ever
//! rewrites the tail — and it leaves when the cell finishes, unless it is the
//! only record of what happened: a cell that called nothing with an item of its
//! own (plain JavaScript, a plan update, a poll of a running process), one that
//! failed, or one still running in the background. A command the cell started
//! and left running has no item yet — it gets one when it finishes, whenever
//! that is — so it takes a row of its own in the cell's place, answered "running
//! in the background" with what it had printed so far; see [`js_cell::still_running`].
//! Which items a cell made is decided by [`tracker::OpenCell::made`], because a command
//! an earlier cell left running finishes while whichever cell is open.
//!
//! # Echoes
//!
//! An `item_completed` is never a second copy of something already drawn, with
//! one exception that is recognised by id: a *direct* call's own item (a
//! `SubAgentActivity`, a `clock.sleep`, an `exec_command`'s `CommandExecution`)
//! carries that call's `call_id`, and the call already has its row — unless the
//! call was answered "still running", when its item is it finishing, and gets a
//! row under `<call_id>#finished`. The older
//! `exec_command_end` / `patch_apply_end` family of `event_msg`s, which echo
//! the response items one for one, is never read at all.

use std::path::Path;

use droppen_base::time::iso8601;
use droppen_sessions::mentions::resolve_within_home;
use droppen_sessions::tool_display::{as_display_string, compact, pick_preferred, pretty, redact_encrypted, shorten_tool_name};
use droppen_sessions::util::{first_line_of, is_renderable_image, ToolDisplay};
use serde_json::{Map, Value};

mod js_cell;
mod patch;
mod shell;
mod tracker;

pub use shell::display_codex_tool_output;
pub use tracker::CodexTools;

use js_cell::cell_call;
use patch::{is_patch, patch_file_list, plan_call, questions_call, steps_of};
use shell::{command_text, shell_call, stdin_call};

#[cfg(test)]
use droppen_sessions::util::{ItemKind, TranscriptItem};
#[cfg(test)]
use patch::{file_call, parse_envelope, FileOp};
#[cfg(test)]
use shell::explored;

type Json = Map<String, Value>;

/// What a command row is called, whichever of codex's several command tools
/// ran it: `exec_command`, `shell`, `shell_command`, `local_shell_call`, or a
/// cell's `CommandExecution`. One name, so a run of them folds under one count.
const SHELL: &str = "shell";
/// A code-mode cell that cannot be described by one tool it called.
const CELL: &str = "js";
/// How far a one-line summary runs before it is ellipsised.
const LINE: usize = 180;

/// Where relative paths resolve and which paths may become thumbnails.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// The home directory; nothing outside it can be served as an image.
    pub home: &'a Path,
    /// The session's working directory, from its `session_meta`.
    pub cwd: Option<&'a str>,
}

fn str_of<'a>(map: &'a Json, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str).filter(|value| !value.trim().is_empty())
}

/// The last component of a path, for a verdict like `updated ledger.rs`.
fn base_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

/// A millisecond stamp from an event, in the transcript's own ISO-8601 form.
fn stamp_of(ms: Option<&Value>) -> Option<String> {
    let ms = ms?.as_u64()?;
    Some(iso8601(std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms)))
}

/// `1.2s`, or `3m 05s` once a call runs past a minute.
fn seconds(wall: f64) -> String {
    if wall < 60.0 {
        format!("{wall:.1}s")
    } else {
        let whole = wall.round() as u64;
        format!("{}m {:02}s", whole / 60, whole % 60)
    }
}

/// Codex's `{secs, nanos}` duration, or a bare millisecond count.
fn duration_of(item: &Json) -> Option<f64> {
    if let Some(Value::Object(duration)) = item.get("duration") {
        let secs = duration.get("secs").and_then(Value::as_f64).unwrap_or(0.0);
        let nanos = duration.get("nanos").and_then(Value::as_f64).unwrap_or(0.0);
        return Some(secs + nanos / 1e9);
    }
    ["durationMs", "duration_ms"]
        .iter()
        .find_map(|key| item.get(*key).and_then(Value::as_f64))
        .map(|ms| ms / 1000.0)
}

/// A `file://` URL as the path it names; anything else as it came.
///
/// Codex writes a `CommandExecution`'s `cwd` and an `ImageView`'s `path` as
/// URLs, percent-encoded — a directory named `api工具` arrives as
/// `api%E5%B7%A5%E5%85%B7`.
fn file_path_of(raw: &str) -> String {
    let Some(rest) = raw.strip_prefix("file://") else {
        return raw.to_string();
    };
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                out.push(byte);
                index += 3;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An image a result can offer as a thumbnail: one a browser draws, inside
/// the home directory `/api/fs/download` is willing to serve.
fn thumbnail(path: &str, context: Context<'_>) -> Option<Vec<String>> {
    if !is_renderable_image(Path::new(path)) {
        return None;
    }
    let resolved = resolve_within_home(context.home, path, context.cwd.map(Path::new))?;
    Some(vec![resolved.to_string_lossy().into_owned()])
}

// ── direct calls ──────────────────────────────────────────────────────────

/// `30s`, from a millisecond argument.
fn millis_text(input: &Json, key: &str) -> Option<String> {
    input.get(key).and_then(Value::as_f64).map(|ms| seconds(ms / 1000.0))
}

/// A `custom_tool_call`'s row: a patch envelope, a code-mode cell, or a
/// freeform tool nothing here knows, shown by its first line.
pub fn display_codex_custom_tool_call(name: &str, input: &str) -> ToolDisplay {
    if is_patch(input) {
        return ToolDisplay::call("apply_patch", patch_file_list(input), None, Some(input.to_string()));
    }
    if name == "exec" {
        return cell_call(input);
    }
    ToolDisplay::call(name, first_line_of(input, LINE), None, Some(input.to_string()))
}

/// A `function_call`: `arguments` is a JSON-encoded string, and `namespace`
/// names the family a newer CLI files a tool under (`collaboration`, `clock`,
/// or an MCP server).
pub fn display_codex_function_call(name: &str, namespace: Option<&str>, args: &str) -> ToolDisplay {
    let Ok(Value::Object(input)) = serde_json::from_str::<Value>(args) else {
        return ToolDisplay::call(name, first_line_of(args, LINE), None, Some(args.to_string()));
    };
    let field = |key: &str| str_of(&input, key).map(str::to_owned);
    match name {
        "exec_command" | "shell_command" | "shell" | "container.exec" | "local_shell" => {
            let command = command_text(input.get("cmd").or_else(|| input.get("command")));
            return shell_call(&command, field("workdir").or_else(|| field("working_directory")), None);
        }
        "write_stdin" => {
            let session = input.get("session_id").map(|id| as_display_string(Some(id)));
            return stdin_call(session, field("chars"));
        }
        "update_plan" => {
            let steps = steps_of(input.get("plan"));
            if !steps.is_empty() {
                return plan_call(&steps, field("explanation"));
            }
        }
        "view_image" => return ToolDisplay::call("view_image", field("path").unwrap_or_default(), None, None),
        "request_user_input" | "request_user_input_async" => return questions_call(name, &input),
        "sleep" => return ToolDisplay::call(name, millis_text(&input, "duration_ms").unwrap_or_default(), None, None),
        "wait_agent" => return ToolDisplay::call(name, millis_text(&input, "timeout_ms").unwrap_or_default(), None, None),
        "wait" if input.contains_key("cell_id") => {
            return ToolDisplay::call(name, format!("cell {}", as_display_string(input.get("cell_id"))), None, None);
        }
        "spawn_agent" | "send_message" | "followup_task" | "send_input" => {
            // The message itself is usually a fernet blob, so who it went to is
            // the readable part of the call.
            let redacted = redact_encrypted(&input);
            let text = match (field("task_name").or_else(|| field("agent_type")), field("target")) {
                (Some(task), _) => task,
                (None, Some(target)) => format!("→ {target}"),
                (None, None) => str_of(&redacted, "message").map(|m| first_line_of(m, LINE)).unwrap_or_default(),
            };
            return ToolDisplay::call(name, text, None, Some(pretty(&redacted)));
        }
        _ => {}
    }
    // An MCP tool, under whichever spelling the CLI used: `mcp__server__tool`,
    // `server__tool`, or `tool` in an `mcp__server__` namespace.
    let tool_name = match namespace.filter(|space| space.starts_with("mcp__")) {
        Some(space) => format!("{}:{name}", space.trim_start_matches("mcp__").trim_end_matches('_')),
        None if name.starts_with("mcp__") => shorten_tool_name(name),
        None => match name.split_once("__") {
            Some((server, tool)) if !server.is_empty() && !tool.is_empty() => format!("{server}:{tool}"),
            _ => name.to_string(),
        },
    };
    if input.is_empty() {
        return ToolDisplay::call(&tool_name, String::new(), None, None);
    }
    let redacted = redact_encrypted(&input);
    ToolDisplay::call(
        &tool_name,
        first_line_of(&pick_preferred(&redacted).unwrap_or_else(|| compact(&redacted)), LINE),
        field("task_name"),
        Some(pretty(&redacted)),
    )
}

#[cfg(test)]
mod tests;
