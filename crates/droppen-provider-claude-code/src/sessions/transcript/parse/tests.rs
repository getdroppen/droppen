use std::path::PathBuf;

use droppen_instance::paths::Paths;
use droppen_sessions::chat_delivery;
use droppen_sessions::util::{FileRef, PatchHunk, QuestionEntry, QuestionOption, ToolDisplay};
use serde_json::json;

use super::*;

fn temp_paths() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(dir.path().to_path_buf());
    (dir, paths)
}

fn parse_raw_lines(paths: &Paths, session_id: &str, sidechain: bool, lines: &[&str]) -> (ClaudeParse, Vec<TranscriptItem>) {
    let file_path = PathBuf::from(format!("/tmp/{session_id}.jsonl"));
    let mut parse = ClaudeParse::new(&file_path, sidechain);
    let mut log = ItemLog::new();
    for line in lines {
        parse.line(paths, line, &mut log);
    }
    let items = log.into_parts().0.into_iter().map(Arc::unwrap_or_clone).collect();
    (parse, items)
}

fn parse_values(paths: &Paths, session_id: &str, sidechain: bool, records: &[Value]) -> (ClaudeParse, Vec<TranscriptItem>) {
    let lines: Vec<String> = records.iter().map(Value::to_string).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    parse_raw_lines(paths, session_id, sidechain, &refs)
}

fn assert_items_eq(actual: &[TranscriptItem], expected: &[TranscriptItem]) {
    assert_eq!(
        serde_json::to_value(actual).expect("serialize actual"),
        serde_json::to_value(expected).expect("serialize expected"),
    );
}

#[test]
fn preamble_ignores_blank_invalid_and_sidechain_without_latching_state() {
    let (_dir, paths) = temp_paths();
    let chats = chats_cwd(&paths).to_string_lossy().into_owned();
    let sidechain_line = json!({
        "type": "assistant",
        "isSidechain": true,
        "cwd": chats,
        "timestamp": "2026-08-30T10:00:00.000Z",
        "message": {"content": [{"type": "text", "text": "subagent line"}]},
    })
    .to_string();

    let (parse, items) = parse_raw_lines(
        &paths,
        "sess-preamble",
        false,
        &["", "   \t  ", "{not json", "[1, 2, 3]", "42", &sidechain_line],
    );

    assert_items_eq(&items, &[]);
    assert_eq!(parse.cwd, None, "sidechain early return must not latch cwd");
    assert!(!parse.deliveries_ready, "sidechain early return must not latch deliveries_ready");
    assert!(!parse.is_chat);
    assert!(parse.deliveries.is_none());

    // A later main-chain line still latches cwd and deliveries_ready cleanly.
    let main_line = json!({
        "type": "assistant",
        "cwd": chats,
        "timestamp": "2026-08-30T10:00:01.000Z",
        "message": {"content": [{"type": "text", "text": "main line"}]},
    })
    .to_string();
    let (parse, items) = parse_raw_lines(&paths, "sess-preamble", false, &[&sidechain_line, &main_line]);

    assert_items_eq(
        &items,
        &[make_item(Role::Assistant, ItemKind::Text, "main line", Some("2026-08-30T10:00:01.000Z"))],
    );
    assert_eq!(parse.cwd.as_deref(), Some(chats.as_str()));
    assert!(parse.deliveries_ready);
    assert!(parse.is_chat);
    assert!(parse.deliveries.is_some());
}

#[test]
fn preamble_cwd_latches_once_and_chat_deliveries_gate_on_chats_cwd_and_sidechain() {
    let (_dir, paths) = temp_paths();
    let chats = chats_cwd(&paths).to_string_lossy().into_owned();

    // First cwd is not chats_cwd: subsequent chats_cwd neither overwrites cwd nor enables chat mode.
    let (coding, coding_items) = parse_values(
        &paths,
        "sess-coding",
        false,
        &[
            json!({"type": "assistant", "cwd": "/work/first", "message": {"content": [{"type": "text", "text": "a"}]}}),
            json!({"type": "assistant", "cwd": chats, "message": {"content": [{"type": "text", "text": "b"}]}}),
        ],
    );
    assert_items_eq(
        &coding_items,
        &[
            make_item(Role::Assistant, ItemKind::Text, "a", None),
            make_item(Role::Assistant, ItemKind::Text, "b", None),
        ],
    );
    assert_eq!(coding.cwd.as_deref(), Some("/work/first"));
    assert!(coding.deliveries_ready);
    assert!(!coding.is_chat);
    assert!(coding.deliveries.is_none());

    // First line has no cwd; second line sets chats_cwd; third line does not overwrite it.
    let (chat, chat_items) = parse_values(
        &paths,
        "sess-chat",
        false,
        &[
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "before cwd"}]}}),
            json!({"type": "assistant", "cwd": chats, "message": {"content": [{"type": "text", "text": "in chat"}]}}),
            json!({"type": "assistant", "cwd": "/work/later", "message": {"content": [{"type": "text", "text": "still chat"}]}}),
        ],
    );
    assert_items_eq(
        &chat_items,
        &[
            make_item(Role::Assistant, ItemKind::Text, "before cwd", None),
            make_item(Role::Assistant, ItemKind::Text, "in chat", None),
            make_item(Role::Assistant, ItemKind::Text, "still chat", None),
        ],
    );
    assert_eq!(chat.cwd.as_deref(), Some(chats.as_str()));
    assert!(chat.deliveries_ready);
    assert!(chat.is_chat);
    assert!(chat.deliveries.is_some());

    // Sidechain session in chats_cwd parses sidechain entries but never opens deliveries.
    let png = paths.uploads_dir().join("u/sub.png").to_string_lossy().into_owned();
    chat_delivery::record(&paths, Source::Claude, "sess-sub", "q-sub", "from sub", &[png], &[]);
    let (sub, sub_items) = parse_values(
        &paths,
        "sess-sub",
        true,
        &[json!({
            "type": "user",
            "isSidechain": true,
            "cwd": chats,
            "timestamp": "2099-01-01T00:00:01.000Z",
            "message": {
                "content": [
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
                    {"type": "text", "text": "from sub"},
                ]
            },
        })],
    );
    assert_items_eq(
        &sub_items,
        &[make_item(Role::User, ItemKind::Text, "from sub", Some("2099-01-01T00:00:01.000Z"))],
    );
    assert_eq!(sub.cwd.as_deref(), Some(chats.as_str()));
    assert!(sub.deliveries_ready);
    assert!(!sub.is_chat);
    assert!(sub.deliveries.is_none());
}

