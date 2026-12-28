use droppen_sessions::util::McpNoticeReason;
use serde_json::json;

use super::*;

fn parse_values(records: &[Value]) -> Vec<TranscriptItem> {
    let lines: Vec<String> = records.iter().map(Value::to_string).collect();
    parse_lines(lines.iter().map(String::as_str))
}

fn assert_items_eq(actual: &[TranscriptItem], expected: &[TranscriptItem]) {
    assert_eq!(
        serde_json::to_value(actual).expect("serialize actual"),
        serde_json::to_value(expected).expect("serialize expected"),
    );
}

#[test]
fn deltas_concat_same_kind_switch_kinds_normalize_unknown_and_keep_first_timestamp() {
    let items = parse_values(&[
        json!({"type": "delta", "kind": "text", "text": "Hel", "timestamp": "t1"}),
        json!({"type": "delta", "kind": "text", "text": "lo", "timestamp": "t2"}),
        json!({"type": "delta", "kind": "custom", "text": "!", "timestamp": "t3"}),
        json!({"type": "delta", "text": "?", "timestamp": "t4"}),
        json!({"type": "delta", "kind": "thinking", "text": "hm", "timestamp": "t5"}),
        json!({"type": "delta", "kind": "thinking", "text": "m", "timestamp": "t6"}),
        json!({"type": "delta", "kind": "text", "text": "back", "timestamp": "t7"}),
    ]);

    assert_items_eq(
        &items,
        &[
            make_item(Role::Assistant, ItemKind::Text, "Hello!?", Some("t1")),
            make_item(Role::Assistant, ItemKind::Thinking, "hmm", Some("t5")),
            make_item(Role::Assistant, ItemKind::Text, "back", Some("t7")),
        ],
    );

    let untimed_first = parse_values(&[
        json!({"type": "delta", "kind": "text", "text": "a"}),
        json!({"type": "delta", "kind": "text", "text": "b", "timestamp": "t2"}),
    ]);
    assert_items_eq(&untimed_first, &[make_item(Role::Assistant, ItemKind::Text, "ab", None)]);
}

#[test]
fn complete_runs_merge_matching_open_run_close_mismatched_and_work_standalone() {
    let items = parse_values(&[
        // Matching open text run: keep start timestamp, discard buffered delta text.
        json!({"type": "delta", "kind": "text", "text": "partial", "timestamp": "t1"}),
        json!({"type": "assistant", "text": "final answer", "timestamp": "t2"}),
        // Matching open thinking run: keep start timestamp, discard buffered delta text.
        json!({"type": "delta", "kind": "thinking", "text": "part", "timestamp": "t3"}),
        json!({"type": "thinking", "text": "full thought", "timestamp": "t4"}),
        // Matching open run with no start timestamp falls back to the complete record's timestamp.
        json!({"type": "delta", "kind": "text", "text": "untimed"}),
        json!({"type": "assistant", "text": "timed close", "timestamp": "t5"}),
        // Mismatched open thinking run closed before complete assistant record.
        json!({"type": "delta", "kind": "thinking", "text": "ponder", "timestamp": "t6"}),
        json!({"type": "assistant", "text": "answer", "timestamp": "t7"}),
        // Mismatched open text run closed before complete thinking record.
        json!({"type": "delta", "kind": "text", "text": "draft", "timestamp": "t8"}),
        json!({"type": "thinking", "text": "afterthought", "timestamp": "t9"}),
        // Standalone complete records with no open run.
        json!({"type": "assistant", "text": "solo text", "timestamp": "t10"}),
        json!({"type": "thinking", "text": "solo thought", "timestamp": "t11"}),
    ]);

    assert_items_eq(
        &items,
        &[
            make_item(Role::Assistant, ItemKind::Text, "final answer", Some("t1")),
            make_item(Role::Assistant, ItemKind::Thinking, "full thought", Some("t3")),
            make_item(Role::Assistant, ItemKind::Text, "timed close", Some("t5")),
            make_item(Role::Assistant, ItemKind::Thinking, "ponder", Some("t6")),
            make_item(Role::Assistant, ItemKind::Text, "answer", Some("t7")),
            make_item(Role::Assistant, ItemKind::Text, "draft", Some("t8")),
            make_item(Role::Assistant, ItemKind::Thinking, "afterthought", Some("t9")),
            make_item(Role::Assistant, ItemKind::Text, "solo text", Some("t10")),
            make_item(Role::Assistant, ItemKind::Thinking, "solo thought", Some("t11")),
        ],
    );
}

