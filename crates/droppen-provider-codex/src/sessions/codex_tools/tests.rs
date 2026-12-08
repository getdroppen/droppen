use super::*;
use droppen_instance::paths::Paths;
use serde_json::json;

/// One rollout line: `{"timestamp", "type", "payload"}`.
fn line(kind: &str, payload: Value) -> String {
    json!({"timestamp": "2026-10-04T14:55:07.760Z", "type": kind, "payload": payload}).to_string()
}

/// A code-mode cell, as `custom_tool_call` `exec` writes it.
fn cell(call_id: &str, source: &str) -> String {
    line(
        "response_item",
        json!({"type": "custom_tool_call", "status": "completed", "call_id": call_id, "name": "exec", "input": source}),
    )
}

/// The cell's output: the header part, then whatever it printed.
fn cell_output(call_id: &str, header: &str, printed: &[&str]) -> String {
    let mut parts = vec![json!({"type": "input_text", "text": header})];
    parts.extend(printed.iter().map(|text| json!({"type": "input_text", "text": text})));
    line(
        "response_item",
        json!({"type": "custom_tool_call_output", "call_id": call_id, "output": parts}),
    )
}

/// An `item_completed` event carrying `item`.
fn completed(item: Value) -> String {
    completed_from(item, 1_791_125_707_887)
}

/// An `item_completed` for a call that started at `started_ms`. Every
/// fixture line is stamped `14:55:07.760`, so anything earlier than that
/// started before the cell around it.
fn completed_from(item: Value, started_ms: u64) -> String {
    line(
        "event_msg",
        json!({"type": "item_completed", "thread_id": "t", "turn_id": "u", "item": item,
               "started_at_ms": started_ms, "completed_at_ms": 1_791_125_708_387u64}),
    )
}

fn command(id: &str, script: &str, exit: i64, output: &str, parsed: Value) -> Value {
    json!({
        "type": "CommandExecution", "id": id, "process_id": "98684",
        "command": ["/bin/zsh", "-lc", script],
        "cwd": "file:///Users/me/proj%20%E5%B7%A5%E5%85%B7",
        "parsed_cmd": parsed, "source": "unified_exec_startup",
        "status": if exit == 0 { "completed" } else { "failed" },
        "stdout": output, "stderr": "", "aggregated_output": output,
        "exit_code": exit, "duration": {"secs": 0, "nanos": 412_000_000}, "formatted_output": output,
    })
}

async fn parse_in(home: &Path, lines: &[String]) -> Vec<TranscriptItem> {
    let path = home.join("rollout-2026-10-04T23-54-59-11111111-2222-3333-4444-555555555555.jsonl");
    let mut body = vec![line("session_meta", json!({"id": "x", "cwd": "/Users/me/proj"}))];
    body.extend(lines.iter().cloned());
    std::fs::write(&path, body.join("\n") + "\n").expect("rollout");
    crate::sessions::codex::parse_codex_transcript(&Paths::new(home.to_path_buf()), &path)
        .await
        .expect("parse")
}

async fn parse(lines: &[String]) -> Vec<TranscriptItem> {
    let home = tempfile::tempdir().expect("tempdir");
    parse_in(home.path(), lines).await
}

fn shape(items: &[TranscriptItem]) -> Vec<(ItemKind, Option<&str>, &str)> {
    items
        .iter()
        .map(|item| (item.kind, item.tool_name.0.as_deref(), item.text.as_str()))
        .collect()
}

// ── code mode ─────────────────────────────────────────────────────────

/// The shape of nearly every codex tool call on this machine: one cell, two
/// commands, each recorded as its own `CommandExecution`. The cell's row
/// said `exec`; what ran was `pwd` and a file read.
#[tokio::test]
async fn a_cell_reads_as_the_commands_it_ran() {
    let items = parse(&[
        cell("call_A", "const r = await Promise.allSettled([\n  tools.exec_command({cmd:\"pwd\"}),\n  tools.exec_command({cmd:\"cat SKILL.md\"}),\n]);\nr.forEach((r,i)=>text({i,...r}));"),
        completed(command("exec-1", "pwd", 0, "/Users/me/proj\n", json!([{"type": "unknown", "cmd": "pwd"}]))),
        completed(command(
            "exec-2",
            "cat SKILL.md",
            0,
            "---\nname: skill\n",
            json!([{"type": "read", "cmd": "cat SKILL.md", "name": "SKILL.md", "path": "SKILL.md"}]),
        )),
        cell_output(
            "call_A",
            "Script completed\nWall time 0.1 seconds\nOutput:\n",
            &[r#"{"i":0,"status":"fulfilled","value":{"chunk_id":"172c74","wall_time_seconds":0.000006,"exit_code":0,"original_token_count":8,"output":"/Users/me/proj\n"}}"#],
        ),
    ])
    .await;

    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("shell"), "pwd"),
            (ItemKind::ToolResult, Some("shell"), "/Users/me/proj"),
            (ItemKind::ToolUse, Some("shell"), "Read SKILL.md"),
            (ItemKind::ToolResult, Some("shell"), "---"),
        ],
        "the cell's own row leaves once its calls have said everything"
    );
    assert_eq!(items[0].tool_use_id.as_deref(), Some("exec-1"));
    assert_eq!(items[1].result_of.as_deref(), Some("exec-1"), "each result answers its own call");
    assert_eq!(items[0].meta.0.as_deref(), Some("/Users/me/proj 工具"), "the cwd URL is decoded");
    assert_eq!(items[2].detail.0.as_deref(), Some("cat SKILL.md"), "the command itself is in the fold");
    assert_eq!(items[1].meta.0.as_deref(), Some("exit 0 · 0.4s"));
    assert_eq!(
        items[0].timestamp.0.as_deref(),
        Some("2026-10-04T14:55:07.887Z"),
        "when the command started"
    );
    assert_eq!(items[1].timestamp.0.as_deref(), Some("2026-10-04T14:55:08.387Z"), "and when it finished");
    assert!(!items[0].text.starts_with("$ "), "a `$ ` row would be drawn as just the tool name");
}