#[test]
fn system_entries_handle_compact_boundary_local_command_and_unknown_subtypes() {
    let (_dir, paths) = temp_paths();
    let (_, items) = parse_values(
        &paths,
        "sess-system",
        false,
        &[
            json!({
                "type": "assistant",
                "timestamp": "2026-08-30T07:22:16.000Z",
                "message": {"content": [{"type": "text", "text": "before"}]},
            }),
            // Earlier UTC timestamp is clamped to the preceding item's timestamp.
            json!({
                "type": "system",
                "subtype": "compact_boundary",
                "timestamp": "2026-08-30T07:20:00.853Z",
                "content": "Conversation compacted",
                "compactMetadata": {"trigger": "manual", "preTokens": 100, "postTokens": 20},
            }),
            // Later UTC timestamp is preserved; missing content/metadata falls back to default label.
            json!({
                "type": "system",
                "subtype": "compact_boundary",
                "timestamp": "2026-08-30T07:25:00.000Z",
            }),
            // local_command stdout attaches to preceding Command item (is_error stays false).
            json!({
                "type": "user",
                "timestamp": "2026-08-30T07:26:00.000Z",
                "message": {"content": "<command-name>/compact</command-name>"},
            }),
            json!({
                "type": "system",
                "subtype": "local_command",
                "timestamp": "2026-08-30T07:26:01.000Z",
                "content": "<local-command-stdout>Compacted ok</local-command-stdout>",
            }),
            // local_command stderr attaches to preceding Command item with is_error = true.
            json!({
                "type": "user",
                "timestamp": "2026-08-30T07:27:00.000Z",
                "message": {"content": "<command-name>/clear</command-name>"},
            }),
            json!({
                "type": "system",
                "subtype": "local_command",
                "timestamp": "2026-08-30T07:27:01.000Z",
                "content": "<local-command-stderr>Could not clear</local-command-stderr>",
            }),
            // Orphaned stdout (preceding Command already has detail) clamps earlier timestamp.
            json!({
                "type": "system",
                "subtype": "local_command",
                "timestamp": "2026-08-30T07:00:00.000Z",
                "content": "<local-command-stdout>Orphaned stdout</local-command-stdout>",
            }),
            // Orphaned stderr emits standalone error system text.
            json!({
                "type": "system",
                "subtype": "local_command",
                "timestamp": "2026-08-30T07:28:00.000Z",
                "content": "<local-command-stderr>Orphaned stderr</local-command-stderr>",
            }),
            // local_command with blank/unrecognized content emits nothing.
            json!({"type": "system", "subtype": "local_command", "content": ""}),
            json!({"type": "system", "subtype": "local_command", "content": "plain text"}),
            json!({"type": "system", "subtype": "local_command", "content": "<local-command-stdout>   </local-command-stdout>"}),
            // Unknown and missing system subtypes emit nothing.
            json!({"type": "system", "subtype": "turn_duration", "durationMs": 500}),
            json!({"type": "system", "content": "no subtype"}),
        ],
    );

    let mut cmd_ok = make_tool_item(
        Role::System,
        ItemKind::Command,
        ToolDisplay {
            tool_name: Some("/compact".into()),
            text: String::new(),
            detail: Some("Compacted ok".into()),
            ..ToolDisplay::default()
        },
        Some("2026-08-30T07:26:00.000Z"),
    );
    cmd_ok.is_error = false;

    let mut cmd_err = make_tool_item(
        Role::System,
        ItemKind::Command,
        ToolDisplay {
            tool_name: Some("/clear".into()),
            text: String::new(),
            detail: Some("Could not clear".into()),
            ..ToolDisplay::default()
        },
        Some("2026-08-30T07:27:00.000Z"),
    );
    cmd_err.is_error = true;

    let mut orphan_err = make_item(Role::System, ItemKind::Text, "Orphaned stderr", Some("2026-08-30T07:28:00.000Z"));
    orphan_err.is_error = true;

    assert_items_eq(
        &items,
        &[
            make_item(Role::Assistant, ItemKind::Text, "before", Some("2026-08-30T07:22:16.000Z")),
            make_tool_item(
                Role::System,
                ItemKind::Compact,
                ToolDisplay {
                    text: "Conversation compacted".into(),
                    meta: Some("manual · 100 → 20 tokens".into()),
                    ..ToolDisplay::default()
                },
                Some("2026-08-30T07:22:16.000Z"),
            ),
            make_tool_item(
                Role::System,
                ItemKind::Compact,
                ToolDisplay {
                    text: "Conversation compacted".into(),
                    ..ToolDisplay::default()
                },
                Some("2026-08-30T07:25:00.000Z"),
            ),
            cmd_ok,
            cmd_err,
            make_item(Role::System, ItemKind::Text, "Orphaned stdout", Some("2026-08-30T07:27:00.000Z")),
            orphan_err,
        ],
    );
}

