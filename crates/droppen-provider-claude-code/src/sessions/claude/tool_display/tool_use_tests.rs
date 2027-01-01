use super::*;
use serde_json::json;

fn obj(value: Value) -> Json {
    value.as_object().cloned().expect("object literal")
}

#[track_caller]
fn assert_call(actual: ToolDisplay, tool_name: &str, text: &str, meta: Option<&str>, detail: Option<&str>) {
    let ToolDisplay {
        tool_name: actual_tool,
        text: actual_text,
        meta: actual_meta,
        detail: actual_detail,
        is_error,
    } = actual;
    assert_eq!(actual_tool.as_deref(), Some(tool_name), "tool_name");
    assert_eq!(actual_text, text, "text");
    assert_eq!(actual_meta.as_deref(), meta, "meta");
    assert_eq!(actual_detail.as_deref(), detail, "detail");
    assert!(!is_error, "tool_use must not set is_error");
}

#[test]
fn bash_and_monitor_cover_description_and_line_matrix() {
    for tool in ["Bash", "Monitor"] {
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"command": "echo hi", "description": "say hi"}))),
            tool,
            "say hi",
            Some("$ echo hi"),
            Some("echo hi"),
        );
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"command": "echo one\necho two", "description": "two lines"}))),
            tool,
            "two lines",
            Some("$ echo one ⋯"),
            Some("echo one\necho two"),
        );
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"command": "echo hi"}))),
            tool,
            "$ echo hi",
            None,
            None,
        );
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"command": "echo one\necho two"}))),
            tool,
            "$ echo one ⋯",
            None,
            Some("echo one\necho two"),
        );
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"command": "echo hi", "description": " \t\n "}))),
            tool,
            "$ echo hi",
            None,
            None,
        );
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"command": "echo one\necho two", "description": "  "}))),
            tool,
            "$ echo one ⋯",
            None,
            Some("echo one\necho two"),
        );
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"command": "echo hi", "description": 42}))),
            tool,
            "$ echo hi",
            None,
            None,
        );
    }
}

#[test]
fn bash_and_monitor_handle_missing_and_overlong_commands() {
    assert_call(display_claude_tool_use("Bash", &obj(json!({}))), "Bash", "$ ", None, None);
    assert_call(
        display_claude_tool_use("Monitor", &obj(json!({"description": "watch logs"}))),
        "Monitor",
        "watch logs",
        Some("$ "),
        Some(""),
    );
    assert_call(display_claude_tool_use("Bash", &obj(json!({"command": 123}))), "Bash", "$ ", None, None);

    let exact_180 = "x".repeat(180);
    assert_call(
        display_claude_tool_use("Bash", &obj(json!({"command": exact_180}))),
        "Bash",
        &format!("$ {}", "x".repeat(180)),
        None,
        None,
    );

    let long_single = "a".repeat(185);
    let clipped = format!("$ {}…", "a".repeat(180));
    assert_call(
        display_claude_tool_use("Bash", &obj(json!({"command": long_single}))),
        "Bash",
        &clipped,
        None,
        None,
    );

    let long_unicode = format!("{}\nsecond", "中".repeat(181));
    let clipped_unicode = format!("$ {}… ⋯", "中".repeat(180));
    assert_call(
        display_claude_tool_use("Monitor", &obj(json!({"command": long_unicode, "description": "run"}))),
        "Monitor",
        "run",
        Some(&clipped_unicode),
        Some(&long_unicode),
    );
}