#[tokio::test]
async fn a_failed_command_carries_its_exit_code() {
    let items = parse(&[
        cell("call_A", "text(await tools.exec_command({cmd:\"git show HEAD:nope\"}))"),
        completed(command(
            "exec-1",
            "git show HEAD:nope",
            128,
            "fatal: path 'nope' does not exist in 'HEAD'\n",
            json!([{"type": "unknown", "cmd": "git show HEAD:nope"}]),
        )),
        cell_output(
            "call_A",
            "Script completed\nWall time 0.0 seconds\nOutput:\n",
            &[r#"{"chunk_id":"a","wall_time_seconds":0.01,"exit_code":128,"original_token_count":9,"output":"fatal: path 'nope' does not exist in 'HEAD'\n"}"#],
        ),
    ])
    .await;
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].meta.0.as_deref(), Some("exit 128 · 0.4s"));
    assert!(items[1].is_error);
}

/// While a cell runs its row is the newest item — the step in flight — and
/// what it has finished so far lands above it.
#[tokio::test]
async fn a_running_cell_stays_below_what_it_has_done_so_far() {
    let items = parse(&[
        cell(
            "call_A",
            "tools.exec_command({cmd:\"cargo build\"});\ntools.exec_command({cmd:\"cargo test\"});",
        ),
        completed(command(
            "exec-1",
            "cargo build",
            0,
            "Finished\n",
            json!([{"type": "unknown", "cmd": "cargo build"}]),
        )),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("shell"), "cargo build"),
            (ItemKind::ToolResult, Some("shell"), "Finished"),
            (ItemKind::ToolUse, Some("js"), "exec_command ×2"),
        ]
    );
    assert_eq!(items[2].tool_use_id.as_deref(), Some("call_A"));
    assert!(
        items[2].detail.0.as_deref().is_some_and(|source| source.contains("cargo test")),
        "the source is the fold"
    );
}

/// A cell cut off by an interrupted turn never gets its output. What
/// finishes after the user has spoken again lands at the end, not tucked in
/// above a row from several minutes ago.
#[tokio::test]
async fn an_abandoned_cell_does_not_pull_later_rows_above_it() {
    let items = parse(&[
        cell("call_A", "tools.exec_command({cmd:\"sleep 600\"});"),
        line("event_msg", json!({"type": "turn_aborted", "reason": "interrupted"})),
        line(
            "response_item",
            json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "stop"}]}),
        ),
        completed(command("exec-1", "sleep 600", 130, "", json!([{"type": "unknown", "cmd": "sleep 600"}]))),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("shell"), "sleep 600"),
            (ItemKind::Text, None, "stop"),
            (ItemKind::ToolUse, Some("shell"), "sleep 600"),
            (ItemKind::ToolResult, Some("shell"), "no output"),
        ]
    );
}

