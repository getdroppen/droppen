//! Shell command and stdin display formatting, and Codex tool output envelope
//! parsing.

use std::sync::OnceLock;

use droppen_sessions::tool_display::as_display_string;
use droppen_sessions::util::{first_line_of, ToolDisplay};
use serde_json::Value;

use super::{base_name, seconds, str_of, LINE, SHELL};

// ── commands ──────────────────────────────────────────────────────────────

/// What a shell ran: the script inside `zsh -lc …`, or the argv joined.
pub(super) fn command_text(command: Option<&Value>) -> String {
    match command {
        Some(Value::String(line)) => line.clone(),
        Some(Value::Array(argv)) => {
            let parts: Vec<&str> = argv.iter().filter_map(Value::as_str).collect();
            if let [shell, flag, script] = parts.as_slice() {
                let shell = shell.rsplit('/').next().unwrap_or(shell);
                if matches!(shell, "sh" | "bash" | "zsh" | "dash" | "fish") && flag.starts_with('-') && flag.ends_with('c') {
                    return (*script).to_string();
                }
            }
            parts.iter().map(|part| quote_arg(part)).collect::<Vec<_>>().join(" ")
        }
        _ => String::new(),
    }
}

/// One argv entry as a shell would need it typed.
fn quote_arg(arg: &str) -> String {
    let bare = !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c));
    if bare {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

/// What codex's own `parsed_cmd` says a command did, when it says it plainly.
///
/// The CLI classifies every command it runs — `read`, `list_files`, `search`,
/// or `unknown` — and its own interface prints the classification instead of
/// the command ("Read ledger.rs"), because `sed -n '1,285p' zhang-core/src/
/// ledger.rs` is the command's business and reading a file is what happened.
/// One `unknown` part and the summary would be a guess, so the command line
/// speaks for itself instead.
pub(super) fn explored(parsed: &[Value]) -> Option<String> {
    let mut reads: Vec<String> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    for part in parsed {
        let part = part.as_object()?;
        let path = str_of(part, "path");
        match part.get("type").and_then(Value::as_str)? {
            "read" => {
                let name = str_of(part, "name").or(path.map(base_name))?.to_string();
                if !reads.contains(&name) {
                    reads.push(name);
                }
            }
            "list_files" => rest.push(match path {
                Some(path) => format!("List {path}"),
                None => "List files".to_string(),
            }),
            "search" => rest.push(match (str_of(part, "query"), path) {
                (Some(query), Some(path)) => format!("Search {query} in {path}"),
                (Some(query), None) => format!("Search {query}"),
                (None, Some(path)) => format!("Search {path}"),
                (None, None) => "Search".to_string(),
            }),
            _ => return None,
        }
    }
    let mut parts = Vec::new();
    if !reads.is_empty() {
        parts.push(format!("Read {}", reads.join(", ")));
    }
    parts.extend(rest);
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A command row: what it did on the line, the directory as the caption, the
/// whole command in the fold.
///
/// Never `$ `-prefixed. That prefix is how the web recognises a Claude `Bash`
/// call that came without a description, and puts the tool name on the row
/// instead — and a codex command never comes with one, so every row of a
/// session read `exec`.
pub(super) fn shell_call(command: &str, cwd: Option<String>, parsed: Option<&Vec<Value>>) -> ToolDisplay {
    let text = parsed.and_then(|parsed| explored(parsed)).unwrap_or_else(|| {
        let more = if command.trim().contains('\n') { " ⋯" } else { "" };
        format!("{}{more}", first_line_of(command, LINE))
    });
    ToolDisplay::call(
        SHELL,
        text,
        cwd.filter(|cwd| !cwd.trim().is_empty()),
        (!command.trim().is_empty()).then(|| command.to_string()),
    )
}

/// A `write_stdin` call: a poll when it sends nothing, which it nearly always does.
pub(super) fn stdin_call(session: Option<String>, chars: Option<String>) -> ToolDisplay {
    let session = session.map(|id| format!("session {id}")).unwrap_or_else(|| "session".to_string());
    let text = match chars.filter(|chars| !chars.is_empty()) {
        Some(chars) => format!("send {} → {session}", serde_json::to_string(&chars).unwrap_or_default()),
        None => format!("poll {session}"),
    };
    ToolDisplay::call("write_stdin", text, None, None)
}

// ── outputs ───────────────────────────────────────────────────────────────

/// What an output said about how the call went, once its header is read off.
#[derive(Debug, Default)]
pub(super) struct Outcome {
    pub(super) body: String,
    pub(super) exit: Option<i64>,
    /// Seconds the call took, when the output said.
    pub(super) wall: Option<f64>,
    /// Still going: the process session or cell a later call polls.
    pub(super) running: Option<String>,
    /// The process session a still-running command answered with, which is
    /// the `process_id` its `CommandExecution` carries when it finishes.
    pub(super) session: Option<String>,
    /// The cell itself is still running (`Script running with cell ID …`),
    /// rather than some command it started.
    pub(super) cell_running: bool,
    /// Each command result a cell printed, in the order it printed them.
    pub(super) printed: Vec<Outcome>,
    pub(super) failed: bool,
    /// `input_image` parts, which are base64 and never carried.
    pub(super) images: usize,
    /// The row's line when the body's own first line would say nothing — a
    /// pretty-printed object opens with `{`.
    pub(super) headline: Option<String>,
}

/// The header a code-mode cell's output opens with.
fn cell_header() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"^Script (completed|failed|running with cell ID (\S+))\nWall time ([\d.]+) seconds\n(?:Output:\n)?")
            .expect("valid cell header")
    })
}