#[test]
fn assistant_entries_apply_author_marks_skip_blanks_and_leave_fallback_unmarked() {
    let (_dir, paths) = temp_paths();
    let (_, items) = parse_values(
        &paths,
        "sess-assistant",
        false,
        &[
            // `<synthetic>` marks text, thinking, and tool_use as synthetic with model = None,
            // while `fallback` bypasses the mark completely.
            json!({
                "type": "assistant",
                "timestamp": "t1",
                "message": {
                    "model": "<synthetic>",
                    "content": [
                        {"type": "thinking", "thinking": "checking limit"},
                        {"type": "text", "text": "Session limit reached"},
                        {"type": "tool_use", "id": "syn1", "name": "Bash", "input": {"command": "echo hi"}},
                        {"type": "fallback", "from": {"model": "claude-a"}, "to": {"model": "claude-b"}},
                    ]
                }
            }),
            // Whitespace and empty model names leave both synthetic and model as None.
            json!({
                "type": "assistant",
                "timestamp": "t2",
                "message": {"model": "   ", "content": [{"type": "text", "text": "blank model"}]},
            }),
            json!({
                "type": "assistant",
                "timestamp": "t3",
                "message": {"model": "", "content": [{"type": "text", "text": "empty model"}]},
            }),
            // Real model marks non-blank blocks, skips blank text/thinking and unknown blocks,
            // and leaves `fallback` unmarked.
            json!({
                "type": "assistant",
                "timestamp": "t4",
                "message": {
                    "model": "claude-opus-5",
                    "content": [
                        {"type": "text", "text": "  \n\t "},
                        {"type": "thinking", "thinking": "   "},
                        {"type": "thinking"},
                        {"type": "redacted_thinking", "data": "opaque"},
                        {"type": "text", "text": "real answer"},
                        {"type": "fallback", "from": {"model": "claude-x"}, "to": {"model": "claude-y"}},
                    ]
                }
            }),
        ],
    );

    let mut syn_thinking = make_item(Role::Assistant, ItemKind::Thinking, "checking limit", Some("t1"));
    syn_thinking.synthetic = Some(true);

    let mut syn_text = make_item(Role::Assistant, ItemKind::Text, "Session limit reached", Some("t1"));
    syn_text.synthetic = Some(true);

    let mut syn_tool = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("Bash", "$ echo hi", None, None),
        Some("t1"),
    );
    syn_tool.tool_use_id = Some("syn1".into());
    syn_tool.synthetic = Some(true);

    let mut real_text = make_item(Role::Assistant, ItemKind::Text, "real answer", Some("t4"));
    real_text.model = Some("claude-opus-5".into());

    assert_items_eq(
        &items,
        &[
            syn_thinking,
            syn_text,
            syn_tool,
            make_item(Role::System, ItemKind::Text, "model fallback: claude-a → claude-b", Some("t1")),
            make_item(Role::Assistant, ItemKind::Text, "blank model", Some("t2")),
            make_item(Role::Assistant, ItemKind::Text, "empty model", Some("t3")),
            real_text,
            make_item(Role::System, ItemKind::Text, "model fallback: claude-x → claude-y", Some("t4")),
        ],
    );
}

