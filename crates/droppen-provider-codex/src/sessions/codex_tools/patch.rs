//! Plan checklists, user-question prompts, and Codex `apply_patch` /
//! `FileChange` parsing and rendering.

use std::sync::OnceLock;

use droppen_sessions::tool_display::{as_display_string, diff_of, ChecklistLinesExt, QuestionLinesExt};
use droppen_sessions::util::{first_line_of, PatchHunk, ToolDisplay};
use serde::Serialize;
use serde_json::Value;

use super::{base_name, str_of, Json, LINE};

// ── plans and questions ───────────────────────────────────────────────────

/// One plan step: what, and how far along.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Step {
    pub(super) text: String,
    pub(super) status: String,
}

/// `[{step, status}]`, as `update_plan` takes it.
pub(super) fn steps_of(plan: Option<&Value>) -> Vec<Step> {
    plan.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter_map(|step| {
            Some(Step {
                text: str_of(step, "step")?.to_string(),
                status: str_of(step, "status").unwrap_or("pending").to_string(),
            })
        })
        .collect()
}

/// A plan as the checklist Claude's `TodoWrite` already renders: the step in
/// progress on the row, every step marked in the fold.
pub(super) fn plan_call(steps: &[Step], explanation: Option<String>) -> ToolDisplay {
    let done = steps.iter().filter(|step| step.status == "completed").count();
    let text = match steps.iter().find(|step| matches!(step.status.as_str(), "in_progress" | "inProgress")) {
        Some(current) => format!("{done}/{} · {}", steps.len(), first_line_of(&current.text, LINE)),
        None => format!("{done}/{} steps", steps.len()),
    };
    let lines = steps
        .iter()
        .map(|step| (step.status.as_str(), step.text.as_str()))
        .checklist_lines(&["in_progress", "inProgress"]);
    ToolDisplay::call("update_plan", text, explanation, (!lines.is_empty()).then_some(lines))
}

/// `request_user_input`: the question on the row, every option in the fold,
/// the way an `AskUserQuestion` that has been answered reads.
pub(super) fn questions_call(name: &str, input: &Json) -> ToolDisplay {
    let questions: Vec<&Json> = input
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .collect();
    let title = |question: &Json| {
        ["question", "title", "header"]
            .iter()
            .find_map(|key| str_of(question, key))
            .unwrap_or("")
            .to_string()
    };
    let lines = questions.iter().copied().question_lines(&title, |option| {
        Some(match option {
            Value::Object(option) => format!("◦ {}", str_of(option, "label").unwrap_or("")),
            other => format!("◦ {}", as_display_string(Some(other))),
        })
    });
    ToolDisplay::call(
        name,
        questions
            .first()
            .map(|question| first_line_of(&title(question), LINE))
            .unwrap_or_default(),
        (questions.len() > 1).then(|| format!("{} questions", questions.len())),
        (!lines.is_empty()).then(|| lines.join("\n")),
    )
}

// ── patches ───────────────────────────────────────────────────────────────