#[test]
fn read_renders_all_range_and_type_combinations() {
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": "/src/lib.rs"}))),
        "Read",
        "/src/lib.rs",
        None,
        None,
    );
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": "/src/lib.rs", "offset": 25}))),
        "Read",
        "/src/lib.rs",
        Some("@25"),
        None,
    );
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": "/src/lib.rs", "limit": 40}))),
        "Read",
        "/src/lib.rs",
        Some("@0+40"),
        None,
    );
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": "/src/lib.rs", "offset": 10, "limit": 5}))),
        "Read",
        "/src/lib.rs",
        Some("@10+5"),
        None,
    );
    // Presence of either key enables the range caption even when both values are null.
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": "/src/lib.rs", "offset": null, "limit": null}))),
        "Read",
        "/src/lib.rs",
        Some("@0"),
        None,
    );
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": "/src/lib.rs", "offset": null}))),
        "Read",
        "/src/lib.rs",
        Some("@0"),
        None,
    );
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": "/src/lib.rs", "limit": null}))),
        "Read",
        "/src/lib.rs",
        Some("@0"),
        None,
    );
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": "/src/lib.rs", "offset": 12, "limit": null}))),
        "Read",
        "/src/lib.rs",
        Some("@12"),
        None,
    );
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": "/src/lib.rs", "offset": null, "limit": 8}))),
        "Read",
        "/src/lib.rs",
        Some("@0+8"),
        None,
    );
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": "/src/lib.rs", "offset": "15", "limit": "30"}))),
        "Read",
        "/src/lib.rs",
        Some("@15+30"),
        None,
    );
    assert_call(
        display_claude_tool_use("Read", &obj(json!({"file_path": 99, "offset": true, "limit": false}))),
        "Read",
        "99",
        Some("@true+false"),
        None,
    );
    assert_call(display_claude_tool_use("Read", &obj(json!({}))), "Read", "", None, None);
}

#[test]
fn write_surfaces_file_path_and_content_verbatim() {
    assert_call(
        display_claude_tool_use("Write", &obj(json!({"file_path": "/tmp/a.txt", "content": "hello\nworld"}))),
        "Write",
        "/tmp/a.txt",
        None,
        Some("hello\nworld"),
    );
    assert_call(
        display_claude_tool_use("Write", &obj(json!({"file_path": "/tmp/empty.txt", "content": ""}))),
        "Write",
        "/tmp/empty.txt",
        None,
        Some(""),
    );
    assert_call(
        display_claude_tool_use("Write", &obj(json!({"file_path": null, "content": 42}))),
        "Write",
        "",
        None,
        None,
    );
}

#[test]
fn edit_renders_diff_and_replace_all_flag() {
    assert_call(
        display_claude_tool_use(
            "Edit",
            &obj(json!({
                "file_path": "/src/main.rs",
                "old_string": "a\nb",
                "new_string": "c\nd",
                "replace_all": true,
            })),
        ),
        "Edit",
        "/src/main.rs",
        Some("replace_all"),
        Some("- a\n- b\n+ c\n+ d"),
    );
    assert_call(
        display_claude_tool_use(
            "Edit",
            &obj(json!({
                "file_path": "/src/main.rs",
                "old_string": "old",
                "new_string": "new",
                "replace_all": false,
            })),
        ),
        "Edit",
        "/src/main.rs",
        None,
        Some("- old\n+ new"),
    );
    assert_call(
        display_claude_tool_use(
            "Edit",
            &obj(json!({
                "file_path": "/src/main.rs",
                "old_string": "old",
                "new_string": "new",
                "replace_all": "true",
            })),
        ),
        "Edit",
        "/src/main.rs",
        None,
        Some("- old\n+ new"),
    );
    assert_call(
        display_claude_tool_use("Edit", &obj(json!({"file_path": "/src/main.rs"}))),
        "Edit",
        "/src/main.rs",
        None,
        Some("- \n+ "),
    );
    assert_call(
        display_claude_tool_use("Edit", &obj(json!({"old_string": "gone"}))),
        "Edit",
        "",
        None,
        Some("- gone\n+ "),
    );
    assert_call(
        display_claude_tool_use("Edit", &obj(json!({"new_string": "added"}))),
        "Edit",
        "",
        None,
        Some("- \n+ added"),
    );
}