/// Read a direct call's header off its output, when it has one:
///
/// ```text
/// Chunk ID: fdbc3f                  Exit code: 0
/// Wall time: 0.4848 seconds         Wall time: 0 seconds
/// Process exited with code 0        Output:
/// Original token count: 27          Success. Updated the following files: …
/// Output:
/// …
/// ```
///
/// `None` when the first line is not one of these: an output is only a header
/// when it opens with one.
fn shell_header(text: &str) -> Option<Outcome> {
    static WALL: OnceLock<regex::Regex> = OnceLock::new();
    let wall_re = WALL.get_or_init(|| regex::Regex::new(r"^Wall time:? ([\d.]+) seconds?$").expect("valid wall time"));
    let mut outcome = Outcome::default();
    let mut matched = false;
    let mut lines = text.split('\n');
    let mut body: Vec<&str> = Vec::new();
    for line in lines.by_ref() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed == "Output:" {
            break;
        }
        if let Some(code) = trimmed
            .strip_prefix("Process exited with code ")
            .or_else(|| trimmed.strip_prefix("Exit code: "))
        {
            outcome.exit = code.trim().parse().ok();
        } else if let Some(session) = trimmed.strip_prefix("Process running with session ID ") {
            outcome.running = Some(format!("session {}", session.trim()));
            outcome.session = Some(session.trim().to_string());
        } else if let Some(caps) = wall_re.captures(trimmed) {
            outcome.wall = caps[1].parse().ok();
        } else if !(trimmed.starts_with("Chunk ID: ") || trimmed.starts_with("Original token count: ") || trimmed.starts_with("Total output lines: "))
        {
            // The first line that is not a header field is where the body
            // starts — `sleep` writes no `Output:` marker before its sentence.
            if !matched {
                return None;
            }
            body.push(line);
            break;
        }
        matched = true;
    }
    if !matched {
        return None;
    }
    body.extend(lines);
    outcome.body = body.join("\n");
    Some(outcome)
}