#[test]
fn metadata_events_keep_open_run_while_unknown_types_close_it() {
    let lines = [
        r#"{"type":"delta","kind":"text","text":"A","timestamp":"t1"}"#,
        r#"{"type":"session","id":"s1","timestamp":"t2"}"#,
        r#"{"type":"session_switch","agentSessionId":"a2","timestamp":"t3"}"#,
        r#"{"type":"usage","used":10,"size":100,"timestamp":"t4"}"#,
        r#"{"type":"config","model":"m1","timestamp":"t5"}"#,
        "not valid json",
        "[1, 2, 3]",
        r#"{"type":"delta","kind":"text","text":"B","timestamp":"t6"}"#,
        r#"{"type":"unrecognized_event","timestamp":"t7"}"#,
        r#"{"type":"delta","kind":"text","text":"C","timestamp":"t8"}"#,
        r#"{"timestamp":"t9"}"#,
        r#"{"type":"delta","kind":"text","text":"D","timestamp":"t10"}"#,
    ];

    let items = parse_lines(lines.into_iter());
    assert_items_eq(
        &items,
        &[
            make_item(Role::Assistant, ItemKind::Text, "AB", Some("t1")),
            make_item(Role::Assistant, ItemKind::Text, "C", Some("t8")),
            make_item(Role::Assistant, ItemKind::Text, "D", Some("t10")),
        ],
    );
}

#[test]
fn tool_call_new_records_with_and_without_id_and_null_input() {
    let mut parser = AcpParser::default();
    let mut log = ItemLog::new();
    let records = [
        json!({"type": "tool_call", "id": "c1", "kind": "execute", "title": "ls -la", "input": null, "timestamp": "t1"}),
        json!({
            "type": "tool_call",
            "id": "c2",
            "kind": "edit",
            "title": "Edit",
            "input": {"Path": "src/lib.rs", "Target": "old", "Replacement": "new", "toolSummary": "Update lib"},
            "timestamp": "t2"
        }),
        json!({"type": "tool_call", "id": "", "kind": "read", "title": "", "input": null, "timestamp": "t3"}),
        json!({"type": "tool_call", "kind": "search", "title": "Find", "input": {"q": "foo"}, "timestamp": "t4"}),
        json!({"type": "tool_result", "id": "", "status": "completed", "output": "hit", "timestamp": "t5"}),
        json!({"type": "tool_call", "id": "c1", "kind": "fetch", "title": "Fetch doc", "input": null, "timestamp": "t6"}),
    ];
    for record in &records {
        parser.feed_line(&mut log, &record.to_string());
    }
    assert_eq!(parser.tools.get("").map(String::as_str), Some("search"));
    assert_eq!(parser.drawn.get("").copied(), Some(3));
    assert_eq!(parser.tools.get("c1").map(String::as_str), Some("fetch"));
    assert_eq!(parser.drawn.get("c1").copied(), Some(5));

    let items: Vec<TranscriptItem> = log.into_parts().0.into_iter().map(Arc::unwrap_or_clone).collect();

    let mut expected_c1 = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("shell", "ls -la", None, None),
        Some("t1"),
    );
    expected_c1.tool_use_id = Some("c1".into());

    let mut expected_c2 = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("edit", "src/lib.rs", Some("Update lib".into()), Some(diff_of("old", "new"))),
        Some("t2"),
    );
    expected_c2.tool_use_id = Some("c2".into());

    let expected_empty_id = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("read", "read", None, None),
        Some("t3"),
    );

    let expected_missing_id = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("search", "Find", None, Some("{\n  \"q\": \"foo\"\n}".into())),
        Some("t4"),
    );

    let expected_empty_result = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        ToolDisplay {
            tool_name: Some("search".into()),
            text: "hit".into(),
            detail: Some("hit".into()),
            is_error: false,
            ..ToolDisplay::default()
        },
        Some("t5"),
    );

    let mut expected_c1_reused = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("fetch", "Fetch doc", None, None),
        Some("t6"),
    );
    expected_c1_reused.tool_use_id = Some("c1".into());

    assert_items_eq(
        &items,
        &[
            expected_c1,
            expected_c2,
            expected_empty_id,
            expected_missing_id,
            expected_empty_result,
            expected_c1_reused,
        ],
    );
}