#[test]
fn todo_write_handles_empty_invalid_statuses_and_non_object_elements() {
    assert_call(
        display_claude_tool_use("TodoWrite", &obj(json!({"todos": []}))),
        "TodoWrite",
        "0 todos",
        None,
        None,
    );
    assert_call(display_claude_tool_use("TodoWrite", &obj(json!({}))), "TodoWrite", "0 todos", None, None);
    assert_call(
        display_claude_tool_use("TodoWrite", &obj(json!({"todos": "not-an-array"}))),
        "TodoWrite",
        "0 todos",
        None,
        None,
    );
    assert_call(
        display_claude_tool_use(
            "TodoWrite",
            &obj(json!({
                "todos": [
                    {"status": "completed", "content": "done"},
                    {"status": "in_progress", "content": "working"},
                    {"status": "pending", "content": "queued"},
                    42,
                    {"content": 7},
                ]
            })),
        ),
        "TodoWrite",
        "5 todos",
        None,
        Some("[x] done\n[~] working\n[ ] queued\n[ ] \n[ ] 7"),
    );
}

#[test]
fn agent_and_task_cover_all_meta_combinations_and_preserve_blank_fields() {
    for tool in ["Agent", "Task"] {
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"description": "explore", "prompt": "check files"}))),
            tool,
            "explore",
            None,
            Some("check files"),
        );
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"description": "explore", "subagent_type": "Explore"}))),
            tool,
            "explore",
            Some("Explore"),
            None,
        );
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"description": "explore", "model": "sonnet"}))),
            tool,
            "explore",
            Some("sonnet"),
            None,
        );
        assert_call(
            display_claude_tool_use(
                tool,
                &obj(json!({
                    "description": "explore",
                    "subagent_type": "Explore",
                    "model": "sonnet",
                    "prompt": "",
                })),
            ),
            tool,
            "explore",
            Some("Explore · sonnet"),
            Some(""),
        );
        // Blank strings are kept rather than stripped for subagent_type and model.
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"subagent_type": "  ", "model": ""}))),
            tool,
            "",
            Some("   · "),
            None,
        );
    }
}

#[test]
fn send_message_covers_body_fallback_summary_redaction_and_recipient() {
    // Empty string `message` takes precedence and does not fall back to `content`.
    assert_call(
        display_claude_tool_use("SendMessage", &obj(json!({"message": "", "content": "ignored", "to": "agent-1"}))),
        "SendMessage",
        "",
        Some("→ agent-1"),
        None,
    );
    // Non-string or missing `message` falls back to `content`.
    assert_call(
        display_claude_tool_use(
            "SendMessage",
            &obj(json!({"message": null, "content": "from content\nline 2", "recipient": "agent-2"})),
        ),
        "SendMessage",
        "from content",
        Some("→ agent-2"),
        Some("from content\nline 2"),
    );
    assert_call(
        display_claude_tool_use("SendMessage", &obj(json!({"message": 99, "content": "fallback body"}))),
        "SendMessage",
        "fallback body",
        None,
        Some("fallback body"),
    );
    // `summary` comes from unredacted input; `body` comes from redacted input.
    assert_call(
        display_claude_tool_use(
            "SendMessage",
            &obj(json!({
                "summary": "gAAAAABsummary",
                "message": "gAAAAABsecretmsg",
                "to": "agent-1",
                "recipient": "agent-2",
            })),
        ),
        "SendMessage",
        "gAAAAABsummary",
        Some("→ agent-1"),
        Some("<encrypted 16 chars>"),
    );
    // Blank summary falls back to the redacted body.
    assert_call(
        display_claude_tool_use(
            "SendMessage",
            &obj(json!({
                "summary": "   \t ",
                "message": "gAAAAABsecretmsg",
                "recipient": "agent-2",
            })),
        ),
        "SendMessage",
        "<encrypted 16 chars>",
        Some("→ agent-2"),
        Some("<encrypted 16 chars>"),
    );
    // `to` takes priority over `recipient` even when blank; only non-string falls back.
    assert_call(
        display_claude_tool_use("SendMessage", &obj(json!({"to": " ", "recipient": "agent-2", "message": "  "}))),
        "SendMessage",
        "",
        Some("→  "),
        Some("  "),
    );
    // Summary is clipped to first line and 180 chars.
    let long_summary = format!("{}\nrest", "s".repeat(185));
    assert_call(
        display_claude_tool_use("SendMessage", &obj(json!({"summary": long_summary, "message": "body"}))),
        "SendMessage",
        &format!("{}…", "s".repeat(180)),
        None,
        Some("body"),
    );
    // Missing body yields no detail.
    assert_call(
        display_claude_tool_use("SendMessage", &obj(json!({"summary": "ping", "to": "agent-1"}))),
        "SendMessage",
        "ping",
        Some("→ agent-1"),
        None,
    );
}