/// Plain JavaScript has no inner item to stand for it, so the cell is the row.
#[tokio::test]
async fn a_cell_that_called_nothing_is_its_own_row() {
    let items = parse(&[
        cell("call_A", "// split the bill\nconst names = [\"a\", \"b\"];\ntext({total: 4});"),
        cell_output("call_A", "Script completed\nWall time 0.0 seconds\nOutput:\n", &[r#"{"total":4}"#]),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("js"), "const names = [\"a\", \"b\"];"),
            (ItemKind::ToolResult, Some("js"), "{\"total\":4}"),
        ]
    );
    assert_eq!(items[1].result_of.as_deref(), Some("call_A"));
}

#[tokio::test]
async fn a_cell_that_failed_keeps_its_row_after_its_calls() {
    let items = parse(&[
        cell("call_A", "await tools.exec_command({cmd:\"ls\"});\nthrow new Error(\"boom\");"),
        completed(command(
            "exec-1",
            "ls",
            0,
            "a.txt\n",
            json!([{"type": "list_files", "cmd": "ls", "path": null}]),
        )),
        cell_output("call_A", "Script failed\nWall time 0.2 seconds\nOutput:\n", &["Error: boom"]),
    ])
    .await;
    assert_eq!(items.len(), 4);
    assert_eq!(items[0].text, "List files");
    assert_eq!((items[2].tool_name.0.as_deref(), items[3].text.as_str()), (Some("shell"), "Error: boom"));
    assert!(items[3].is_error, "the failure is the one thing only the cell knows");
    assert_eq!(items[3].meta.0.as_deref(), Some("0.2s"));
}

/// A command that outlives its cell answers with a session id; its
/// `CommandExecution` arrives later, outside any cell, and is its own row.
#[tokio::test]
async fn a_yielded_command_finishes_as_a_row_of_its_own() {
    let items = parse(&[
        cell(
            "call_A",
            "text(await tools.exec_command({cmd:\"python build.py\",workdir:\"/w\",yield_time_ms:1000}))",
        ),
        cell_output(
            "call_A",
            "Script completed\nWall time 1.4 seconds\nOutput:\n",
            &[r#"{"chunk_id":"6da718","wall_time_seconds":1.0,"session_id":26552,"original_token_count":0,"output":""}"#],
        ),
        completed(command(
            "exec-9",
            "python build.py",
            0,
            "Pages rendered\n",
            json!([{"type": "unknown", "cmd": "python build.py"}]),
        )),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("shell"), "python build.py"),
            (ItemKind::ToolResult, Some("shell"), "Command running in background (session 26552)"),
            (ItemKind::ToolUse, Some("shell"), "python build.py"),
            (ItemKind::ToolResult, Some("shell"), "Pages rendered"),
        ]
    );
    assert_eq!(items[0].tool_use_id.as_deref(), Some("call_A#26552"));
    assert!(!items[1].is_error, "running is not failing");
    assert_eq!(items[0].meta.0.as_deref(), Some("/w"));
    assert_eq!(
        items[1].meta.0.as_deref(),
        Some("running · session 26552 · 1.0s"),
        "the command's own wall time, not the cell's"
    );
}

/// A fan-out where one command finished and one yielded: the cell's row is
/// not needed, but the yielded command is, with what it printed so far.
#[tokio::test]
async fn a_command_left_running_beside_a_finished_one_keeps_a_row() {
    let items = parse(&[
        cell(
            "call_A",
            "const r = await Promise.allSettled([\n  tools.exec_command({cmd:\"sed -n 1p a\"}),\n  tools.exec_command({cmd:\"uv run long.py\",workdir:\"/w\",yield_time_ms:1000}),\n]);\nr.forEach((r,i)=>text({i,...r}));",
        ),
        completed(command("exec-1", "sed -n 1p a", 0, "x\n", json!([{"type": "unknown", "cmd": "sed -n 1p a"}]))),
        cell_output(
            "call_A",
            "Script completed\nWall time 1.2 seconds\nOutput:\n",
            &[
                r#"{"i":0,"status":"fulfilled","value":{"chunk_id":"1","wall_time_seconds":0.0,"exit_code":0,"original_token_count":1,"output":"x\n"}}"#,
                r#"{"i":1,"status":"fulfilled","value":{"chunk_id":"2","wall_time_seconds":1.0,"session_id":87142,"original_token_count":1,"output":"Downloading torch\n"}}"#,
            ],
        ),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("shell"), "sed -n 1p a"),
            (ItemKind::ToolResult, Some("shell"), "x"),
            (ItemKind::ToolUse, Some("shell"), "uv run long.py"),
            (ItemKind::ToolResult, Some("shell"), "Command running in background (session 87142)"),
        ]
    );
    assert_eq!(items[2].meta.0.as_deref(), Some("/w"));
    assert_eq!(
        items[3].detail.0.as_deref(),
        Some("Downloading torch"),
        "what it printed before it yielded"
    );
    assert_eq!(items[3].meta.0.as_deref(), Some("running · session 87142 · 1.0s"));
    assert_eq!(items[3].result_of, items[2].tool_use_id);
}

/// When which command yielded cannot be told — a command in a variable, a
/// poll of an earlier one — the cell's row stays and says it is running.
#[tokio::test]
async fn a_yield_that_cannot_be_named_keeps_the_cells_row() {
    let items = parse(&[
        cell(
            "call_A",
            "await tools.exec_command({cmd:\"ls\"});\nfor (const cmd of todo) text(await tools.exec_command({cmd, yield_time_ms:1000}));",
        ),
        completed(command("exec-1", "ls", 0, "a\n", json!([{"type": "unknown", "cmd": "ls"}]))),
        cell_output(
            "call_A",
            "Script completed\nWall time 1.2 seconds\nOutput:\n",
            &[r#"{"chunk_id":"2","wall_time_seconds":1.0,"session_id":87142,"original_token_count":1,"output":"building\n"}"#],
        ),
    ])
    .await;
    assert_eq!(shape(&items)[2], (ItemKind::ToolUse, Some("js"), "exec_command ×2"));
    assert_eq!(items[3].text, "Command running in background (session 87142)");
    assert_eq!(items[3].detail.0.as_deref(), Some("building"));
}

/// A command an earlier cell left running finishes while a poll cell is
/// open. It started before the poll did, so it is not the poll's own call,
/// and the poll — the only record of what it saw — keeps its row.
#[tokio::test]
async fn an_earlier_call_finishing_inside_a_cell_is_not_that_cells() {
    let items = parse(&[
        cell(
            "call_B",
            "const plan = [{step:\"build\",status:\"in_progress\"}];\ntools.update_plan({plan});",
        ),
        completed_from(
            command(
                "exec-9",
                "python old.py",
                0,
                "done\n",
                json!([{"type": "unknown", "cmd": "python old.py"}]),
            ),
            1_791_125_600_000,
        ),
        cell_output("call_B", "Script completed\nWall time 0.0 seconds\nOutput:\n", &[]),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("shell"), "python old.py"),
            (ItemKind::ToolResult, Some("shell"), "done"),
            (ItemKind::ToolUse, Some("update_plan"), "0/1 · build"),
            (ItemKind::ToolResult, Some("update_plan"), "no output"),
        ],
        "the finish lands above the open cell, which stays and keeps its answer"
    );
}

/// A direct command that yielded, whose own item arrives after its answer:
/// that item is the command finishing, and gets a row — under an id of its
/// own, never a second call under the first one's.
#[tokio::test]
async fn a_direct_command_finishing_after_its_answer_is_one_more_row() {
    let items = parse(&[
        function_call("call_X", "exec_command", json!({"cmd": "sleep 30"})),
        function_output(
            "call_X",
            json!("Chunk ID: ab\nWall time: 10.0 seconds\nProcess running with session ID 5\nOriginal token count: 0\nOutput:\n"),
        ),
        completed(command("call_X", "sleep 30", 0, "", json!([{"type": "unknown", "cmd": "sleep 30"}]))),
        completed(command("call_X", "sleep 30", 0, "", json!([{"type": "unknown", "cmd": "sleep 30"}]))),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("shell"), "sleep 30"),
            (ItemKind::ToolResult, Some("shell"), "Command running in background (session 5)"),
            (ItemKind::ToolUse, Some("shell"), "sleep 30"),
            (ItemKind::ToolResult, Some("shell"), "no output"),
        ],
        "and a repeat of the finish is not a third"
    );
    let calls: Vec<_> = items.iter().filter_map(|item| item.tool_use_id.as_deref()).collect();
    assert_eq!(calls, vec!["call_X", "call_X#finished"]);
    assert_eq!(items[3].meta.0.as_deref(), Some("exit 0 · 0.4s"));
}