#[test]
fn assistant_tool_use_records_indices_paths_background_and_defaults() {
    let (_dir, paths) = temp_paths();
    let (parse, items) = parse_values(
        &paths,
        "sess-tools",
        false,
        &[json!({
            "type": "assistant",
            "timestamp": "t1",
            "message": {
                "model": "claude-opus-5",
                "content": [
                    // Index 0: leading text ensures tool_use indices are non-zero.
                    {"type": "text", "text": "starting"},
                    // Index 1: file_path takes precedence over path.
                    {"type": "tool_use", "id": "t_both", "name": "Read", "input": {"file_path": "/a/primary.png", "path": "/a/secondary.png"}},
                    // Index 2: path is used when file_path is absent.
                    {"type": "tool_use", "id": "t_path", "name": "Read", "input": {"path": "/a/fallback.png"}},
                    // Index 3: whitespace file_path is not recorded.
                    {"type": "tool_use", "id": "t_blank_fp", "name": "Read", "input": {"file_path": "   ", "path": "/a/ignored.png"}},
                    // Index 4: whitespace path is not recorded.
                    {"type": "tool_use", "id": "t_blank_p", "name": "Read", "input": {"path": " \t "}},
                    // Index 5: run_in_background sets background = Some(true).
                    {"type": "tool_use", "id": "t_bg", "name": "Bash", "input": {"command": "sleep 5", "run_in_background": true}},
                    // Index 6: AskUserQuestion populates question and pending_questions at index 6.
                    {
                        "type": "tool_use",
                        "id": "t_ask",
                        "name": "AskUserQuestion",
                        "input": {
                            "questions": [{
                                "question": "Proceed?",
                                "options": [{"label": "Yes", "description": "continue"}],
                            }]
                        }
                    },
                    // Index 7: non-AskUserQuestion with a questions field does not populate pending_questions.
                    {
                        "type": "tool_use",
                        "id": "t_other",
                        "name": "CustomTool",
                        "input": {"questions": [{"question": "Not a prompt?"}]},
                    },
                    // Index 8: missing id, missing name (defaults to "tool"), missing input.
                    {"type": "tool_use"},
                ]
            }
        })],
    );

    let with_model = |mut item: TranscriptItem| {
        item.model = Some("claude-opus-5".into());
        item
    };

    let mut exp_both = with_model(make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("Read", "/a/primary.png", None, None),
        Some("t1"),
    ));
    exp_both.tool_use_id = Some("t_both".into());

    let mut exp_path = with_model(make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("Read", "", None, None),
        Some("t1"),
    ));
    exp_path.tool_use_id = Some("t_path".into());

    let mut exp_blank_fp = with_model(make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("Read", "   ", None, None),
        Some("t1"),
    ));
    exp_blank_fp.tool_use_id = Some("t_blank_fp".into());

    let mut exp_blank_p = with_model(make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("Read", "", None, None),
        Some("t1"),
    ));
    exp_blank_p.tool_use_id = Some("t_blank_p".into());

    let mut exp_bg = with_model(make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("Bash", "$ sleep 5", None, None),
        Some("t1"),
    ));
    exp_bg.tool_use_id = Some("t_bg".into());
    exp_bg.background = Some(true);

    let mut exp_ask = with_model(make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("AskUserQuestion", "Proceed?", None, Some("Proceed?\n◦ Yes — continue".into())),
        Some("t1"),
    ));
    exp_ask.tool_use_id = Some("t_ask".into());
    exp_ask.question = Nullable(Some(vec![QuestionEntry {
        question: "Proceed?".into(),
        header: Nullable(None),
        multi_select: false,
        options: vec![QuestionOption {
            label: "Yes".into(),
            description: Nullable(Some("continue".into())),
        }],
    }]));

    let other_input = json!({"questions": [{"question": "Not a prompt?"}]});
    let mut exp_other = with_model(make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        display_claude_tool_use("CustomTool", other_input.as_object().expect("object")),
        Some("t1"),
    ));
    exp_other.tool_use_id = Some("t_other".into());

    let exp_anon = with_model(make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("tool", "", None, None),
        Some("t1"),
    ));

    assert_items_eq(
        &items,
        &[
            with_model(make_item(Role::Assistant, ItemKind::Text, "starting", Some("t1"))),
            exp_both,
            exp_path,
            exp_blank_fp,
            exp_blank_p,
            exp_bg,
            exp_ask,
            exp_other,
            exp_anon,
        ],
    );

    assert_eq!(parse.tool_items.get("t_both"), Some(&1));
    assert_eq!(parse.tool_items.get("t_path"), Some(&2));
    assert_eq!(parse.tool_items.get("t_blank_fp"), Some(&3));
    assert_eq!(parse.tool_items.get("t_blank_p"), Some(&4));
    assert_eq!(parse.tool_items.get("t_bg"), Some(&5));
    assert_eq!(parse.tool_items.get("t_ask"), Some(&6));
    assert_eq!(parse.tool_items.get("t_other"), Some(&7));
    assert_eq!(parse.tool_items.len(), 7, "tool_use without id is not indexed");

    assert_eq!(parse.pending_questions.len(), 1);
    assert_eq!(parse.pending_questions.get("t_ask"), Some(&6));

    assert_eq!(parse.tool_paths.get("t_both").map(String::as_str), Some("/a/primary.png"));
    assert_eq!(parse.tool_paths.get("t_path").map(String::as_str), Some("/a/fallback.png"));
    assert_eq!(parse.tool_paths.get("t_blank_fp"), None);
    assert_eq!(parse.tool_paths.get("t_blank_p"), None);
    assert_eq!(parse.tool_paths.len(), 2);

    assert_eq!(parse.tool_names.len(), 7);
    assert_eq!(parse.tool_names.get("t_ask").map(String::as_str), Some("AskUserQuestion"));
}

#[test]
fn user_meta_and_compact_summary_short_circuit_before_deliveries() {
    let (_dir, paths) = temp_paths();
    let png = paths.uploads_dir().join("u/pic.png").to_string_lossy().into_owned();
    chat_delivery::record(&paths, Source::Claude, "sess-meta", "q-1", "the summary", std::slice::from_ref(&png), &[]);

    // Coding session: neither isMeta nor isCompactSummary (even with an image block) opens deliveries.
    let (coding, coding_items) = parse_values(
        &paths,
        "sess-meta",
        false,
        &[
            json!({"type": "system", "subtype": "compact_boundary", "cwd": "/work/proj", "timestamp": "2099-01-01T00:00:00.000Z"}),
            json!({
                "type": "user",
                "isMeta": true,
                "timestamp": "2099-01-01T00:00:01.000Z",
                "message": {
                    "content": [
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
                        {"type": "text", "text": "the summary"},
                        {"type": "tool_result", "tool_use_id": "t1", "content": "ignored"},
                    ]
                }
            }),
            json!({
                "type": "user",
                "isCompactSummary": true,
                "timestamp": "2099-01-01T00:00:01.000Z",
                "message": {
                    "content": [
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
                        {"type": "text", "text": "the summary"},
                    ]
                }
            }),
            // Blank compact summary emits nothing.
            json!({
                "type": "user",
                "isCompactSummary": true,
                "timestamp": "2099-01-01T00:00:02.000Z",
                "message": {"content": "   "},
            }),
        ],
    );
    assert!(coding.deliveries.is_none(), "isCompactSummary must return before opening deliveries");
    assert_items_eq(
        &coding_items,
        &[make_tool_item(
            Role::System,
            ItemKind::Compact,
            ToolDisplay {
                text: "Conversation compacted".into(),
                detail: Some("the summary".into()),
                ..ToolDisplay::default()
            },
            Some("2099-01-01T00:00:00.000Z"),
        )],
    );

    // Chat session where deliveries are already open: isCompactSummary must not consume a matching row.
    let chats = chats_cwd(&paths).to_string_lossy().into_owned();
    chat_delivery::record(
        &paths,
        Source::Claude,
        "sess-chat-compact",
        "q-2",
        "orphan summary",
        std::slice::from_ref(&png),
        &[],
    );
    let (_, chat_items) = parse_values(
        &paths,
        "sess-chat-compact",
        false,
        &[
            json!({
                "type": "user",
                "cwd": chats,
                "isCompactSummary": true,
                "timestamp": "2099-01-01T00:00:01.000Z",
                "message": {"content": "orphan summary"},
            }),
            json!({
                "type": "user",
                "timestamp": "2099-01-01T00:00:02.000Z",
                "message": {"content": "orphan summary"},
            }),
        ],
    );

    let mut exp_user = make_item(Role::User, ItemKind::Text, "orphan summary", Some("2099-01-01T00:00:02.000Z"));
    exp_user.images = Some(vec![png]);
    assert_items_eq(
        &chat_items,
        &[
            make_tool_item(
                Role::System,
                ItemKind::Compact,
                ToolDisplay {
                    text: "Conversation compacted".into(),
                    detail: Some("orphan summary".into()),
                    ..ToolDisplay::default()
                },
                Some("2099-01-01T00:00:01.000Z"),
            ),
            exp_user,
        ],
    );
}