#[test]
fn task_create_clips_subject_and_keeps_raw_optional_fields() {
    let long_subject = format!("{}\nmore", "t".repeat(182));
    assert_call(
        display_claude_tool_use(
            "TaskCreate",
            &obj(json!({
                "subject": long_subject,
                "activeForm": "  ",
                "description": "",
            })),
        ),
        "TaskCreate",
        &format!("{}…", "t".repeat(180)),
        Some("  "),
        Some(""),
    );
    assert_call(display_claude_tool_use("TaskCreate", &obj(json!({}))), "TaskCreate", "", None, None);
}

#[test]
fn task_update_covers_id_status_matrix_and_blank_task_id_precedence() {
    let both = obj(json!({"taskId": "8", "status": "completed"}));
    assert_call(
        display_claude_tool_use("TaskUpdate", &both),
        "TaskUpdate",
        "task 8 → completed",
        None,
        Some(&pretty(&both)),
    );

    let id_only = obj(json!({"task_id": "9"}));
    assert_call(
        display_claude_tool_use("TaskUpdate", &id_only),
        "TaskUpdate",
        "task 9",
        None,
        Some(&pretty(&id_only)),
    );

    let status_only = obj(json!({"status": "pending"}));
    assert_call(
        display_claude_tool_use("TaskUpdate", &status_only),
        "TaskUpdate",
        "pending",
        None,
        Some(&pretty(&status_only)),
    );

    let neither = obj(json!({"owner": "worker"}));
    assert_call(
        display_claude_tool_use("TaskUpdate", &neither),
        "TaskUpdate",
        r#"{"owner":"worker"}"#,
        None,
        Some(&pretty(&neither)),
    );

    // Blank `taskId` is not ignored in favor of `task_id`; it results in no id.
    let blank_camel = obj(json!({"taskId": "  ", "task_id": "42", "status": "in_progress"}));
    assert_call(
        display_claude_tool_use("TaskUpdate", &blank_camel),
        "TaskUpdate",
        "in_progress",
        None,
        Some(&pretty(&blank_camel)),
    );

    // Non-string `taskId` falls back to `task_id`.
    let null_camel = obj(json!({"taskId": null, "task_id": "42"}));
    assert_call(
        display_claude_tool_use("TaskUpdate", &null_camel),
        "TaskUpdate",
        "task 42",
        None,
        Some(&pretty(&null_camel)),
    );

    // Empty `status` is still treated as Some("").
    let empty_status = obj(json!({"taskId": "7", "status": ""}));
    assert_call(
        display_claude_tool_use("TaskUpdate", &empty_status),
        "TaskUpdate",
        "task 7 → ",
        None,
        Some(&pretty(&empty_status)),
    );

    let empty = obj(json!({}));
    assert_call(display_claude_tool_use("TaskUpdate", &empty), "TaskUpdate", "{}", None, Some("{}"));
}