/// The same item after an answer that said the call had finished is an
/// echo that lost the race, and adds nothing.
#[tokio::test]
async fn an_echo_after_its_answer_is_not_a_second_row() {
    let items = parse(&[
        function_call("call_X", "exec_command", json!({"cmd": "pwd"})),
        function_output(
            "call_X",
            json!("Chunk ID: ab\nWall time: 0.0 seconds\nProcess exited with code 0\nOutput:\n/w\n"),
        ),
        completed(command("call_X", "pwd", 0, "/w\n", json!([{"type": "unknown", "cmd": "pwd"}]))),
    ])
    .await;
    assert_eq!(items.len(), 2);
}

/// One `FileChange` touching two files is two rows, each the Claude tool
/// that would have made the same change, and the update carries codex's
/// own hunks — real line numbers — as its `structuredPatch`.
#[tokio::test]
async fn a_file_change_is_a_diff_per_file() {
    let items = parse(&[
        cell("call_A", "text(await tools.apply_patch(\"*** Begin Patch\\n...\"))"),
        completed(json!({
            "type": "FileChange", "id": "exec-7",
            "changes": {
                "/w/build.py": {"type": "update", "move_path": null,
                    "unified_diff": "@@ -19,3 +19,3 @@\n sec.header = 1\n-FONT = 'Songti SC'\n+FONT = 'Noto Sans CJK SC'\n \n@@ -40,2 +40,3 @@\n a\n+b\n c\n"},
                "/w/fonts.conf": {"type": "add", "content": "<fontconfig/>\n"},
            },
            "status": "completed",
            "stdout": "Success. Updated the following files:\nA /w/fonts.conf\nM /w/build.py\n", "stderr": "",
        })),
        cell_output("call_A", "Script completed\nWall time 0.0 seconds\nOutput:\n", &["{}"]),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("MultiEdit"), "/w/build.py"),
            (ItemKind::ToolResult, Some("MultiEdit"), "updated build.py"),
            (ItemKind::ToolUse, Some("Write"), "/w/fonts.conf"),
            (ItemKind::ToolResult, Some("Write"), "created fonts.conf"),
        ]
    );
    let hunks = items[1].structured_patch.as_ref().expect("hunks");
    assert_eq!((hunks[0].old_start, hunks[0].new_start, hunks[0].lines.len()), (19, 19, 4));
    assert_eq!(hunks[1].lines, vec![" a", "+b", " c"]);
    let detail: Value = serde_json::from_str(items[0].detail.0.as_deref().expect("detail")).expect("MultiEdit's own JSON");
    assert_eq!(detail["edits"][0]["old_string"], "sec.header = 1\nFONT = 'Songti SC'\n");
    assert_eq!(detail["edits"][0]["new_string"], "sec.header = 1\nFONT = 'Noto Sans CJK SC'\n");
    assert_eq!(items[2].detail.0.as_deref(), Some("<fontconfig/>\n"), "a new file's content is its diff");
    assert_eq!(items[2].tool_use_id.as_deref(), Some("exec-7#2"), "each file is its own pair");
    assert_eq!(items[3].result_of.as_deref(), Some("exec-7#2"));
}

/// A two-hunk update's `MultiEdit` input, byte for byte: the detail is
/// Claude's tool input pretty-printed, and the item holding it is hashed
/// into the transcript's fingerprint chain, so a client resuming against a
/// fingerprint loses its place if a single byte of it moves.
#[tokio::test]
async fn a_two_hunk_update_is_pretty_printed_multiedit_input_under_a_fixed_fingerprint() {
    let items = parse(&[
        cell("call_A", "text(await tools.apply_patch(\"*** Begin Patch\\n...\"))"),
        completed(json!({
            "type": "FileChange", "id": "exec-7",
            "changes": {
                "/w/build.py": {"type": "update", "move_path": null,
                    "unified_diff": "@@ -19,3 +19,3 @@\n sec.header = 1\n-FONT = 'Songti SC'\n+FONT = 'Noto Sans CJK SC'\n \n@@ -40,2 +40,3 @@\n a\n+b\n c\n"},
            },
            "status": "completed",
            "stdout": "Success. Updated the following files:\nM /w/build.py\n", "stderr": "",
        })),
        cell_output("call_A", "Script completed\nWall time 0.0 seconds\nOutput:\n", &["{}"]),
    ])
    .await;
    assert_eq!(items[0].tool_name.0.as_deref(), Some("MultiEdit"));
    assert_eq!(
        items[0].detail.0.as_deref(),
        Some(
            r#"{
  "file_path": "/w/build.py",
  "edits": [
    {
      "old_string": "sec.header = 1\nFONT = 'Songti SC'\n",
      "new_string": "sec.header = 1\nFONT = 'Noto Sans CJK SC'\n"
    },
    {
      "old_string": "a\nc",
      "new_string": "a\nb\nc"
    }
  ]
}"#
        )
    );
    let chain = droppen_sessions::loader::fingerprint_chain(Path::new("/w/rollout.jsonl"), &items[..1]);
    assert_eq!(droppen_base::text::hex(&chain[1]), "161043a632f7e9c56bcfddda746ffaf3");
}