#[test]
fn user_delivery_is_consumed_only_by_user_items_and_falls_back_when_unused() {
    let (_dir, paths) = temp_paths();
    let chats = chats_cwd(&paths).to_string_lossy().into_owned();
    let png1 = paths.uploads_dir().join("u/1.png").to_string_lossy().into_owned();
    let png2 = paths.uploads_dir().join("u/2.png").to_string_lossy().into_owned();
    let pdf = paths.uploads_dir().join("u/spec.pdf").to_string_lossy().into_owned();

    // Case 1: System text block before real User text block must NOT consume pending_delivery;
    // the first real User item consumes it, and a second User text block does not duplicate it.
    chat_delivery::record(
        &paths,
        Source::Claude,
        "sess-deliv-1",
        "q-1",
        "[Request interrupted by user]\n[Image #1] hello with pic\nsecond user block",
        std::slice::from_ref(&png1),
        &[],
    );
    let (_, items_1) = parse_values(
        &paths,
        "sess-deliv-1",
        false,
        &[json!({
            "type": "user",
            "cwd": chats,
            "timestamp": "2099-01-01T00:00:01.000Z",
            "message": {
                "content": [
                    {"type": "text", "text": "[Request interrupted by user]"},
                    {"type": "text", "text": "[Image #1] hello with pic"},
                    {"type": "text", "text": "second user block"},
                ]
            }
        })],
    );
    let mut exp_first_user = make_item(Role::User, ItemKind::Text, "hello with pic", Some("2099-01-01T00:00:01.000Z"));
    exp_first_user.images = Some(vec![png1]);
    assert_items_eq(
        &items_1,
        &[
            make_item(
                Role::System,
                ItemKind::Text,
                "Request interrupted by user",
                Some("2099-01-01T00:00:01.000Z"),
            ),
            exp_first_user,
            make_item(Role::User, ItemKind::Text, "second user block", Some("2099-01-01T00:00:01.000Z")),
        ],
    );

    // Case 2: Only non-User blocks (slash command + tool_result) with an attached delivery:
    // delivery stays unconsumed and emits a trailing empty-text user item carrying the image.
    chat_delivery::record(
        &paths,
        Source::Claude,
        "sess-deliv-2",
        "q-2",
        "<command-name>/status</command-name>",
        std::slice::from_ref(&png2),
        &[],
    );
    let (_, items_2) = parse_values(
        &paths,
        "sess-deliv-2",
        false,
        &[json!({
            "type": "user",
            "cwd": chats,
            "timestamp": "2099-01-01T00:00:02.000Z",
            "message": {
                "content": [
                    {"type": "text", "text": "<command-name>/status</command-name>"},
                    {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
                ]
            }
        })],
    );
    let mut exp_res = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        ToolDisplay::result("ok", None, Some("ok".into()), false),
        Some("2099-01-01T00:00:02.000Z"),
    );
    exp_res.result_of = Some("t1".into());
    let mut exp_fallback_img = make_item(Role::User, ItemKind::Text, "", Some("2099-01-01T00:00:02.000Z"));
    exp_fallback_img.images = Some(vec![png2]);
    assert_items_eq(
        &items_2,
        &[
            make_tool_item(
                Role::System,
                ItemKind::Command,
                ToolDisplay {
                    tool_name: Some("/status".into()),
                    text: String::new(),
                    ..ToolDisplay::default()
                },
                Some("2099-01-01T00:00:02.000Z"),
            ),
            exp_res,
            exp_fallback_img,
        ],
    );

    // Case 3: Unconsumed delivery with files only emits a trailing empty-text user item with FileRef.
    chat_delivery::record(&paths, Source::Claude, "sess-deliv-3", "q-3", "", &[], std::slice::from_ref(&pdf));
    let (_, items_3) = parse_values(
        &paths,
        "sess-deliv-3",
        false,
        &[json!({
            "type": "user",
            "cwd": chats,
            "timestamp": "2099-01-01T00:00:03.000Z",
            "message": {"content": [{"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERg=="}}]},
        })],
    );
    let mut exp_fallback_file = make_item(Role::User, ItemKind::Text, "", Some("2099-01-01T00:00:03.000Z"));
    exp_fallback_file.files = Some(vec![FileRef {
        name: "spec.pdf".into(),
        path: pdf,
    }]);
    assert_items_eq(&items_3, &[exp_fallback_file]);

    // Case 4: Unconsumed delivery with BOTH empty images and empty files emits NO trailing empty item.
    chat_delivery::record(&paths, Source::Claude, "sess-deliv-4", "q-4", "", &[], &[]);
    let (_, items_4) = parse_values(
        &paths,
        "sess-deliv-4",
        false,
        &[json!({
            "type": "user",
            "cwd": chats,
            "timestamp": "2099-01-01T00:00:04.000Z",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "t2", "content": "done"}]},
        })],
    );
    let mut exp_res_only = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        ToolDisplay::result("done", None, Some("done".into()), false),
        Some("2099-01-01T00:00:04.000Z"),
    );
    exp_res_only.result_of = Some("t2".into());
    assert_items_eq(&items_4, &[exp_res_only]);
}