#[test]
fn tool_call_refine_updates_in_place_and_handles_kind_headlines_and_fallbacks() {
    let items = parse_values(&[
        // 0: initially generic "tool" with title only.
        json!({"type": "tool_call", "id": "c1", "kind": "unknown", "title": "Working", "input": null, "timestamp": "t1"}),
        // Refine c1 with concrete kind "edit" and structured input -> updates in place, returns early.
        json!({
            "type": "tool_call",
            "id": "c1",
            "kind": "edit",
            "title": "Edit file",
            "input": {"Path": "a.rs", "Target": "a", "Replacement": "b", "toolSummary": "Edit a.rs"},
            "refine": true,
            "timestamp": "t2"
        }),
        // Refine c1 with generic kind ("tool") and title-only -> preserves tool_name "edit" and structured headline "a.rs".
        json!({"type": "tool_call", "id": "c1", "kind": "other", "title": "Generic title", "input": null, "refine": true, "timestamp": "t3"}),
        // Refine c1 with generic kind ("tool") and new edit input -> uses effective_name "edit", updates headline and diff.
        json!({
            "type": "tool_call",
            "id": "c1",
            "kind": "",
            "title": "Ignored title",
            "input": {"Path": "b.rs", "Target": "x", "Replacement": "y"},
            "refine": true,
            "timestamp": "t4"
        }),
        // 1: tool_result for c1 proves self.tools kept "edit" despite later kind="tool" refines.
        json!({"type": "tool_result", "id": "c1", "status": "completed", "output": "ok", "timestamp": "t5"}),
        // 2: title-only -> refined by title -> refined by toolSummary (structured) -> title-only ignored.
        json!({"type": "tool_call", "id": "c2", "kind": "read", "title": "Step 1", "input": null, "timestamp": "t6"}),
        json!({"type": "tool_call", "id": "c2", "kind": "read", "title": "Step 2", "input": null, "refine": true, "timestamp": "t7"}),
        json!({
            "type": "tool_call",
            "id": "c2",
            "kind": "read",
            "title": "Step 3",
            "input": {"toolSummary": "Read Cargo.toml"},
            "refine": true,
            "timestamp": "t8"
        }),
        json!({"type": "tool_call", "id": "c2", "kind": "read", "title": "Step 4", "input": null, "refine": true, "timestamp": "t9"}),
        // 3: refine=true with unseen id falls through to create a new item.
        json!({"type": "tool_call", "id": "unseen", "kind": "delete", "title": "Remove tmp", "refine": true, "timestamp": "t10"}),
        // 4 & 5: empty id with refine=true still creates a new item even when drawn already has "".
        json!({"type": "tool_call", "id": "", "kind": "move", "title": "First", "timestamp": "t11"}),
        json!({"type": "tool_call", "id": "", "kind": "move", "title": "Second", "refine": true, "timestamp": "t12"}),
    ]);

    let mut exp_c1 = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("edit", "b.rs", Some("Edit a.rs".into()), Some(diff_of("x", "y"))),
        Some("t1"),
    );
    exp_c1.tool_use_id = Some("c1".into());

    let mut exp_c1_res = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        ToolDisplay {
            tool_name: Some("edit".into()),
            text: "ok".into(),
            detail: Some("ok".into()),
            is_error: false,
            ..ToolDisplay::default()
        },
        Some("t5"),
    );
    exp_c1_res.result_of = Some("c1".into());

    let mut exp_c2 = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call(
            "read",
            "Read Cargo.toml",
            None,
            Some("{\n  \"toolSummary\": \"Read Cargo.toml\"\n}".into()),
        ),
        Some("t6"),
    );
    exp_c2.tool_use_id = Some("c2".into());

    let mut exp_unseen = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("delete", "Remove tmp", None, None),
        Some("t10"),
    );
    exp_unseen.tool_use_id = Some("unseen".into());

    let exp_empty_1 = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("move", "First", None, None),
        Some("t11"),
    );
    let exp_empty_2 = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("move", "Second", None, None),
        Some("t12"),
    );

    assert_items_eq(&items, &[exp_c1, exp_c1_res, exp_c2, exp_unseen, exp_empty_1, exp_empty_2]);
}