#[tokio::test]
async fn an_mcp_call_is_named_by_server_and_tool() {
    let items = parse(&[
        cell("call_A", "text(await tools.mcp__banana_memory__recall({query:\"rollout format\"}))"),
        completed(json!({
            "type": "McpToolCall", "id": "exec-3", "server": "banana-memory", "tool": "recall",
            "arguments": {"query": "rollout format", "projectName": "remote-hand"}, "readOnlyHint": true,
            "status": "completed", "result": {"content": [{"type": "text", "text": "{\"memories\":[]}"}], "isError": false},
            "duration": {"secs": 0, "nanos": 599_387_000},
        })),
        completed(json!({
            "type": "McpToolCall", "id": "exec-4", "server": "node_repl", "tool": "js",
            "arguments": {"title": "Inspect the page", "code": "await page.title()"},
            "status": "failed", "error": {"message": "timeoutReached"}, "duration": {"secs": 30, "nanos": 0},
        })),
        cell_output("call_A", "Script completed\nWall time 0.6 seconds\nOutput:\n", &["{\"memories\":[]}"]),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("banana-memory:recall"), "rollout format"),
            (ItemKind::ToolResult, Some("banana-memory:recall"), "{\"memories\":[]}"),
            (ItemKind::ToolUse, Some("node_repl:js"), "Inspect the page"),
            (ItemKind::ToolResult, Some("node_repl:js"), "timeoutReached"),
        ]
    );
    assert_eq!(items[1].meta.0.as_deref(), Some("0.6s"));
    assert_eq!(
        items[2].detail.0.as_deref(),
        Some("await page.title()"),
        "a program reads as one, not as escaped JSON"
    );
    assert!(items[3].is_error);
}

#[tokio::test]
async fn web_searches_and_page_opens_read_like_claudes() {
    let items = parse(&[
        cell("call_A", "text(await tools.web__run({search_query:[{q:\"CNY JPY rate\"}]}))"),
        completed(json!({
            "type": "Extension", "kind": "web.search", "id": "exec-5", "query": "CNY JPY rate",
            "action": {"type": "search", "query": null, "queries": ["CNY JPY rate", "yuan yen"]},
            "results": [
                {"type": "text_result", "domain": "wise.com", "ref_id": "turn0search0", "snippet": "…", "title": "CNY to JPY", "url": "https://wise.com/cny-jpy"},
                {"type": "text_result", "domain": "xe.com", "ref_id": "turn0search1", "snippet": "…", "title": "1 CNY to JPY", "url": "https://xe.com/cny"},
            ],
        })),
        completed(json!({
            "type": "WebSearch", "id": "exec-6", "query": "https://github.com/o/r/releases",
            "action": {"type": "open_page", "url": "https://github.com/o/r/releases"},
            "results": [{"type": "text_result", "ref_id": "turn0view0", "snippet": "v0.2.90", "title": "Releases"}],
        })),
        cell_output("call_A", "Script completed\nWall time 2.3 seconds\nOutput:\n", &["CNY to JPY (https://wise.com/cny-jpy)"]),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("WebSearch"), "CNY JPY rate · yuan yen"),
            (ItemKind::ToolResult, Some("WebSearch"), "2 results"),
            (ItemKind::ToolUse, Some("WebFetch"), "https://github.com/o/r/releases"),
            (ItemKind::ToolResult, Some("WebFetch"), "Releases"),
        ]
    );
    assert_eq!(
        items[1].detail.0.as_deref(),
        Some("CNY to JPY — https://wise.com/cny-jpy\n1 CNY to JPY — https://xe.com/cny")
    );
}

/// The picture codex looked at is offered as a thumbnail, from a
/// percent-encoded `file://` URL — never from the base64 the cell's output
/// carried.
#[tokio::test]
async fn a_viewed_image_becomes_a_thumbnail() {
    let home = tempfile::tempdir().expect("tempdir");
    let picture = home.path().join("render 工具").join("page-1.png");
    let url = format!(
        "file://{}",
        picture.to_string_lossy().replace(' ', "%20").replace("工具", "%E5%B7%A5%E5%85%B7")
    );
    let items = parse_in(
        home.path(),
        &[
            cell("call_A", "await tools.view_image({path:\"render/page-1.png\"})"),
            completed(json!({"type": "ImageView", "id": "exec-8", "path": url})),
            line(
                "response_item",
                json!({"type": "custom_tool_call_output", "call_id": "call_A", "output": [
                    {"type": "input_text", "text": "Script completed\nWall time 0.0 seconds\nOutput:\n"},
                    {"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgo", "detail": "high"},
                ]}),
            ),
        ],
    )
    .await;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].tool_name.0.as_deref(), Some("view_image"));
    assert_eq!(items[0].text, picture.to_string_lossy());
    assert_eq!(items[1].images.as_deref(), Some([picture.to_string_lossy().into_owned()].as_slice()));
    assert!(!serde_json::to_string(&items).expect("json").contains("iVBORw0KGgo"), "never the bytes");
}