#[test]
fn user_tool_results_resolve_questions_errors_names_patches_and_mixed_block_order() {
    let (dir, paths) = temp_paths();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).expect("proj dir");
    let pic = project.join("pic.png");
    std::fs::write(&pic, b"png").expect("pic");
    let hunk_json = json!({
        "oldStart": 1,
        "oldLines": 1,
        "newStart": 1,
        "newLines": 1,
        "lines": ["-old", "+new"],
    });
    let expected_hunk = PatchHunk {
        old_start: 1,
        old_lines: 1,
        new_start: 1,
        new_lines: 1,
        lines: vec!["-old".into(), "+new".into()],
    };

    let (parse, items) = parse_values(
        &paths,
        "sess-results",
        false,
        &[
            // Assistant sets up AskUserQuestion, MCP tool (shortened name), and Read with relative `path`.
            json!({
                "type": "assistant",
                "cwd": project.to_string_lossy(),
                "timestamp": "t1",
                "message": {
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "q1",
                            "name": "AskUserQuestion",
                            "input": {"questions": [{"question": "Ship?", "options": [{"label": "Yes"}]}]},
                        },
                        {"type": "tool_use", "id": "e1", "name": "mcp__srv__edit_file", "input": {}},
                        {"type": "tool_use", "id": "r1", "name": "Read", "input": {"path": "pic.png"}},
                    ]
                }
            }),
            // Entry 1: mixed blocks in one user entry with exactly 1 tool_result -> patch attaches, order preserved.
            json!({
                "type": "user",
                "timestamp": "t2",
                "toolUseResult": {"structuredPatch": [hunk_json.clone()]},
                "message": {
                    "content": [
                        {"type": "text", "text": "<command-name>/check</command-name>"},
                        {"type": "text", "text": "<local-command-stdout>all green</local-command-stdout>"},
                        {"type": "tool_result", "tool_use_id": "e1", "content": "ok"},
                        {"type": "text", "text": "follow-up note"},
                        {"type": "unknown_block", "ignored": true},
                    ]
                }
            }),
            // Entry 2: 2 tool_results + structuredPatch -> patch is dropped; q1 answered (clears question);
            // r1 has is_error: true and image block resolved against cwd.
            json!({
                "type": "user",
                "timestamp": "t3",
                "toolUseResult": {"structuredPatch": [hunk_json]},
                "message": {
                    "content": [
                        {"type": "tool_result", "tool_use_id": "q1", "content": "Yes"},
                        {
                            "type": "tool_result",
                            "tool_use_id": "r1",
                            "is_error": true,
                            "content": [{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}],
                        },
                    ]
                }
            }),
            // Entry 3: unseen id and missing id.
            json!({
                "type": "user",
                "timestamp": "t4",
                "message": {
                    "content": [
                        {"type": "tool_result", "tool_use_id": "unseen", "content": "mystery"},
                        {"type": "tool_result", "content": "anonymous"},
                    ]
                }
            }),
        ],
    );

    // Index 0: AskUserQuestion, whose question field was cleared when q1 was answered.
    let mut exp_q = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("AskUserQuestion", "Ship?", None, Some("Ship?\n◦ Yes".into())),
        Some("t1"),
    );
    exp_q.tool_use_id = Some("q1".into());
    exp_q.question = Nullable(None);

    // Index 1: MCP edit_file call.
    let mut exp_e = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("srv:edit_file", "", None, None),
        Some("t1"),
    );
    exp_e.tool_use_id = Some("e1".into());

    // Index 2: Read call.
    let mut exp_r = make_tool_item(Role::Assistant, ItemKind::ToolUse, ToolDisplay::call("Read", "", None, None), Some("t1"));
    exp_r.tool_use_id = Some("r1".into());

    // Index 3: Command with folded stdout.
    let exp_cmd = make_tool_item(
        Role::System,
        ItemKind::Command,
        ToolDisplay {
            tool_name: Some("/check".into()),
            text: String::new(),
            detail: Some("all green".into()),
            ..ToolDisplay::default()
        },
        Some("t2"),
    );

    let result_display = |tool_name: Option<&str>, text: &str, detail: &str, is_error: bool| ToolDisplay {
        tool_name: tool_name.map(str::to_owned),
        text: text.into(),
        detail: Some(detail.into()),
        is_error,
        ..ToolDisplay::default()
    };

    // Index 4: Single tool_result inherits shortened name and structured_patch.
    let mut exp_e_res = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        result_display(Some("srv:edit_file"), "ok", "ok", false),
        Some("t2"),
    );
    exp_e_res.result_of = Some("e1".into());
    exp_e_res.structured_patch = Some(vec![expected_hunk]);

    // Index 5: Trailing user text block from entry 1.
    let exp_note = make_item(Role::User, ItemKind::Text, "follow-up note", Some("t2"));

    // Index 6: Answer to q1 (no patch because entry had 2 results).
    let mut exp_q_res = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        result_display(Some("AskUserQuestion"), "Yes", "Yes", false),
        Some("t3"),
    );
    exp_q_res.result_of = Some("q1".into());

    // Index 7: Error image result for r1 (no patch, resolves image from tool_paths + cwd).
    let mut exp_r_res = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        result_display(Some("Read"), "[1 image]", "[1 image]", true),
        Some("t3"),
    );
    exp_r_res.result_of = Some("r1".into());
    exp_r_res.images = Some(vec![pic.to_string_lossy().into_owned()]);

    // Index 8: Result with unseen id -> tool_name = None, result_of = Some("unseen").
    let mut exp_unseen = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        result_display(None, "mystery", "mystery", false),
        Some("t4"),
    );
    exp_unseen.result_of = Some("unseen".into());

    // Index 9: Result without id -> tool_name = None, result_of = None.
    let exp_anon = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        result_display(None, "anonymous", "anonymous", false),
        Some("t4"),
    );

    assert_items_eq(
        &items,
        &[
            exp_q, exp_e, exp_r, exp_cmd, exp_e_res, exp_note, exp_q_res, exp_r_res, exp_unseen, exp_anon,
        ],
    );

    assert!(parse.pending_questions.is_empty(), "answered question must be removed");
    assert_eq!(parse.result_items.get("e1"), Some(&4));
    assert_eq!(parse.result_items.get("q1"), Some(&6));
    assert_eq!(parse.result_items.get("r1"), Some(&7));
    assert_eq!(parse.result_items.get("unseen"), Some(&8));
    assert_eq!(parse.result_items.len(), 4, "tool_result without id is not indexed");
}