#[test]
fn tool_call_refine_returns_early_when_drawn_index_is_out_of_bounds() {
    let mut parser = AcpParser::default();
    parser.drawn.insert("ghost".into(), 99);
    let mut log = ItemLog::new();
    let refine = json!({"type": "tool_call", "id": "ghost", "kind": "read", "title": "Should not push", "refine": true, "timestamp": "t1"});
    parser.feed_line(&mut log, &refine.to_string());

    let items: Vec<TranscriptItem> = log.into_parts().0.into_iter().map(Arc::unwrap_or_clone).collect();
    assert_items_eq(&items, &[]);
}

#[test]
fn tool_result_normalizes_newlines_handles_empty_failed_unseen_and_empty_id() {
    let items = parse_values(&[
        json!({"type": "tool_call", "id": "c1", "kind": "execute", "title": "cmd", "timestamp": "t1"}),
        json!({"type": "tool_result", "id": "c1", "status": "completed", "output": "  \r\nfirst line\r\nsecond line  \r\n", "timestamp": "t2"}),
        json!({"type": "tool_result", "id": "c1", "status": "failed", "output": " \r\n\t ", "timestamp": "t3"}),
        json!({"type": "tool_result", "id": "missing", "status": "completed", "output": "orphan", "timestamp": "t4"}),
        json!({"type": "tool_result", "id": "", "status": "completed", "output": "no id", "timestamp": "t5"}),
    ]);

    let mut exp_call = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("shell", "cmd", None, None),
        Some("t1"),
    );
    exp_call.tool_use_id = Some("c1".into());

    let mut exp_ok = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        ToolDisplay {
            tool_name: Some("shell".into()),
            text: "first line".into(),
            detail: Some("first line\nsecond line".into()),
            is_error: false,
            ..ToolDisplay::default()
        },
        Some("t2"),
    );
    exp_ok.result_of = Some("c1".into());

    let mut exp_failed_empty = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        ToolDisplay {
            tool_name: Some("shell".into()),
            text: "no output".into(),
            detail: None,
            is_error: true,
            ..ToolDisplay::default()
        },
        Some("t3"),
    );
    exp_failed_empty.result_of = Some("c1".into());

    let mut exp_unseen = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        ToolDisplay {
            tool_name: None,
            text: "orphan".into(),
            detail: Some("orphan".into()),
            is_error: false,
            ..ToolDisplay::default()
        },
        Some("t4"),
    );
    exp_unseen.result_of = Some("missing".into());

    let exp_empty_id = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        ToolDisplay {
            tool_name: None,
            text: "no id".into(),
            detail: Some("no id".into()),
            is_error: false,
            ..ToolDisplay::default()
        },
        Some("t5"),
    );

    assert_items_eq(&items, &[exp_call, exp_ok, exp_failed_empty, exp_unseen, exp_empty_id]);
}