#[tokio::test]
async fn a_plan_in_a_cell_is_a_checklist() {
    let items = parse(&[
        cell(
            "call_A",
            "const plan = [\n  { step: \"Check the tunnel\", status: \"completed\" },\n  { step: \"Move the origin\", status: \"in_progress\" },\n  { step: \"Verify\", status: \"pending\" }\n];\ntext(await tools.update_plan({ plan }));",
        ),
        cell_output("call_A", "Script completed\nWall time 0.0 seconds\nOutput:\n", &["{}"]),
    ])
    .await;
    assert_eq!(items[0].tool_name.0.as_deref(), Some("update_plan"));
    assert_eq!(items[0].text, "1/3 · Move the origin");
    assert_eq!(
        items[0].detail.0.as_deref(),
        Some("[x] Check the tunnel\n[~] Move the origin\n[ ] Verify")
    );
}

// ── direct calls ──────────────────────────────────────────────────────

fn function_call(call_id: &str, name: &str, args: Value) -> String {
    line(
        "response_item",
        json!({"type": "function_call", "name": name, "arguments": args.to_string(), "call_id": call_id}),
    )
}

fn function_output(call_id: &str, output: Value) -> String {
    line(
        "response_item",
        json!({"type": "function_call_output", "call_id": call_id, "output": output}),
    )
}

/// `exec_command` called directly, the way a client without code mode
/// gets it — and the `CommandExecution` codex writes for the same call,
/// under the call's own id, is not a second row.
#[tokio::test]
async fn a_direct_command_is_one_row_with_its_header_read_off() {
    let items = parse(&[
        function_call("call_T", "exec_command", json!({"cmd": "raft message check", "workdir": "/w", "yield_time_ms": 10000})),
        completed(command("call_T", "raft message check", 0, "ok\n", json!([{"type": "unknown", "cmd": "raft message check"}]))),
        function_output(
            "call_T",
            json!("Chunk ID: 433404\nWall time: 0.4848 seconds\nProcess exited with code 0\nOriginal token count: 27\nOutput:\n[target=#all] hello\nNo more new inbox messages.\n"),
        ),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("shell"), "raft message check"),
            (ItemKind::ToolResult, Some("shell"), "[target=#all] hello"),
        ]
    );
    assert_eq!(items[1].meta.0.as_deref(), Some("exit 0 · 0.5s"));
    assert_eq!(items[1].detail.0.as_deref(), Some("[target=#all] hello\nNo more new inbox messages."));
    assert_eq!(items[1].result_of.as_deref(), Some("call_T"));
}

/// A freeform `apply_patch` is a diff too, and the `FileChange` codex wrote
/// for it supplies the line numbers the envelope does not have.
#[tokio::test]
async fn a_direct_patch_is_an_edit_with_the_line_numbers_codex_recorded() {
    let patch = "*** Begin Patch\n*** Update File: MEMORY.md\n@@\n ## Active Context\n-- First startup.\n+- Replied in #all.\n*** End Patch\n";
    let items = parse(&[
        line(
            "response_item",
            json!({"type": "custom_tool_call", "status": "completed", "call_id": "call_P", "name": "apply_patch", "input": patch}),
        ),
        completed(json!({
            "type": "FileChange", "id": "call_P",
            "changes": {"/w/MEMORY.md": {"type": "update", "move_path": null,
                "unified_diff": "@@ -9,2 +9,2 @@\n ## Active Context\n-- First startup.\n+- Replied in #all.\n"}},
            "status": "completed", "stdout": "", "stderr": "",
        })),
        line(
            "response_item",
            json!({"type": "custom_tool_call_output", "call_id": "call_P",
                   "output": "Exit code: 0\nWall time: 0 seconds\nOutput:\nSuccess. Updated the following files:\nM MEMORY.md\n"}),
        ),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("Edit"), "MEMORY.md"),
            (ItemKind::ToolResult, Some("Edit"), "updated MEMORY.md")
        ]
    );
    assert_eq!(
        items[0].detail.0.as_deref(),
        Some("- ## Active Context\n- - First startup.\n+ ## Active Context\n+ - Replied in #all.")
    );
    let hunks = items[1].structured_patch.as_ref().expect("the echo's hunks");
    assert_eq!(hunks[0].old_start, 9);
}

#[tokio::test]
async fn a_failed_patch_says_so_on_every_file() {
    let patch = "*** Begin Patch\n*** Update File: a.rs\n@@\n-x\n+y\n*** Delete File: b.rs\n*** End Patch";
    let items = parse(&[
        line("response_item", json!({"type": "custom_tool_call", "call_id": "call_P", "name": "apply_patch", "input": patch})),
        line(
            "response_item",
            json!({"type": "custom_tool_call_output", "call_id": "call_P",
                   "output": "Exit code: 1\nWall time: 0 seconds\nOutput:\napply_patch verification failed: Failed to find expected lines in a.rs\n"}),
        ),
    ])
    .await;
    assert_eq!(
        shape(&items)[1],
        (ItemKind::ToolUse, Some("Delete"), "b.rs"),
        "every file's row, then every file's result"
    );
    for result in [&items[2], &items[3]] {
        assert!(result.is_error);
        assert_eq!(result.text, "apply_patch verification failed: Failed to find expected lines in a.rs");
    }
    assert_eq!(items[3].result_of.as_deref(), Some("call_P#2"));
}

#[tokio::test]
async fn a_plan_update_is_a_checklist() {
    let items = parse(&[
        function_call(
            "call_U",
            "update_plan",
            json!({"explanation": "two left", "plan": [{"step": "Read", "status": "completed"}, {"step": "Write", "status": "pending"}]}),
        ),
        function_output("call_U", json!("Plan updated")),
    ])
    .await;
    assert_eq!(
        (items[0].text.as_str(), items[0].meta.0.as_deref(), items[0].detail.0.as_deref()),
        ("1/2 steps", Some("two left"), Some("[x] Read\n[ ] Write"))
    );
    assert_eq!(items[1].text, "Plan updated");
}

