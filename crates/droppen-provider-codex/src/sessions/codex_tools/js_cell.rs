//! JavaScript code-mode cell source scanning and display summarisation.

use std::collections::HashMap;
use std::sync::OnceLock;

use droppen_sessions::tool_display::shorten_tool_name;
use droppen_sessions::util::{first_line_of, ToolDisplay};

use super::patch::{is_patch, patch_file_list, plan_call, Step};
use super::shell::{shell_call, stdin_call};
use super::{CELL, LINE};

// ── JavaScript cells ──────────────────────────────────────────────────────

/// The source text of the balanced `{...}` starting at byte `start`.
///
/// Codex logs the *call site*, not the arguments, so an object has to be cut
/// out of JavaScript source — which means tracking string literals, or a brace
/// inside `cmd: "echo }"` would end the object early.
fn balanced_object(src: &str, start: usize) -> Option<String> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut quote = ' ';
    for (index, ch) in src.get(start..)?.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == quote {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => {
                in_string = true;
                quote = ch;
            }
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(src[start..start + index + ch.len_utf8()].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// A JavaScript string literal's value.
fn unquote(literal: &str) -> Option<String> {
    if literal.len() < 2 {
        return None;
    }
    if literal.starts_with('"') {
        if let Ok(value) = serde_json::from_str::<String>(literal) {
            return Some(value);
        }
    }
    // A single- or backtick-quoted literal is not JSON, so it is unescaped by
    // hand — the same three escapes the TypeScript knows about.
    let inner = &literal[1..literal.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    Some(out)
}

/// The string literal opening at `start` (after whitespace), if one does.
fn literal_at(src: &str, start: usize) -> Option<String> {
    let rest = src.get(start..)?.trim_start();
    let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\'' | '`'))?;
    let mut escaped = false;
    for (index, ch) in rest.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == quote {
            return unquote(&rest[..index + 1]);
        }
    }
    None
}

/// Pull one string-valued field out of a JS object literal.
///
/// Codex emits both JSON-style (`{"cmd": "…"}`) and bare-key JS (`{cmd: "…"}`)
/// argument objects, so parsing as JSON alone is not enough.
fn extract_string_field(obj_src: &str, key: &str) -> Option<String> {
    field_literal(obj_src, key, r#"("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`(?:[^`\\]|\\.)*`)"#).and_then(|literal| unquote(&literal))
}

/// A numeric field, which a JS object writes bare: `{session_id: 34720}`.
fn extract_number_field(obj_src: &str, key: &str) -> Option<String> {
    field_literal(obj_src, key, r"(-?\d+(?:\.\d+)?)")
}

fn field_literal(obj_src: &str, key: &str, value: &str) -> Option<String> {
    // The pattern depends on the key, so it cannot be a `OnceLock` constant;
    // compiled patterns are memoised instead, since a transcript asks for the
    // same few keys on every call.
    static CACHE: OnceLock<std::sync::Mutex<HashMap<String, regex::Regex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let pattern = {
        let mut cache = cache.lock().expect("field pattern cache poisoned");
        cache
            .entry(format!("{key}\u{0}{value}"))
            .or_insert_with(|| {
                let key = regex::escape(key);
                regex::Regex::new(&format!(r#"(?:^|[{{,\s])(?:"{key}"|'{key}'|{key})\s*:\s*{value}"#)).expect("valid field pattern")
            })
            .clone()
    };
    Some(pattern.captures(obj_src)?.get(1)?.as_str().to_string())
}

/// One `tools.<name>(…)` in a cell, with its argument object when it has one.
pub(super) struct InnerCall {
    pub(super) name: String,
    /// Byte offset just past the opening parenthesis.
    args_at: usize,
    object: Option<String>,
}

/// Every `tools.<name>(…)` a cell makes, in the order it makes them.
pub(super) fn inner_calls(source: &str) -> Vec<InnerCall> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"\btools\.([A-Za-z_][A-Za-z0-9_]*)\s*\(").expect("valid tool call pattern"));
    re.captures_iter(source)
        .map(|caps| {
            let whole = caps.get(0).expect("match");
            let args_at = whole.end();
            let rest = &source[args_at..];
            let object = rest
                .trim_start()
                .starts_with('{')
                .then(|| balanced_object(source, args_at + (rest.len() - rest.trim_start().len())))
                .flatten();
            InnerCall {
                name: caps[1].to_string(),
                args_at,
                object,
            }
        })
        .collect()
}