#[test]
fn turn_end_maps_known_stop_reasons_and_closes_run_on_unknown() {
    let items = parse_values(&[
        json!({"type": "turn_end", "stopReason": "cancelled", "timestamp": "t1"}),
        json!({"type": "turn_end", "stopReason": "max_tokens", "timestamp": "t2"}),
        json!({"type": "turn_end", "stopReason": "max_turn_requests", "timestamp": "t3"}),
        json!({"type": "turn_end", "stopReason": "refusal", "timestamp": "t4"}),
        json!({"type": "delta", "kind": "text", "text": "before", "timestamp": "t5"}),
        json!({"type": "turn_end", "stopReason": "end_turn", "timestamp": "t6"}),
        json!({"type": "delta", "kind": "text", "text": "after", "timestamp": "t7"}),
        json!({"type": "turn_end", "stopReason": "unexpected_reason", "timestamp": "t8"}),
        json!({"type": "delta", "kind": "text", "text": "final", "timestamp": "t9"}),
    ]);

    assert_items_eq(
        &items,
        &[
            make_item(Role::System, ItemKind::Text, "Interrupted", Some("t1")),
            make_item(Role::System, ItemKind::Text, "Stopped: the model's output limit was reached", Some("t2")),
            make_item(Role::System, ItemKind::Text, "Stopped: too many model requests in one turn", Some("t3")),
            make_item(Role::System, ItemKind::Text, "The agent refused to continue", Some("t4")),
            make_item(Role::Assistant, ItemKind::Text, "before", Some("t5")),
            make_item(Role::Assistant, ItemKind::Text, "after", Some("t7")),
            make_item(Role::Assistant, ItemKind::Text, "final", Some("t9")),
        ],
    );
}

#[test]
fn error_notice_turbo_mcp_notice_compact_and_user_events() {
    let items = parse_values(&[
        json!({"type": "error", "message": "boom", "timestamp": "t1"}),
        json!({"type": "notice", "message": "heads up", "timestamp": "t2"}),
        json!({"type": "delta", "kind": "text", "text": "open", "timestamp": "t3"}),
        json!({"type": "notice", "message": "", "timestamp": "t4"}),
        json!({"type": "delta", "kind": "text", "text": "next", "timestamp": "t5"}),
        json!({"type": "turbo", "on": true, "flag": "--yolo", "mode": "auto", "timestamp": "t6"}),
        json!({"type": "turbo", "on": true, "flag": "--yolo", "mode": "", "timestamp": "t7"}),
        json!({"type": "turbo", "on": false, "flag": "--yolo", "timestamp": "t8"}),
        json!({"type": "turbo", "on": false, "flag": "--yolo", "mode": "auto", "timestamp": "t9"}),
        json!({"type": "mcp_notice", "reason": "agent_refused", "servers": ["alpha"], "timestamp": "t10"}),
        json!({"type": "mcp_notice", "reason": "agent_refused", "servers": [], "timestamp": "t11"}),
        json!({"type": "compact", "timestamp": "t12"}),
        json!({"type": "user", "text": "plain", "images": [], "files": [], "timestamp": "t13"}),
        json!({
            "type": "user",
            "text": "attached",
            "images": ["/img/a.png"],
            "files": ["/docs/spec.md"],
            "timestamp": "t14"
        }),
    ]);

    let mut exp_error = make_item(Role::System, ItemKind::Text, "boom", Some("t1"));
    exp_error.is_error = true;

    let mut exp_turbo_on_mode = make_item(
        Role::System,
        ItemKind::Text,
        "Turbo on: this session's agent runs with --yolo + mode auto",
        Some("t6"),
    );
    exp_turbo_on_mode.turbo = Some(TurboChange {
        on: true,
        flag: "--yolo".into(),
        mode: Some("auto".into()),
    });

    let mut exp_turbo_on_plain = make_item(
        Role::System,
        ItemKind::Text,
        "Turbo on: this session's agent runs with --yolo",
        Some("t7"),
    );
    exp_turbo_on_plain.turbo = Some(TurboChange {
        on: true,
        flag: "--yolo".into(),
        mode: None,
    });

    let mut exp_turbo_off = make_item(
        Role::System,
        ItemKind::Text,
        "Turbo off: this session's agent runs without --yolo",
        Some("t8"),
    );
    exp_turbo_off.turbo = Some(TurboChange {
        on: false,
        flag: "--yolo".into(),
        mode: None,
    });

    let mut exp_turbo_off_with_mode = make_item(
        Role::System,
        ItemKind::Text,
        "Turbo off: this session's agent runs without --yolo",
        Some("t9"),
    );
    exp_turbo_off_with_mode.turbo = Some(TurboChange {
        on: false,
        flag: "--yolo".into(),
        mode: Some("auto".into()),
    });

    let mut exp_mcp = make_item(
        Role::System,
        ItemKind::Text,
        "The agent could not start with the extra MCP server alpha, so this session runs without it. Check it in Settings.",
        Some("t10"),
    );
    exp_mcp.mcp_notice = Some(McpNotice {
        reason: McpNoticeReason::AgentRefused,
        servers: vec!["alpha".into()],
    });

    let mut exp_user_attached = make_item(Role::User, ItemKind::Text, "attached", Some("t14"));
    exp_user_attached.images = Some(vec!["/img/a.png".into()]);
    exp_user_attached.files = Some(vec![FileRef {
        name: "spec.md".into(),
        path: "/docs/spec.md".into(),
    }]);

    assert_items_eq(
        &items,
        &[
            exp_error,
            make_item(Role::System, ItemKind::Text, "heads up", Some("t2")),
            make_item(Role::Assistant, ItemKind::Text, "open", Some("t3")),
            make_item(Role::Assistant, ItemKind::Text, "next", Some("t5")),
            exp_turbo_on_mode,
            exp_turbo_on_plain,
            exp_turbo_off,
            exp_turbo_off_with_mode,
            exp_mcp,
            make_item(Role::System, ItemKind::Compact, "Context compacted", Some("t12")),
            make_item(Role::User, ItemKind::Text, "plain", Some("t13")),
            exp_user_attached,
        ],
    );
}