/// The collaboration tools are mostly routing and a fernet blob; who the
/// call went to is the readable part.
#[tokio::test]
async fn the_agent_tools_say_who_and_never_print_the_blob() {
    let items = parse(&[
        line(
            "response_item",
            json!({"type": "function_call", "name": "spawn_agent", "namespace": "collaboration", "call_id": "call_S",
                   "arguments": json!({"task_name": "verify_split", "fork_turns": "all", "message": "gAAAAABqxIduhYoshRd1"}).to_string()}),
        ),
        function_output("call_S", json!("{\"task_name\":\"/root/verify_split\"}")),
        function_call(
            "call_F",
            "followup_task",
            json!({"target": "verify_split", "message": "gAAAAABqxIextgoP8UXi"}),
        ),
        function_output("call_F", json!("")),
        function_call(
            "call_Q",
            "request_user_input_async",
            json!({"questions": [{"title": "Which rate?", "options": ["Today's", "20 yen"]}]}),
        ),
        function_output("call_Q", json!("{\"accepted\":true}")),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("spawn_agent"), "verify_split"),
            (ItemKind::ToolResult, Some("spawn_agent"), "{\"task_name\":\"/root/verify_split\"}"),
            (ItemKind::ToolUse, Some("followup_task"), "→ verify_split"),
            (ItemKind::ToolResult, Some("followup_task"), "no output"),
            (ItemKind::ToolUse, Some("request_user_input_async"), "Which rate?"),
            (ItemKind::ToolResult, Some("request_user_input_async"), "{\"accepted\":true}"),
        ]
    );
    assert!(!serde_json::to_string(&items).expect("json").contains("gAAAAA"), "the blob is redacted");
    assert_eq!(items[4].detail.0.as_deref(), Some("Which rate?\n◦ Today's\n◦ 20 yen"));
}

#[tokio::test]
async fn a_local_shell_call_and_the_old_shell_envelope_read_the_same() {
    let items = parse(&[
        line(
            "response_item",
            json!({"type": "local_shell_call", "call_id": "call_L", "status": "completed",
                   "action": {"type": "exec", "command": ["bash", "-lc", "cargo test"], "working_directory": "/w"}}),
        ),
        function_output(
            "call_L",
            json!("{\"output\":\"1 failed\",\"metadata\":{\"exit_code\":101,\"duration_seconds\":3.2}}"),
        ),
        function_call("call_S", "shell", json!({"command": ["git", "commit", "-m", "fix: it"], "workdir": "/w"})),
    ])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("shell"), "cargo test"),
            (ItemKind::ToolResult, Some("shell"), "1 failed"),
            (ItemKind::ToolUse, Some("shell"), "git commit -m 'fix: it'"),
        ]
    );
    assert_eq!(items[1].meta.0.as_deref(), Some("exit 101 · 3.2s"));
    assert!(items[1].is_error);
}

#[tokio::test]
async fn a_hosted_web_search_is_paired_with_its_own_status() {
    let items = parse(&[line(
        "response_item",
        json!({"type": "web_search_call", "id": "ws_1", "status": "completed", "action": {"type": "search", "query": "codex rollout"}}),
    )])
    .await;
    assert_eq!(
        shape(&items),
        vec![
            (ItemKind::ToolUse, Some("WebSearch"), "codex rollout"),
            (ItemKind::ToolResult, Some("WebSearch"), "completed")
        ]
    );
    assert_eq!(items[1].result_of.as_deref(), Some("ws_1"));
}

// ── the pieces ────────────────────────────────────────────────────────

#[test]
fn a_lone_call_in_a_cell_is_read_out_of_its_javascript_source() {
    let display = display_codex_custom_tool_call("exec", "await tools.exec_command({cmd: \"ls -a\\ncd /tmp\", workdir: '/w'});");
    assert_eq!(display.tool_name.as_deref(), Some("shell"));
    assert_eq!(display.text, "ls -a ⋯", "only the first line, with an ellipsis for the rest");
    assert_eq!(display.meta.as_deref(), Some("/w"), "a single-quoted JS literal parses too");

    let poll = display_codex_custom_tool_call("exec", "text(await tools.write_stdin({session_id:34720,chars:\"\",yield_time_ms:1000}))");
    assert_eq!(
        (poll.tool_name.as_deref(), poll.text.as_str()),
        (Some("write_stdin"), "poll session 34720")
    );
}