/// What one patch did to one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FileOp {
    Add {
        content: String,
    },
    Delete {
        content: Option<String>,
    },
    Update {
        move_to: Option<String>,
        /// Each hunk as the text it replaced and the text it left, which is
        /// what Claude's `Edit` and `MultiEdit` carry.
        edits: Vec<(String, String)>,
        /// The hunks with their line numbers, when codex recorded a real diff.
        hunks: Option<Vec<PatchHunk>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PatchFile {
    pub(super) path: String,
    pub(super) op: FileOp,
}

/// Old and new text for one hunk's `' '` / `-` / `+` rows.
fn edit_of(rows: &[&str]) -> (String, String) {
    let mut old: Vec<&str> = Vec::new();
    let mut new: Vec<&str> = Vec::new();
    for row in rows {
        match row.chars().next() {
            Some('-') => old.push(&row[1..]),
            Some('+') => new.push(&row[1..]),
            Some(' ') => {
                old.push(&row[1..]);
                new.push(&row[1..]);
            }
            // A blank row is a blank context line whose space was trimmed.
            None => {
                old.push("");
                new.push("");
            }
            _ => {}
        }
    }
    (old.join("\n"), new.join("\n"))
}

/// The files an `apply_patch` envelope touches, and what it does to each:
///
/// ```text
/// *** Begin Patch
/// *** Update File: src/a.rs
/// *** Move to: src/b.rs
/// @@ fn main
///  context
/// -old
/// +new
/// *** Add File: src/c.rs
/// +content
/// *** Delete File: src/d.rs
/// *** End Patch
/// ```
pub(super) fn parse_envelope(patch: &str) -> Vec<PatchFile> {
    fn finish(files: &mut Vec<PatchFile>, current: Option<(String, Vec<&str>, Option<String>, char)>) {
        let Some((path, rows, move_to, kind)) = current else { return };
        let op = match kind {
            'A' => FileOp::Add {
                content: rows.iter().map(|row| row.strip_prefix('+').unwrap_or(row)).collect::<Vec<_>>().join("\n"),
            },
            'D' => FileOp::Delete { content: None },
            _ => {
                let mut edits = Vec::new();
                for hunk in rows.split(|row| row.starts_with("@@")) {
                    if hunk.iter().any(|row| row.starts_with('-') || row.starts_with('+')) {
                        edits.push(edit_of(hunk));
                    }
                }
                FileOp::Update { move_to, edits, hunks: None }
            }
        };
        files.push(PatchFile { path, op });
    }

    let mut files = Vec::new();
    let mut current: Option<(String, Vec<&str>, Option<String>, char)> = None;
    for line in patch.lines() {
        let started = [("*** Add File: ", 'A'), ("*** Delete File: ", 'D'), ("*** Update File: ", 'U')]
            .iter()
            .find_map(|(marker, kind)| line.strip_prefix(marker).map(|path| (path.trim().to_string(), *kind)));
        if let Some((path, kind)) = started {
            finish(&mut files, current.take());
            current = Some((path, Vec::new(), None, kind));
            continue;
        }
        if let Some(to) = line.strip_prefix("*** Move to: ") {
            if let Some(file) = current.as_mut() {
                file.2 = Some(to.trim().to_string());
            }
            continue;
        }
        if line.starts_with("*** ") {
            // `Begin Patch`, `End Patch`, `End of File`: punctuation.
            continue;
        }
        if let Some(file) = current.as_mut() {
            file.1.push(line);
        }
    }
    finish(&mut files, current);
    files
}

/// A unified diff's hunks, with line numbers, and as old/new text pairs.
fn parse_unified(diff: &str) -> (Vec<PatchHunk>, Vec<(String, String)>) {
    static HEADER: OnceLock<regex::Regex> = OnceLock::new();
    let header = HEADER.get_or_init(|| regex::Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").expect("valid hunk header"));
    let mut hunks: Vec<PatchHunk> = Vec::new();
    for line in diff.lines() {
        if let Some(caps) = header.captures(line) {
            let number = |index: usize, default: u32| caps.get(index).and_then(|m| m.as_str().parse().ok()).unwrap_or(default);
            hunks.push(PatchHunk {
                old_start: number(1, 0),
                old_lines: number(2, 1),
                new_start: number(3, 0),
                new_lines: number(4, 1),
                lines: Vec::new(),
            });
            continue;
        }
        let Some(hunk) = hunks.last_mut() else { continue };
        match line.chars().next() {
            Some('+') | Some('-') | Some(' ') => hunk.lines.push(line.to_string()),
            // `\ No newline at end of file` says nothing a reader needs.
            Some('\\') => {}
            None => hunk.lines.push(" ".to_string()),
            _ => {}
        }
    }
    hunks.retain(|hunk| !hunk.lines.is_empty());
    let edits = hunks
        .iter()
        .map(|hunk| edit_of(&hunk.lines.iter().map(String::as_str).collect::<Vec<_>>()))
        .collect();
    (hunks, edits)
}

/// A `FileChange` item's `changes` map, one entry per file.
pub(super) fn file_changes(changes: Option<&Value>) -> Vec<PatchFile> {
    let Some(changes) = changes.and_then(Value::as_object) else {
        return Vec::new();
    };
    changes
        .iter()
        .filter_map(|(path, change)| {
            let change = change.as_object()?;
            let content = || change.get("content").and_then(Value::as_str).map(str::to_owned);
            let op = match change.get("type").and_then(Value::as_str)? {
                "add" => FileOp::Add {
                    content: content().unwrap_or_default(),
                },
                "delete" => FileOp::Delete { content: content() },
                _ => {
                    let (hunks, edits) = parse_unified(change.get("unified_diff").and_then(Value::as_str).unwrap_or(""));
                    FileOp::Update {
                        move_to: str_of(change, "move_path").map(str::to_owned),
                        edits,
                        hunks: (!hunks.is_empty()).then_some(hunks),
                    }
                }
            };
            Some(PatchFile { path: path.clone(), op })
        })
        .collect()
}

/// Claude's `MultiEdit` input, which a patch's several-hunk update is shown as,
/// with its fields in Claude's order. The pretty text is hashed into the
/// transcript's fingerprint chain, so moving a field moves a client's resume
/// point.
#[derive(Serialize)]
struct MultiEditInput<'a> {
    file_path: &'a str,
    edits: Vec<MultiEditEdit<'a>>,
}

#[derive(Serialize)]
struct MultiEditEdit<'a> {
    old_string: &'a str,
    new_string: &'a str,
}