#[test]
fn resume_across_every_line_boundary_matches_single_pass_parse() {
    let lines: Vec<String> = [
        json!({"type": "session", "id": "s1", "timestamp": "t0"}),
        json!({"type": "user", "text": "hello", "timestamp": "t1"}),
        json!({"type": "delta", "kind": "thinking", "text": "let me ", "timestamp": "t2"}),
        json!({"type": "usage", "used": 10, "size": 100, "timestamp": "t3"}),
        json!({"type": "delta", "kind": "thinking", "text": "check", "timestamp": "t4"}),
        json!({"type": "delta", "kind": "text", "text": "Hel", "timestamp": "t5"}),
        json!({"type": "config", "model": "m1", "timestamp": "t6"}),
        json!({"type": "delta", "kind": "text", "text": "lo", "timestamp": "t7"}),
        json!({"type": "assistant", "text": "Hello!", "timestamp": "t8"}),
        json!({"type": "delta", "kind": "text", "text": "Running tool", "timestamp": "t9"}),
        json!({"type": "tool_call", "id": "c1", "kind": "read", "title": "Read", "timestamp": "t10"}),
        json!({"type": "tool_call", "id": "c1", "kind": "read", "title": "Read file", "input": {"toolSummary": "Read a.rs"}, "refine": true, "timestamp": "t11"}),
        json!({"type": "tool_result", "id": "c1", "status": "completed", "output": "fn a() {}", "timestamp": "t12"}),
        json!({"type": "delta", "kind": "text", "text": "tail part 1 ", "timestamp": "t13"}),
        json!({"type": "delta", "kind": "text", "text": "tail part 2", "timestamp": "t14"}),
    ]
    .into_iter()
    .map(|value| value.to_string())
    .collect();

    let whole = parse_lines(lines.iter().map(String::as_str));

    for split in 1..=lines.len() {
        let mut parser = AcpParser::default();
        let mut first_log = ItemLog::new();
        for line in &lines[..split] {
            parser.feed_line(&mut first_log, line);
        }
        parser.materialize_open_run(&mut first_log);
        let (first_items, _) = first_log.into_parts();

        let prefix_whole = parse_lines(lines[..split].iter().map(String::as_str));
        let prefix_resumed: Vec<TranscriptItem> = first_items.iter().map(|item| (**item).clone()).collect();
        assert_items_eq(&prefix_resumed, &prefix_whole);

        let mut resumed_log = ItemLog::resume(first_items);
        parser.prepare_resume(&mut resumed_log);
        for line in &lines[split..] {
            parser.feed_line(&mut resumed_log, line);
        }
        parser.materialize_open_run(&mut resumed_log);
        let resumed_items: Vec<TranscriptItem> = resumed_log.into_parts().0.into_iter().map(Arc::unwrap_or_clone).collect();
        assert_items_eq(&resumed_items, &whole);
    }
}