#[test]
fn a_brace_inside_a_command_does_not_end_the_object() {
    let display = display_codex_custom_tool_call("exec", r#"tools.exec_command({cmd: "echo }", workdir: "/w"})"#);
    assert_eq!(display.text, "echo }");
    assert_eq!(display.meta.as_deref(), Some("/w"));
}

#[test]
fn an_apply_patch_envelope_without_files_lists_what_it_can() {
    let patch = "*** Begin Patch\n*** Update File: src/a.rs\n*** Add File: src/b.rs\n*** End Patch";
    let display = display_codex_custom_tool_call("apply_patch", patch);
    assert_eq!(display.tool_name.as_deref(), Some("apply_patch"));
    assert_eq!(display.text, "update src/a.rs, add src/b.rs");
}

#[test]
fn an_envelope_parses_into_files() {
    let files = parse_envelope(
        "*** Begin Patch\n*** Update File: a.rs\n*** Move to: b.rs\n@@ fn main\n ctx\n-old\n+new\n@@\n+tail\n*** End of File\n*** Add File: c.rs\n+one\n+two\n*** Delete File: d.rs\n*** End Patch",
    );
    assert_eq!(files.len(), 3);
    assert_eq!(
        files[0].op,
        FileOp::Update {
            move_to: Some("b.rs".to_string()),
            edits: vec![("ctx\nold".to_string(), "ctx\nnew".to_string()), (String::new(), "tail".to_string())],
            hunks: None,
        }
    );
    assert_eq!(
        files[1].op,
        FileOp::Add {
            content: "one\ntwo".to_string()
        }
    );
    assert_eq!(files[2].op, FileOp::Delete { content: None });
    assert_eq!(file_call(&files[0]).text, "a.rs → b.rs");
    assert_eq!(file_call(&files[0]).tool_name.as_deref(), Some("MultiEdit"));
}

#[test]
fn a_function_call_falls_back_to_the_preferred_key() {
    let display = display_codex_function_call("exec_command", None, r#"{"cmd":"pwd","workdir":"/w"}"#);
    assert_eq!(display.text, "pwd");
    assert_eq!(display.meta.as_deref(), Some("/w"));

    let other = display_codex_function_call("update_plan", None, r#"{"plan":"do the thing","task_name":"t"}"#);
    assert_eq!(other.text, "do the thing", "a plan that is not a list of steps is shown as it is");
    assert_eq!(other.meta.as_deref(), Some("t"));

    let mcp = display_codex_function_call("recall", Some("mcp__banana_memory__"), r#"{"query":"q"}"#);
    assert_eq!((mcp.tool_name.as_deref(), mcp.text.as_str()), (Some("banana_memory:recall"), "q"));

    let unparsed = display_codex_function_call("weird", None, "not json");
    assert_eq!(unparsed.text, "not json", "unparseable arguments still show something");
}

#[test]
fn an_output_envelope_lifts_the_exit_code() {
    let output = json!(r#"{"chunk_id":1,"exit_code":2,"output":"boom\r\nsecond"}"#);
    let display = display_codex_tool_output(Some(&output));
    assert_eq!(display.text, "boom");
    assert_eq!(display.detail.as_deref(), Some("boom\nsecond"), "CRLF from the shell is normalised");
    assert_eq!(display.meta.as_deref(), Some("exit 2"));
    assert!(display.is_error, "a non-zero exit is a failure");
}

#[test]
fn a_script_header_becomes_the_wall_time() {
    let output = json!("Script failed\nWall time 1.5 seconds\nOutput:\nnope");
    let display = display_codex_tool_output(Some(&output));
    assert_eq!(display.text, "nope");
    assert_eq!(display.meta.as_deref(), Some("1.5s"));
    assert!(display.is_error);

    let running = display_codex_tool_output(Some(&json!("Script running with cell ID 8\nWall time 1.0 seconds\nOutput:\n")));
    assert_eq!(running.meta.as_deref(), Some("running · cell 8 · 1.0s"));
    assert_eq!(
        running.text, "Command running in background (cell 8)",
        "the receipt the web draws as running in the background, never as `completed`"
    );
}

#[test]
fn a_truncated_cell_unwraps_each_envelope_line() {
    let output = json!([
        {"type": "input_text", "text": "Script completed\nWall time 0.1 seconds\nOutput:\n"},
        {"type": "input_text", "text": "Warning: truncated output (original token count: 10846)\nTotal output lines: 2\n\n{\"index\":0,\"result\":{\"chunk_id\":\"a\",\"exit_code\":0,\"output\":\"one\\n\"}}\n{\"index\":1,\"result\":{\"chunk_id\":\"b\",\"exit_code\":0,\"output\":\"two\\n\"}}"},
    ]);
    let display = display_codex_tool_output(Some(&output));
    assert_eq!(
        display.detail.as_deref(),
        Some("Warning: truncated output (original token count: 10846)\nTotal output lines: 2\n\none\ntwo")
    );
    assert_eq!(display.meta.as_deref(), Some("0.1s"), "two commands have no one exit code");
}

#[test]
fn output_parts_join_line_by_line() {
    let output = json!([{"text": "a"}, {"text": "b"}]);
    assert_eq!(display_codex_tool_output(Some(&output)).detail.as_deref(), Some("a\nb"));
    assert_eq!(display_codex_tool_output(None).text, "no output");
    let sleep = display_codex_tool_output(Some(&json!("Wall time: 45.0058 seconds\nSleep completed.")));
    assert_eq!((sleep.text.as_str(), sleep.meta.as_deref()), ("Sleep completed.", Some("45.0s")));
}

#[test]
fn explored_commands_read_as_what_they_did() {
    let parsed = [
        json!({"type": "read", "cmd": "sed -n 1,20p a.rs", "name": "a.rs", "path": "src/a.rs"}),
        json!({"type": "read", "cmd": "cat b.rs", "name": "b.rs", "path": "b.rs"}),
        json!({"type": "search", "cmd": "rg -n foo src", "query": "foo", "path": "src"}),
    ];
    assert_eq!(explored(&parsed).as_deref(), Some("Read a.rs, b.rs · Search foo in src"));
    assert_eq!(
        explored(&[json!({"type": "unknown", "cmd": "make"})]),
        None,
        "a guess is worse than the command"
    );
}

#[test]
fn argv_reads_as_the_line_a_shell_would_run() {
    assert_eq!(command_text(Some(&json!(["/bin/zsh", "-lc", "ls | head"]))), "ls | head");
    assert_eq!(command_text(Some(&json!(["git", "log", "--format=%h %s"]))), "git log '--format=%h %s'");
    assert_eq!(
        file_path_of("file:///Users/me/api%E5%B7%A5%E5%85%B7/a%20b.png"),
        "/Users/me/api工具/a b.png"
    );
    assert_eq!(file_path_of("/plain/path"), "/plain/path");
}