/// One file of a patch, as the Claude tool that would have made the same
/// change: `Write` for a new file, `Edit` for one hunk, `MultiEdit` for several.
pub(super) fn file_call(file: &PatchFile) -> ToolDisplay {
    match &file.op {
        FileOp::Add { content } => ToolDisplay::call("Write", file.path.clone(), None, Some(content.clone())),
        FileOp::Delete { content } => ToolDisplay::call("Delete", file.path.clone(), None, content.clone().filter(|c| !c.is_empty())),
        FileOp::Update { move_to, edits, .. } => {
            let text = match move_to {
                Some(to) => format!("{} → {to}", file.path),
                None => file.path.clone(),
            };
            match edits.as_slice() {
                [] => ToolDisplay::call("Edit", text, None, None),
                [(old, new)] => ToolDisplay::call("Edit", text, None, Some(diff_of(old, new))),
                many => {
                    let input = MultiEditInput {
                        file_path: &file.path,
                        edits: many
                            .iter()
                            .map(|(old, new)| MultiEditEdit {
                                old_string: old,
                                new_string: new,
                            })
                            .collect(),
                    };
                    let input = serde_json::to_string_pretty(&input).expect("MultiEdit input encode");
                    ToolDisplay::call("MultiEdit", text, None, Some(input))
                }
            }
        }
    }
}

/// How one file of a patch went: `updated ledger.rs`, or the error.
pub(super) fn file_result(file: &PatchFile, failure: Option<&str>) -> ToolDisplay {
    if let Some(failure) = failure {
        let failure = failure.trim();
        return ToolDisplay::result(
            if failure.is_empty() {
                "failed".to_string()
            } else {
                first_line_of(failure, LINE)
            },
            None,
            (!failure.is_empty()).then(|| failure.to_string()),
            true,
        );
    }
    let verb = match &file.op {
        FileOp::Add { .. } => "created",
        FileOp::Delete { .. } => "deleted",
        FileOp::Update { move_to: Some(_), .. } => "moved",
        FileOp::Update { .. } => "updated",
    };
    ToolDisplay::result(format!("{verb} {}", base_name(&file.path)), None, None, false)
}

/// The hunks a direct `apply_patch`'s own `FileChange` recorded for a file
/// the envelope named relative to the working directory.
pub(super) fn echoed_hunks(echo: &[PatchFile], path: &str) -> Option<Vec<PatchHunk>> {
    let suffix = format!("/{}", path.trim_start_matches("./"));
    echo.iter()
        .find(|file| file.path == path || file.path.ends_with(&suffix))
        .and_then(|file| match &file.op {
            FileOp::Update { hunks, .. } => hunks.clone(),
            _ => None,
        })
}

/// The files an `apply_patch` envelope touches, as a one-line summary.
pub(super) fn patch_file_list(patch: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^\*\*\* (Add|Update|Delete) File: (.+)$").expect("valid patch header"));
    let files: Vec<String> = patch
        .split('\n')
        .filter_map(|line| re.captures(line))
        .map(|caps| format!("{} {}", caps[1].to_lowercase(), &caps[2]))
        .collect();
    if files.is_empty() {
        "patch".to_string()
    } else {
        files.join(", ")
    }
}

pub(super) fn is_patch(input: &str) -> bool {
    input.trim_start().starts_with("*** Begin Patch")
}

/// The id a patch gives its `n`th file: the call's own for the first, so the
/// common one-file patch keeps the id the CLI wrote.
pub(super) fn file_id(id: &str, n: usize) -> String {
    if n == 0 {
        id.to_string()
    } else {
        format!("{id}#{}", n + 1)
    }
}