/// The plan a cell hands `update_plan`, read out of its object literals —
/// `{ step: "…", status: "in_progress" }` — wherever in the cell they are,
/// since the model usually builds the array in a variable first.
fn plan_in_source(source: &str) -> Vec<Step> {
    static OBJECT: OnceLock<regex::Regex> = OnceLock::new();
    let object = OBJECT.get_or_init(|| regex::Regex::new(r"\{[^{}]*\}").expect("valid object pattern"));
    object
        .find_iter(source)
        .filter_map(|found| {
            let text = extract_string_field(found.as_str(), "step")?;
            Some(Step {
                text,
                status: extract_string_field(found.as_str(), "status").unwrap_or_else(|| "pending".to_string()),
            })
        })
        .collect()
}

/// The first line of a cell that says something: not blank, not a comment.
fn first_statement(source: &str) -> String {
    let line = source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("//"))
        .unwrap_or("");
    first_line_of(line, LINE)
}

/// What a code-mode cell's own row says.
///
/// A cell that makes one call is named after it — a lone `exec_command` is a
/// command, a lone `write_stdin` a poll — because that is the row it stands
/// for until the call's own item arrives, and the only one if none ever does.
/// Anything else is `js`, summarised by the calls it makes or, with none, by
/// its first statement; the source is the fold either way.
pub(super) fn cell_call(source: &str) -> ToolDisplay {
    let calls = inner_calls(source);
    if calls.iter().any(|inner| inner.name == "update_plan") {
        let steps = plan_in_source(source);
        if !steps.is_empty() {
            return plan_call(&steps, None);
        }
    }
    if let [only] = calls.as_slice() {
        let object = only.object.as_deref().unwrap_or("");
        let field = |key: &str| extract_string_field(object, key);
        let named = match only.name.as_str() {
            "exec_command" => field("cmd").map(|cmd| shell_call(&cmd, field("workdir"), None)),
            "write_stdin" => Some(stdin_call(extract_number_field(object, "session_id"), field("chars"))),
            "view_image" => field("path").map(|path| ToolDisplay::call("view_image", path, None, None)),
            "apply_patch" => literal_at(source, only.args_at)
                .filter(|patch| is_patch(patch))
                .map(|patch| ToolDisplay::call("apply_patch", patch_file_list(&patch), None, Some(patch))),
            "web__run" => field("q").map(|query| ToolDisplay::call("WebSearch", query, None, Some(source.to_string()))),
            name if name.starts_with("mcp__") => Some(ToolDisplay::call(
                &shorten_tool_name(name),
                ["title", "query", "text", "path", "url"]
                    .iter()
                    .find_map(|key| field(key))
                    .map(|text| first_line_of(&text, LINE))
                    .unwrap_or_default(),
                None,
                Some(source.to_string()),
            )),
            _ => None,
        };
        if let Some(named) = named {
            return named;
        }
    }
    let text = if calls.is_empty() {
        first_statement(source)
    } else {
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for inner in &calls {
            match counts.iter_mut().find(|(name, _)| *name == inner.name) {
                Some((_, n)) => *n += 1,
                None => counts.push((&inner.name, 1)),
            }
        }
        counts
            .iter()
            .map(|(name, n)| if *n > 1 { format!("{name} ×{n}") } else { name.to_string() })
            .collect::<Vec<_>>()
            .join(" · ")
    };
    ToolDisplay::call(CELL, text, None, Some(source.to_string()))
}

/// The commands a cell started and returned before they finished, in the
/// order it started them, each with its working directory — `None` when that
/// cannot be said for certain.
///
/// A command that yields prints an envelope with a session id and no command,
/// so the command is found by elimination: every `exec_command` in the source,
/// less the ones whose `CommandExecution` came back while the cell ran. Only an
/// exact count is trusted. A command built in a variable or a loop, or a
/// `write_stdin` poll of something an earlier call started, leaves the cell's
/// own row to say it instead of a guess.
pub(super) fn still_running(source: &str, done: &[String], count: usize) -> Option<Vec<(String, Option<String>)>> {
    let mut left = inner_calls(source)
        .into_iter()
        .filter(|inner| inner.name == "exec_command")
        .map(|inner| {
            let object = inner.object?;
            Some((extract_string_field(&object, "cmd")?, extract_string_field(&object, "workdir")))
        })
        .collect::<Option<Vec<_>>>()?;
    for command in done {
        if let Some(index) = left.iter().position(|(left, _)| left == command) {
            left.remove(index);
        }
    }
    (left.len() == count).then_some(left)
}