#[test]
fn descriptions_and_task_update_fallback_are_not_clipped_or_trimmed() {
    let long = format!("  {}\nsecond  ", "d".repeat(200));
    for tool in ["Bash", "Monitor"] {
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"description": long}))),
            tool,
            &long,
            Some("$ "),
            Some(""),
        );
    }
    for tool in ["Agent", "Task"] {
        assert_call(display_claude_tool_use(tool, &obj(json!({"description": long}))), tool, &long, None, None);
    }
    let owner = "o".repeat(200);
    let long_update = obj(json!({"owner": owner}));
    assert_call(
        display_claude_tool_use("TaskUpdate", &long_update),
        "TaskUpdate",
        &format!(r#"{{"owner":"{owner}"}}"#),
        None,
        Some(&pretty(&long_update)),
    );
}

#[test]
fn task_stop_and_task_get_cover_id_and_fold_threshold() {
    for tool in ["TaskStop", "TaskGet"] {
        assert_call(
            display_claude_tool_use(tool, &obj(json!({"task_id": "t-1"}))),
            tool,
            "task t-1",
            None,
            None,
        );
        let with_extra = obj(json!({"taskId": "t-2", "reason": "done"}));
        assert_call(
            display_claude_tool_use(tool, &with_extra),
            tool,
            "task t-2",
            None,
            Some(&pretty(&with_extra)),
        );
        assert_call(display_claude_tool_use(tool, &obj(json!({}))), tool, "", None, None);
        assert_call(display_claude_tool_use(tool, &obj(json!({"reason": "only"}))), tool, "", None, None);
        let no_id_two_keys = obj(json!({"taskId": "  ", "task_id": "t-3"}));
        assert_call(
            display_claude_tool_use(tool, &no_id_two_keys),
            tool,
            "",
            None,
            Some(&pretty(&no_id_two_keys)),
        );
    }
}

#[test]
fn ask_user_question_covers_fallback_non_object_elements_and_null_question() {
    assert_call(
        display_claude_tool_use("AskUserQuestion", &obj(json!({}))),
        "AskUserQuestion",
        "",
        None,
        None,
    );
    assert_call(
        display_claude_tool_use(
            "AskUserQuestion",
            &obj(json!({"questions": "not-an-array", "__unparsedToolInput": "raw line 1\nraw line 2"})),
        ),
        "AskUserQuestion",
        "raw line 1",
        None,
        Some("raw line 1\nraw line 2"),
    );
    // First element is not an object: headline falls back to `__unparsedToolInput`,
    // while `questions.len()` still counts it and `question_lines` skips it.
    assert_call(
        display_claude_tool_use(
            "AskUserQuestion",
            &obj(json!({
                "__unparsedToolInput": "fallback title",
                "questions": [
                    "not-an-object",
                    {"question": "Second?", "options": [{"label": "Yes"}]},
                ]
            })),
        ),
        "AskUserQuestion",
        "fallback title",
        Some("2 questions"),
        Some("Second?\n◦ Yes"),
    );
    // Explicit `question: null` falls back to `__unparsedToolInput` for headline.
    assert_call(
        display_claude_tool_use(
            "AskUserQuestion",
            &obj(json!({
                "__unparsedToolInput": "fallback for null",
                "questions": [{"question": null, "options": [{"label": "Opt"}]}]
            })),
        ),
        "AskUserQuestion",
        "fallback for null",
        None,
        Some("\n◦ Opt"),
    );
    // Empty string `question: ""` is non-null, so headline stays empty; empty detail uses fallback.
    assert_call(
        display_claude_tool_use(
            "AskUserQuestion",
            &obj(json!({
                "__unparsedToolInput": "fallback detail",
                "questions": [{"question": ""}]
            })),
        ),
        "AskUserQuestion",
        "",
        None,
        Some("fallback detail"),
    );
}