#[test]
fn every_drawn_event_closes_the_open_run_first() {
    let mut exp_tool_call = make_tool_item(
        Role::Assistant,
        ItemKind::ToolUse,
        ToolDisplay::call("read", "Read", None, None),
        Some("t2"),
    );
    exp_tool_call.tool_use_id = Some("c1".into());

    let mut exp_tool_result = make_tool_item(
        Role::User,
        ItemKind::ToolResult,
        ToolDisplay {
            tool_name: None,
            text: "ok".into(),
            detail: Some("ok".into()),
            is_error: false,
            ..ToolDisplay::default()
        },
        Some("t2"),
    );
    exp_tool_result.result_of = Some("c1".into());

    let mut exp_error = make_item(Role::System, ItemKind::Text, "boom", Some("t2"));
    exp_error.is_error = true;

    let mut exp_turbo = make_item(
        Role::System,
        ItemKind::Text,
        "Turbo off: this session's agent runs without --yolo",
        Some("t2"),
    );
    exp_turbo.turbo = Some(TurboChange {
        on: false,
        flag: "--yolo".into(),
        mode: None,
    });

    let mut exp_mcp = make_item(
        Role::System,
        ItemKind::Text,
        "The agent could not start with the extra MCP server alpha, so this session runs without it. Check it in Settings.",
        Some("t2"),
    );
    exp_mcp.mcp_notice = Some(McpNotice {
        reason: McpNoticeReason::AgentRefused,
        servers: vec!["alpha".into()],
    });

    let cases = [
        (
            json!({"type": "user", "text": "hi", "timestamp": "t2"}),
            make_item(Role::User, ItemKind::Text, "hi", Some("t2")),
        ),
        (
            json!({"type": "tool_call", "id": "c1", "kind": "read", "title": "Read", "timestamp": "t2"}),
            exp_tool_call,
        ),
        (
            json!({"type": "tool_result", "id": "c1", "status": "completed", "output": "ok", "timestamp": "t2"}),
            exp_tool_result,
        ),
        (
            json!({"type": "compact", "timestamp": "t2"}),
            make_item(Role::System, ItemKind::Compact, "Context compacted", Some("t2")),
        ),
        (
            json!({"type": "turn_end", "stopReason": "cancelled", "timestamp": "t2"}),
            make_item(Role::System, ItemKind::Text, "Interrupted", Some("t2")),
        ),
        (json!({"type": "error", "message": "boom", "timestamp": "t2"}), exp_error),
        (
            json!({"type": "notice", "message": "fyi", "timestamp": "t2"}),
            make_item(Role::System, ItemKind::Text, "fyi", Some("t2")),
        ),
        (json!({"type": "turbo", "on": false, "flag": "--yolo", "timestamp": "t2"}), exp_turbo),
        (
            json!({"type": "mcp_notice", "reason": "agent_refused", "servers": ["alpha"], "timestamp": "t2"}),
            exp_mcp,
        ),
    ];

    for (event, expected_middle) in cases {
        let items = parse_values(&[
            json!({"type": "delta", "kind": "text", "text": "before", "timestamp": "t1"}),
            event,
            json!({"type": "delta", "kind": "text", "text": "after", "timestamp": "t3"}),
        ]);
        assert_items_eq(
            &items,
            &[
                make_item(Role::Assistant, ItemKind::Text, "before", Some("t1")),
                expected_middle,
                make_item(Role::Assistant, ItemKind::Text, "after", Some("t3")),
            ],
        );
    }
}