#[test]
fn attachment_entries_handle_item_command_output_and_none_and_unknown_types() {
    let (_dir, paths) = temp_paths();
    let (_, items) = parse_values(
        &paths,
        "sess-attach",
        false,
        &[
            // Preceding slash command so the next attachment CommandOutput folds into it.
            json!({
                "type": "user",
                "timestamp": "t1",
                "message": {"content": "<command-name>/compact</command-name>"},
            }),
            // Outcome 1a: CommandOutput folded onto preceding Command.
            json!({
                "type": "attachment",
                "timestamp": "t2",
                "attachment": {
                    "type": "queued_command",
                    "commandMode": "prompt",
                    "prompt": "<local-command-stdout>Done compacting</local-command-stdout>",
                },
            }),
            // Outcome 1b: CommandOutput orphaned (preceding Command already has detail).
            json!({
                "type": "attachment",
                "timestamp": "t3",
                "attachment": {
                    "type": "queued_command",
                    "commandMode": "prompt",
                    "prompt": "<local-command-stdout>Orphaned output</local-command-stdout>",
                },
            }),
            // Outcome 2a: Item (user steer).
            json!({
                "type": "attachment",
                "timestamp": "t4",
                "attachment": {
                    "type": "queued_command",
                    "commandMode": "prompt",
                    "prompt": "mid-turn steer",
                },
            }),
            // Outcome 2b: Item (peer message).
            json!({
                "type": "attachment",
                "timestamp": "t5",
                "attachment": {
                    "type": "queued_command",
                    "commandMode": "prompt",
                    "origin": {"kind": "peer", "from": "worker-1"},
                    "prompt": "report body",
                },
            }),
            // Outcome 3: None (task-notification, non-queued attachment, blank prompt).
            json!({
                "type": "attachment",
                "timestamp": "t6",
                "attachment": {
                    "type": "queued_command",
                    "commandMode": "task-notification",
                    "prompt": "hidden",
                },
            }),
            json!({
                "type": "attachment",
                "timestamp": "t7",
                "attachment": {"type": "task_reminder", "content": "ignored"},
            }),
            json!({
                "type": "attachment",
                "timestamp": "t8",
                "attachment": {"type": "queued_command", "commandMode": "prompt", "prompt": "   "},
            }),
            // Unknown and missing entry types emit nothing.
            json!({"type": "queue-operation", "operation": "enqueue"}),
            json!({"type": "progress", "data": {"step": 1}}),
            json!({"timestamp": "t9"}),
        ],
    );

    let mut exp_peer = make_tool_item(
        Role::System,
        ItemKind::Text,
        ToolDisplay {
            text: "↩ message from another agent · worker-1".into(),
            detail: Some("report body".into()),
            ..ToolDisplay::default()
        },
        Some("t5"),
    );
    exp_peer.background = Some(true);
    exp_peer.task_agent_id = Some("worker-1".into());

    assert_items_eq(
        &items,
        &[
            make_tool_item(
                Role::System,
                ItemKind::Command,
                ToolDisplay {
                    tool_name: Some("/compact".into()),
                    text: String::new(),
                    detail: Some("Done compacting".into()),
                    ..ToolDisplay::default()
                },
                Some("t1"),
            ),
            make_item(Role::System, ItemKind::Text, "Orphaned output", Some("t3")),
            make_item(Role::User, ItemKind::Text, "mid-turn steer", Some("t4")),
            exp_peer,
        ],
    );
}