#[test]
fn blank_recipient_and_question_fallbacks_are_preserved() {
    assert_call(
        display_claude_tool_use("SendMessage", &obj(json!({"recipient": " "}))),
        "SendMessage",
        "",
        Some("→  "),
        None,
    );
    assert_call(
        display_claude_tool_use("AskUserQuestion", &obj(json!({"__unparsedToolInput": " "}))),
        "AskUserQuestion",
        "",
        None,
        Some(" "),
    );
    assert_call(
        display_claude_tool_use(
            "AskUserQuestion",
            &obj(json!({"__unparsedToolInput": "raw", "questions": [{"question": " "}]})),
        ),
        "AskUserQuestion",
        "",
        None,
        Some(" "),
    );
}

#[test]
fn ask_user_question_formats_single_multiple_and_option_variants() {
    let long_q = format!("{}\nline 2", "q".repeat(183));
    assert_call(
        display_claude_tool_use(
            "AskUserQuestion",
            &obj(json!({
                "questions": [{
                    "question": long_q,
                    "options": [
                        {"label": "A", "description": "alpha"},
                        {"label": "B", "description": " "},
                        {"label": "C", "description": ""},
                        {"label": "D"},
                        "ignored-option",
                        {"label": 5, "description": 99},
                    ]
                }]
            })),
        ),
        "AskUserQuestion",
        &format!("{}…", "q".repeat(180)),
        None,
        Some(&format!("{long_q}\n◦ A — alpha\n◦ B —  \n◦ C\n◦ D\n◦ 5")),
    );

    assert_call(
        display_claude_tool_use(
            "AskUserQuestion",
            &obj(json!({
                "questions": [
                    {"question": "First?", "options": [{"label": "1", "description": "one"}]},
                    {"question": "Second?", "options": [{"label": "2"}]},
                ]
            })),
        ),
        "AskUserQuestion",
        "First?",
        Some("2 questions"),
        Some("First?\n◦ 1 — one\n\nSecond?\n◦ 2"),
    );
}

#[test]
fn grep_covers_pattern_path_meta_order_and_empty_input() {
    assert_call(display_claude_tool_use("Grep", &obj(json!({}))), "Grep", "", None, None);

    let full = obj(json!({
        "pattern": "fn main\nsecond",
        "path": "crates/",
        "glob": "*.rs",
        "type": "rust",
    }));
    assert_call(
        display_claude_tool_use("Grep", &full),
        "Grep",
        "fn main",
        Some("crates/ · *.rs · rust"),
        Some(&pretty(&full)),
    );

    // Blank pattern falls back to path as headline and omits path from meta.
    let blank_pattern = obj(json!({
        "pattern": "  \n ",
        "path": "src/app.rs",
        "glob": "*.rs",
        "type": "rust",
    }));
    assert_call(
        display_claude_tool_use("Grep", &blank_pattern),
        "Grep",
        "src/app.rs",
        Some("*.rs · rust"),
        Some(&pretty(&blank_pattern)),
    );

    // All blank fields yield empty headline and no meta.
    let all_blank = obj(json!({
        "pattern": "  ",
        "path": "\t",
        "glob": "",
        "type": " ",
    }));
    assert_call(display_claude_tool_use("Grep", &all_blank), "Grep", "", None, Some(&pretty(&all_blank)));

    let long_pattern = obj(json!({"pattern": "g".repeat(185)}));
    assert_call(
        display_claude_tool_use("Grep", &long_pattern),
        "Grep",
        &format!("{}…", "g".repeat(180)),
        None,
        Some(&pretty(&long_pattern)),
    );

    let long_path = "p".repeat(185);
    let only_long_path = obj(json!({"path": long_path}));
    assert_call(
        display_claude_tool_use("Grep", &only_long_path),
        "Grep",
        &format!("{}…", "p".repeat(180)),
        None,
        Some(&pretty(&only_long_path)),
    );
}