/// An exec envelope — `{"chunk_id", "exit_code" | "session_id", "output"}` as
/// code mode returns a command, or `{"output", "metadata": {"exit_code"}}` as
/// the old `shell` tool did — or one of the `Promise.allSettled` wrappers a
/// cell puts around it.
fn envelope(value: &Value) -> Option<Outcome> {
    let object = value.as_object()?;
    for wrapper in ["value", "result"] {
        if let Some(inner) = object
            .get(wrapper)
            .filter(|_| object.contains_key("i") || object.contains_key("index") || object.contains_key("status"))
        {
            return envelope(inner);
        }
    }
    if object.get("status").and_then(Value::as_str) == Some("rejected") {
        let reason = object.get("reason").map(|reason| as_display_string(Some(reason))).unwrap_or_default();
        return Some(Outcome {
            body: reason,
            failed: true,
            ..Outcome::default()
        });
    }
    let output = object.get("output").and_then(Value::as_str)?;
    let metadata = object.get("metadata").and_then(Value::as_object);
    if !(object.contains_key("exit_code") || object.contains_key("chunk_id") || object.contains_key("session_id") || metadata.is_some()) {
        return None;
    }
    let exit = object
        .get("exit_code")
        .or_else(|| metadata.and_then(|meta| meta.get("exit_code")))
        .and_then(Value::as_i64);
    let session = exit
        .is_none()
        .then(|| object.get("session_id").map(|id| as_display_string(Some(id))))
        .flatten();
    Some(Outcome {
        body: output.replace("\r\n", "\n"),
        exit,
        wall: object
            .get("wall_time_seconds")
            .or_else(|| metadata.and_then(|meta| meta.get("duration_seconds")))
            .and_then(Value::as_f64),
        running: session.as_ref().map(|id| format!("session {id}")),
        session,
        ..Outcome::default()
    })
}