#[test]
fn incremental_line_reads_match_single_pass_across_every_split_point() {
    let (dir, paths) = temp_paths();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).expect("proj dir");
    let pic = project.join("shot.png");
    std::fs::write(&pic, b"png").expect("pic");

    let lines: Vec<String> = [
        json!({"type": "user", "cwd": project.to_string_lossy(), "timestamp": "2026-08-30T10:00:00.000Z", "message": {"content": "start"}}),
        json!({
            "type": "assistant",
            "timestamp": "2026-08-30T10:00:01.000Z",
            "message": {
                "model": "claude-opus-5",
                "content": [
                    {"type": "tool_use", "id": "q1", "name": "AskUserQuestion", "input": {"questions": [{"question": "Go?", "options": [{"label": "Yes"}]}]}},
                    {"type": "tool_use", "id": "r1", "name": "Read", "input": {"file_path": "shot.png"}},
                    {"type": "tool_use", "id": "b1", "name": "Bash", "input": {"command": "echo hi", "run_in_background": true}},
                ]
            }
        }),
        // Split between tool_use/question above and tool_result/answer below.
        json!({
            "type": "user",
            "timestamp": "2026-08-30T10:00:02.000Z",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "q1", "content": "Yes"}]},
        }),
        json!({
            "type": "user",
            "timestamp": "2026-08-30T10:00:03.000Z",
            "message": {
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "r1",
                    "content": [{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}],
                }]
            }
        }),
        json!({
            "type": "user",
            "timestamp": "2026-08-30T10:00:04.000Z",
            "toolUseResult": {"structuredPatch": [{"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1, "lines": ["-a", "+b"]}]},
            "message": {"content": [{"type": "tool_result", "tool_use_id": "b1", "content": "hi"}]},
        }),
        json!({"type": "system", "subtype": "compact_boundary", "timestamp": "2026-08-30T09:59:00.000Z", "compactMetadata": {"trigger": "auto"}}),
        json!({"type": "user", "isCompactSummary": true, "timestamp": "2026-08-30T10:00:05.000Z", "message": {"content": "summary body"}}),
        json!({"type": "user", "timestamp": "2026-08-30T10:00:06.000Z", "message": {"content": "<command-name>/compact</command-name>"}}),
        json!({"type": "system", "subtype": "local_command", "timestamp": "2026-08-30T10:00:07.000Z", "content": "<local-command-stderr>failed</local-command-stderr>"}),
        json!({"type": "attachment", "timestamp": "2026-08-30T10:00:08.000Z", "attachment": {"type": "queued_command", "commandMode": "prompt", "prompt": "keep going"}}),
        json!({
            "type": "assistant",
            "timestamp": "2026-08-30T10:00:09.000Z",
            "message": {
                "model": "<synthetic>",
                "content": [
                    {"type": "text", "text": "rate limited"},
                    {"type": "fallback", "from": {"model": "a"}, "to": {"model": "b"}},
                ]
            }
        }),
    ]
    .into_iter()
    .map(|value| value.to_string())
    .collect();

    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let (_, whole) = parse_raw_lines(&paths, "sess-inc", false, &refs);

    let file_path = PathBuf::from("/tmp/sess-inc.jsonl");
    for split in 1..lines.len() {
        let mut parse = ClaudeParse::new(&file_path, false);
        let mut first_log = ItemLog::new();
        for line in &lines[..split] {
            parse.line(&paths, line, &mut first_log);
        }
        let (first_items, _) = first_log.into_parts();

        let mut resumed_log = ItemLog::resume(first_items);
        for line in &lines[split..] {
            parse.line(&paths, line, &mut resumed_log);
        }
        let resumed: Vec<TranscriptItem> = resumed_log.into_parts().0.into_iter().map(Arc::unwrap_or_clone).collect();
        assert_items_eq(&resumed, &whole);
    }
}

#[test]
fn user_command_output_blocks_leave_delivery_for_user_text() {
    let (_dir, paths) = temp_paths();
    let png = paths.uploads_dir().join("u/5.png").to_string_lossy().into_owned();
    for output in [
        "<local-command-stdout>done</local-command-stdout>",
        "<local-command-stdout>  </local-command-stdout>",
    ] {
        let id = if output.contains("done") { "sess-out" } else { "sess-blank" };
        let text = format!("{output}\nwith pic");
        chat_delivery::record(&paths, Source::Claude, id, "q", &text, std::slice::from_ref(&png), &[]);
        let (_, items) = parse_values(
            &paths,
            id,
            false,
            &[json!({
                "type": "user",
                "cwd": chats_cwd(&paths).to_string_lossy(),
                "timestamp": "2099-01-01T00:00:01.000Z",
                "message": {"content": [{"type": "text", "text": output}, {"type": "text", "text": "with pic"}]},
            })],
        );
        let mut words = make_item(Role::User, ItemKind::Text, "with pic", Some("2099-01-01T00:00:01.000Z"));
        words.images = Some(vec![png.clone()]);
        let mut expected = vec![words];
        if output.contains("done") {
            expected.insert(0, make_item(Role::System, ItemKind::Text, "done", Some("2099-01-01T00:00:01.000Z")));
        }
        assert_items_eq(&items, &expected);
    }
}

#[test]
fn user_document_block_alone_looks_up_delivery_in_coding_session() {
    let (_dir, paths) = temp_paths();
    let pdf = paths.uploads_dir().join("u/spec.pdf").to_string_lossy().into_owned();
    chat_delivery::record(&paths, Source::Claude, "sess-doc", "q", "read this", &[], std::slice::from_ref(&pdf));
    let (_, items) = parse_values(
        &paths,
        "sess-doc",
        false,
        &[json!({
            "type": "user",
            "cwd": "/work/proj",
            "timestamp": "2099-01-01T00:00:01.000Z",
            "message": {"content": [{"type": "document", "source": {}}, {"type": "text", "text": "read this"}]},
        })],
    );
    let mut words = make_item(Role::User, ItemKind::Text, "read this", Some("2099-01-01T00:00:01.000Z"));
    words.files = Some(vec![FileRef {
        name: "spec.pdf".into(),
        path: pdf,
    }]);
    assert_items_eq(&items, &[words]);
}

#[test]
fn user_compact_summary_blocks_join_with_newlines() {
    let (_dir, paths) = temp_paths();
    let (_, items) = parse_values(
        &paths,
        "sess-sum",
        false,
        &[json!({
            "type": "user",
            "isCompactSummary": true,
            "timestamp": "t1",
            "message": {"content": [{"type": "text", "text": "one"}, {"type": "text", "text": "two"}]},
        })],
    );
    assert_items_eq(
        &items,
        &[make_tool_item(
            Role::System,
            ItemKind::Compact,
            ToolDisplay {
                text: "Conversation compacted".into(),
                detail: Some("one\ntwo".into()),
                ..ToolDisplay::default()
            },
            Some("t1"),
        )],
    );
}