#[test]
fn grep_skips_blank_path_when_pattern_is_present() {
    let input = obj(json!({"pattern": "fn", "path": " \t"}));
    assert_call(display_claude_tool_use("Grep", &input), "Grep", "fn", None, Some(&pretty(&input)));
}

#[test]
fn glob_web_fetch_and_web_search_cover_blank_and_extra_keys() {
    assert_call(
        display_claude_tool_use("Glob", &obj(json!({"pattern": "*.rs", "path": "   "}))),
        "Glob",
        "*.rs",
        None,
        None,
    );
    assert_call(
        display_claude_tool_use("Glob", &obj(json!({"pattern": "*.rs", "path": "src/"}))),
        "Glob",
        "*.rs",
        Some("src/"),
        None,
    );
    assert_call(display_claude_tool_use("Glob", &obj(json!({}))), "Glob", "", None, None);

    assert_call(
        display_claude_tool_use("WebFetch", &obj(json!({"url": "https://example.com", "prompt": "  \n"}))),
        "WebFetch",
        "https://example.com",
        None,
        None,
    );
    assert_call(
        display_claude_tool_use("WebFetch", &obj(json!({"url": "https://example.com", "prompt": "extract"}))),
        "WebFetch",
        "https://example.com",
        None,
        Some("extract"),
    );

    assert_call(display_claude_tool_use("WebSearch", &obj(json!({}))), "WebSearch", "", None, None);
    let long_query = format!("{}\nnext", "w".repeat(184));
    assert_call(
        display_claude_tool_use("WebSearch", &obj(json!({"query": long_query}))),
        "WebSearch",
        &format!("{}…", "w".repeat(180)),
        None,
        None,
    );
    let extra_only = obj(json!({"blocked_domains": ["example.org"]}));
    assert_call(
        display_claude_tool_use("WebSearch", &extra_only),
        "WebSearch",
        "",
        None,
        Some(&pretty(&extra_only)),
    );
}

#[test]
fn non_string_headlines_render_via_display_string() {
    for (tool, key, detail) in [
        ("Write", "file_path", None),
        ("Edit", "file_path", Some("- \n+ ")),
        ("Agent", "description", None),
        ("Task", "description", None),
        ("TaskCreate", "subject", None),
        ("Glob", "pattern", None),
        ("WebFetch", "url", None),
        ("WebSearch", "query", None),
    ] {
        assert_call(display_claude_tool_use(tool, &obj(json!({key: 7}))), tool, "7", None, detail);
    }
    assert_call(
        display_claude_tool_use("AskUserQuestion", &obj(json!({"questions": [{"question": 7}]}))),
        "AskUserQuestion",
        "7",
        None,
        Some("7"),
    );
}