/// Unwrap every envelope in one printed part, whole or line by line — a
/// truncated cell prints several on separate lines under a warning.
fn unwrap_part(part: &str, found: &mut Vec<Outcome>) -> String {
    let trimmed = part.trim();
    if trimmed.starts_with('{') {
        if let Some(outcome) = serde_json::from_str::<Value>(trimmed).ok().as_ref().and_then(envelope) {
            let body = outcome.body.clone();
            found.push(outcome);
            return body;
        }
    }
    if !part.contains("\n{") {
        return part.to_string();
    }
    part.split('\n')
        .map(|line| {
            let candidate = line.trim();
            match candidate
                .starts_with('{')
                .then(|| serde_json::from_str::<Value>(candidate).ok())
                .flatten()
                .as_ref()
                .and_then(envelope)
            {
                Some(outcome) => {
                    let body = outcome.body.trim_end().to_string();
                    found.push(outcome);
                    body
                }
                None => line.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Everything an output can be — a string, a list of `input_text` /
/// `input_image` parts, an object — read down to one [`Outcome`].
pub(super) fn read_output(output: Option<&Value>) -> Outcome {
    let mut parts: Vec<String> = Vec::new();
    let mut images = 0usize;
    match output {
        Some(Value::String(text)) => {
            let trimmed = text.trim_start();
            match trimmed.starts_with('[').then(|| serde_json::from_str::<Value>(text).ok()).flatten() {
                Some(Value::Array(list)) => collect_parts(&list, &mut parts, &mut images),
                _ => parts.push(text.clone()),
            }
        }
        Some(Value::Array(list)) => collect_parts(list, &mut parts, &mut images),
        Some(Value::Object(map)) => match map.get("content").and_then(Value::as_str) {
            Some(content) => parts.push(content.to_string()),
            None => parts.push(serde_json::to_string_pretty(map).unwrap_or_default()),
        },
        _ => {}
    }

    let mut outcome = Outcome::default();
    // A cell's header is its own first part; what the cell printed follows.
    if let Some(first) = parts.first().cloned() {
        if let Some(caps) = cell_header().captures(&first) {
            outcome.failed = &caps[1] == "failed";
            outcome.running = caps.get(2).map(|cell| format!("cell {}", cell.as_str()));
            outcome.cell_running = outcome.running.is_some();
            outcome.wall = caps[3].parse().ok();
            parts[0] = first[caps[0].len()..].to_string();
            let mut found: Vec<Outcome> = Vec::new();
            let printed: Vec<String> = parts
                .iter()
                .filter(|part| !part.trim().is_empty())
                .map(|part| unwrap_part(part, &mut found))
                .collect();
            outcome.body = printed.join("\n");
            if found.iter().any(|inner| inner.failed) {
                outcome.failed = true;
            }
            // One command's code is the cell's; several have no one code. But
            // any one of them still running is enough for the cell's answer to
            // say so — a fan-out of four where the fourth yielded did not finish.
            if let [only] = found.as_slice() {
                outcome.exit = only.exit;
            }
            if outcome.running.is_none() {
                outcome.running = found.iter().find_map(|inner| inner.running.clone());
            }
            outcome.printed = found;
            outcome.images = images;
            return outcome;
        }
    }

    let text = parts.join("\n");
    let trimmed = text.trim_start();
    if let Some(found) = shell_header(trimmed) {
        outcome = found;
    } else if let Some(found) = trimmed
        .starts_with('{')
        .then(|| serde_json::from_str::<Value>(trimmed).ok())
        .flatten()
        .as_ref()
        .and_then(|value| envelope(value).or_else(|| value.is_object().then(|| object_outcome(value))))
    {
        outcome = found;
    } else {
        outcome.body = text;
    }
    outcome.images = images;
    outcome
}

/// An outcome that is only its text.
pub(super) fn plain(body: String) -> Outcome {
    Outcome { body, ..Outcome::default() }
}

/// A JSON object answer: pretty in the fold, one compact line on the row.
fn object_outcome(value: &Value) -> Outcome {
    Outcome {
        body: serde_json::to_string_pretty(value).unwrap_or_default(),
        headline: Some(value.to_string()),
        ..Outcome::default()
    }
}

/// The text of every part, in order, and a count of the image parts.
pub(super) fn collect_parts(list: &[Value], parts: &mut Vec<String>, images: &mut usize) {
    for part in list {
        match part.get("type").and_then(Value::as_str) {
            Some("input_image") | Some("image") => *images += 1,
            _ => {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                }
            }
        }
    }
}

/// The result row for an outcome: the first line of output, the exit code and
/// wall time as the caption, the whole output in the fold.
///
/// `exit N` in the caption is what the web reads the row's status off, so it
/// is spelled exactly that way and comes first.
pub(super) fn verdict(outcome: Outcome) -> ToolDisplay {
    let mut body = outcome.body.replace("\r\n", "\n").trim().to_string();
    if outcome.images > 0 {
        let note = format!("[{} image{}]", outcome.images, if outcome.images > 1 { "s" } else { "" });
        body = if body.is_empty() { note } else { format!("{body}\n{note}") };
    }
    let mut meta: Vec<String> = Vec::new();
    if let Some(code) = outcome.exit {
        meta.push(format!("exit {code}"));
    }
    if let Some(running) = &outcome.running {
        meta.push(format!("running · {running}"));
    }
    if let Some(wall) = outcome.wall.filter(|wall| *wall >= 0.1) {
        meta.push(seconds(wall));
    }
    let failed = outcome.failed || outcome.exit.is_some_and(|code| code != 0);
    // Spelled the way Claude's receipt for a `run_in_background` command is,
    // which is what the web already draws as running in the background rather
    // than as `completed`: a command that yielded has not finished, and its
    // first line of output so far says nothing about how it will.
    let text = match &outcome.running {
        Some(running) if outcome.exit.is_none() && !failed => format!("Command running in background ({running})"),
        _ => first_line_of(outcome.headline.as_deref().unwrap_or(&body), LINE),
    };
    ToolDisplay::result(
        if text.is_empty() { "no output".to_string() } else { text },
        (!meta.is_empty()).then(|| meta.join(" · ")),
        (!body.is_empty()).then_some(body),
        failed,
    )
}

/// The result of any codex call, read from its output alone.
pub fn display_codex_tool_output(output: Option<&Value>) -> ToolDisplay {
    verdict(read_output(output))
}