#[test]
fn unknown_and_mcp_tools_cover_empty_target_meta_order_and_redaction() {
    assert_call(display_claude_tool_use("mcp__srv__ping", &obj(json!({}))), "srv:ping", "", None, None);
    assert_call(display_claude_tool_use("CustomTool", &obj(json!({}))), "CustomTool", "", None, None);

    // When `target` is picked as headline, meta stays None even if `to` / `recipient` exist.
    let target_headline = obj(json!({"target": "agent-1", "to": "agent-2", "recipient": "agent-3"}));
    assert_call(
        display_claude_tool_use("mcp__srv__read", &target_headline),
        "srv:read",
        "agent-1",
        None,
        Some(&pretty(&target_headline)),
    );

    // Meta prefers `target` over `to` and `recipient`, skipping blank strings.
    let target_meta = obj(json!({
        "summary": "hello",
        "target": "agent-1",
        "to": "agent-2",
        "recipient": "agent-3",
    }));
    assert_call(
        display_claude_tool_use("mcp__srv__send", &target_meta),
        "srv:send",
        "hello",
        Some("→ agent-1"),
        Some(&pretty(&target_meta)),
    );

    let to_meta = obj(json!({
        "summary": "hello",
        "target": "  ",
        "to": "agent-2",
        "recipient": "agent-3",
    }));
    assert_call(
        display_claude_tool_use("mcp__srv__send", &to_meta),
        "srv:send",
        "hello",
        Some("→ agent-2"),
        Some(&pretty(&to_meta)),
    );

    let recipient_meta = obj(json!({
        "summary": "hello",
        "target": "",
        "to": " \t ",
        "recipient": "agent-3",
    }));
    assert_call(
        display_claude_tool_use("mcp__srv__send", &recipient_meta),
        "srv:send",
        "hello",
        Some("→ agent-3"),
        Some(&pretty(&recipient_meta)),
    );

    // No preferred key: compact JSON headline + `to` meta.
    let compact_with_to = obj(json!({"to": "agent-2", "count": 3}));
    assert_call(
        display_claude_tool_use("CustomTool", &compact_with_to),
        "CustomTool",
        r#"{"to":"agent-2","count":3}"#,
        Some("→ agent-2"),
        Some(&pretty(&compact_with_to)),
    );

    // Preferred key headline is clipped to 180 chars.
    let long_summary = obj(json!({"summary": format!("{}\nrest", "u".repeat(185))}));
    assert_call(
        display_claude_tool_use("CustomTool", &long_summary),
        "CustomTool",
        &format!("{}…", "u".repeat(180)),
        None,
        Some(&pretty(&long_summary)),
    );

    // Compact fallback is clipped to 180 chars.
    let long_compact = obj(json!({"payload": "z".repeat(200)}));
    let expected_compact = first_line_of(&compact(&long_compact), 180);
    assert_call(
        display_claude_tool_use("CustomTool", &long_compact),
        "CustomTool",
        &expected_compact,
        None,
        Some(&pretty(&long_compact)),
    );

    // Redaction applies to headline and detail when `message` carries a Fernet blob.
    let sealed_headline = obj(json!({"target": "agent-1", "message": "gAAAAABtopsecret"}));
    let redacted_headline = redact_encrypted(&sealed_headline);
    assert_call(
        display_claude_tool_use("mcp__srv__send", &sealed_headline),
        "srv:send",
        "<encrypted 16 chars>",
        Some("→ agent-1"),
        Some(&pretty(&redacted_headline)),
    );

    let sealed_detail = obj(json!({"title": "notify", "target": "agent-1", "message": "gAAAAABtopsecret"}));
    let redacted_detail = redact_encrypted(&sealed_detail);
    assert_call(
        display_claude_tool_use("mcp__srv__send", &sealed_detail),
        "srv:send",
        "notify",
        Some("→ agent-1"),
        Some(&pretty(&redacted_detail)),
    );
}

#[test]
fn non_redacting_tools_keep_fernet_text_and_mcp_bash_uses_fallback() {
    let fernet_extra = obj(json!({"message": "gAAAAABx", "extra": 1}));
    let fernet_pretty = pretty(&fernet_extra);
    assert_call(
        display_claude_tool_use("TaskUpdate", &fernet_extra),
        "TaskUpdate",
        r#"{"message":"gAAAAABx","extra":1}"#,
        None,
        Some(&fernet_pretty),
    );
    let fernet_bare = obj(json!({"message": "gAAAAABx"}));
    assert_call(
        display_claude_tool_use("TaskUpdate", &fernet_bare),
        "TaskUpdate",
        r#"{"message":"gAAAAABx"}"#,
        None,
        Some(&pretty(&fernet_bare)),
    );
    for tool in ["TaskStop", "Grep", "WebSearch"] {
        assert_call(display_claude_tool_use(tool, &fernet_extra), tool, "", None, Some(&fernet_pretty));
    }
    let mcp_bash = obj(json!({"command": "ls\npwd"}));
    assert_call(
        display_claude_tool_use("mcp__Bash", &mcp_bash),
        "Bash",
        "ls",
        None,
        Some(&pretty(&mcp_bash)),
    );
}
