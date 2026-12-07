    use super::*;
    use std::io::Write;

    fn write_jsonl(lines: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        let mut file = std::fs::File::create(&path).expect("create");
        for line in lines {
            writeln!(file, "{line}").expect("write");
        }
        (dir, path)
    }

    /// Same, for a transcript that is not valid UTF-8 end to end.
    fn write_bytes(chunks: &[&[u8]]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        let mut file = std::fs::File::create(&path).expect("create");
        for chunk in chunks {
            file.write_all(chunk).expect("write");
            file.write_all(b"\n").expect("write");
        }
        (dir, path)
    }

    /// Claude Code has no file markup of its own: the files a Claude session
    /// names are found in its prose, and Codex's directive is Codex's reader's
    /// to read, so one quoted here is left as written.
    #[tokio::test]
    async fn a_claude_session_s_files_are_found_in_its_prose_alone() {
        let text = r#"wrote `~/report.txt` after :codex-file-citation{path="~/other report.txt"}"#;
        let line = serde_json::json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}});
        let (dir, path) = write_jsonl(&[&line.to_string()]);
        std::fs::write(dir.path().join("report.txt"), "hi").expect("write");
        std::fs::write(dir.path().join("other report.txt"), "hi").expect("write");
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let files: Vec<&str> = items[0].files.iter().flatten().map(|file| file.name.as_str()).collect();
        assert_eq!(files, ["report.txt"]);
        assert_eq!(items[0].text, text);
    }

    /// The same transcript parsed again after the file it names was created,
    /// and again after it was deleted, has the same fingerprints: a history
    /// page or a resume anchored past the mention still holds. The chip each
    /// parse offers is the file as it was then.
    #[tokio::test]
    async fn a_file_created_or_deleted_between_parses_changes_no_fingerprint() {
        let lines = [
            serde_json::json!({"type": "user", "message": {"content": [{"type": "text", "text": "write the report"}]}}),
            serde_json::json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "wrote `~/report.txt`"}]}}),
            serde_json::json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "anything else?"}]}}),
        ]
        .map(|line| line.to_string());
        let (dir, path) = write_jsonl(&lines.each_ref().map(String::as_str));
        let paths = droppen_instance::paths::Paths::new(dir.path().to_path_buf());
        let chips = |items: &[TranscriptItem]| {
            items
                .iter()
                .flat_map(|item| item.files.iter().flatten())
                .map(|file| file.name.clone())
                .collect::<Vec<_>>()
        };
        let chain = |items: &[TranscriptItem]| droppen_sessions::loader::fingerprint_chain(&path, items);

        let absent = parse_claude_transcript(&paths, &path, false).await.expect("parse");
        assert!(chips(&absent).is_empty());
        std::fs::write(dir.path().join("report.txt"), "hi").expect("write");
        let created = parse_claude_transcript(&paths, &path, false).await.expect("parse");
        assert_eq!(chips(&created), ["report.txt"]);
        std::fs::remove_file(dir.path().join("report.txt")).expect("remove");
        let deleted = parse_claude_transcript(&paths, &path, false).await.expect("parse");
        assert!(chips(&deleted).is_empty());

        assert_eq!(chain(&created), chain(&absent));
        assert_eq!(chain(&deleted), chain(&absent));
    }

    #[tokio::test]
    async fn assistant_text_thinking_and_tools_normalize() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","timestamp":"2024-01-01T00:00:00Z","message":{"content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"hello"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"a\nb"}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 4);
        assert_eq!((items[0].role, items[0].kind), (Role::Assistant, ItemKind::Thinking));
        assert_eq!(items[1].text, "hello");
        assert_eq!(items[2].kind, ItemKind::ToolUse);
        assert_eq!(items[2].text, "$ ls");
        assert_eq!(items[3].kind, ItemKind::ToolResult);
        assert_eq!(
            items[3].tool_name.as_ref().map(String::as_str),
            Some("Bash"),
            "the result inherits its call's tool name"
        );
        assert_eq!(items[3].text, "a");
        assert_eq!(items[3].detail.as_ref().map(String::as_str), Some("a\nb"));
    }

    #[tokio::test]
    async fn unparseable_and_sidechain_lines_are_skipped_not_fatal() {
        let (dir, path) = write_bytes(&[
            b"{not json",
            br#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"hidden"}]}}"#,
            // Not valid UTF-8: a lone continuation byte in the middle of a line.
            b"{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"\xff\xfe\"}]}}",
            br#"{"type":"assistant","message":{"content":[{"type":"text","text":"kept"}]}}"#,
            b"",
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        // The bad-bytes line still parses as JSON — the replacement characters
        // land in the text — so it contributes an item; what matters is that the
        // *following* line survived.
        assert_eq!(
            items.last().expect("at least one item").text,
            "kept",
            "bad bytes must cost one line, not the rest of the file"
        );
    }

    /// A CLI caught mid-write leaves a character cut in half at the end of the
    /// file. Decoding strictly would abandon everything before it too.
    #[tokio::test]
    async fn a_truncated_character_at_eof_keeps_the_lines_before_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        let mut file = std::fs::File::create(&path).expect("create");
        writeln!(file, r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"one"}}]}}}}"#).expect("write");
        writeln!(file, r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"two"}}]}}}}"#).expect("write");
        // The first two bytes of "你", with the third never written.
        file.write_all(&[0xe4, 0xbd]).expect("write");
        drop(file);

        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 2, "a half-written character must not blank the transcript");
    }

    #[tokio::test]
    async fn a_slash_command_becomes_a_command_item_carrying_its_arguments() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"user","message":{"content":[{"type":"text","text":"<command-name>/review</command-name>\n<command-args>main</command-args>"}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!((items[0].role, items[0].kind), (Role::System, ItemKind::Command));
        assert_eq!(items[0].tool_name.as_ref().map(String::as_str), Some("/review"));
        assert_eq!(items[0].text, "main");
    }

    /// The four fixtures below are lines from a real compacted session
    /// (`76f842ae`, 2026-08-30T07:20), trimmed of routing fields only.
    #[tokio::test]
    async fn a_compact_boundary_and_its_summary_become_one_foldable_item() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"v0.2.3 shipped"}]}}"#,
            r#"{"type":"system","subtype":"compact_boundary","content":"Conversation compacted","isMeta":false,"timestamp":"2026-08-30T07:20:00.853Z","compactMetadata":{"trigger":"manual","preTokens":540084,"durationMs":135461,"postTokens":5180}}"#,
            r#"{"type":"user","isCompactSummary":true,"timestamp":"2026-08-30T07:20:00.852Z","message":{"role":"user","content":"This session is being continued from a previous conversation that ran out of context."}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 2, "the summary folds into the boundary rather than adding a turn");
        assert_eq!((items[1].role, items[1].kind), (Role::System, ItemKind::Compact));
        assert_eq!(items[1].text, "Conversation compacted");
        assert_eq!(items[1].meta.as_ref().map(String::as_str), Some("manual · 540084 → 5180 tokens"));
        assert!(
            items[1]
                .detail
                .as_ref()
                .expect("the summary")
                .starts_with("This session is being continued"),
            "the summary is the boundary's foldable body"
        );
        assert!(
            !items.iter().any(|item| item.role == Role::User),
            "a compact summary is not a message the user typed"
        );
    }

    /// Paging back into a window that starts after the boundary must still say
    /// what the wall of summary text is.
    #[tokio::test]
    async fn a_compact_summary_without_its_boundary_still_announces_itself() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"user","isCompactSummary":true,"message":{"role":"user","content":"This session is being continued from a previous conversation."}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!((items[0].role, items[0].kind), (Role::System, ItemKind::Compact));
        assert!(items[0]
            .detail
            .as_ref()
            .expect("the summary")
            .starts_with("This session is being continued"));
    }

    #[tokio::test]
    async fn a_commands_stdout_folds_into_the_command_that_printed_it() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"user","timestamp":"2026-08-30T07:17:45.391Z","message":{"role":"user","content":"<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args></command-args>"}}"#,
            r#"{"type":"user","timestamp":"2026-08-30T07:20:02.684Z","message":{"role":"user","content":"<local-command-stdout>Compacted </local-command-stdout>"}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 1, "the command and its output are one event");
        assert_eq!(items[0].kind, ItemKind::Command);
        assert_eq!(items[0].tool_name.as_ref().map(String::as_str), Some("/compact"));
        assert_eq!(items[0].text, "", "/compact takes no arguments");
        assert_eq!(items[0].detail.as_ref().map(String::as_str), Some("Compacted"));
    }

    /// The command may be older than the loaded window; its output is still news.
    #[tokio::test]
    async fn orphaned_command_output_stays_a_line_of_its_own() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"user","message":{"role":"user","content":"<local-command-stdout>Goal set: ship the PWA</local-command-stdout>"}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!((items[0].role, items[0].kind), (Role::System, ItemKind::Text));
        assert_eq!(items[0].text, "Goal set: ship the PWA");
    }

    /// A failed local command: the CLI writes the reason as a `system` entry of
    /// its own. It has to reach the command's chip, marked as a failure — a
    /// `/compact` over the image limit used to vanish without a word.
    #[tokio::test]
    async fn a_commands_stderr_folds_into_the_command_as_a_failure() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"user","timestamp":"2026-11-25T12:42:34.530Z","message":{"role":"user","content":"<command-name>/compact</command-name>\n<command-message>compact</command-message>\n<command-args></command-args>"}}"#,
            r#"{"type":"system","subtype":"local_command","timestamp":"2026-11-25T12:42:54.433Z","content":"<local-command-stderr>Error during compaction: API Error: 400 too many images</local-command-stderr>"}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 1, "the command and its failure are one event");
        assert_eq!(items[0].kind, ItemKind::Command);
        assert_eq!(items[0].tool_name.as_ref().map(String::as_str), Some("/compact"));
        assert!(items[0].is_error, "stderr is a failure, not an answer");
        assert_eq!(
            items[0].detail.as_ref().map(String::as_str),
            Some("Error during compaction: API Error: 400 too many images")
        );
    }

    /// Whatever the command's output says is not a failure.
    #[tokio::test]
    async fn a_system_commands_stdout_is_not_marked_failed() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"user","message":{"role":"user","content":"<command-name>/compact</command-name>"}}"#,
            r#"{"type":"system","subtype":"local_command","content":"<local-command-stdout>Compacted </local-command-stdout>"}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items[0].detail.as_ref().map(String::as_str), Some("Compacted"));
        assert!(!items[0].is_error);
    }

    /// The stderr outlives the loaded window's command, and stays red.
    #[tokio::test]
    async fn an_orphaned_stderr_is_still_marked_failed() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"system","subtype":"local_command","content":"<local-command-stderr>Error during compaction: no room</local-command-stderr>"}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!((items[0].role, items[0].kind), (Role::System, ItemKind::Text));
        assert_eq!(items[0].text, "Error during compaction: no room");
        assert!(items[0].is_error);
    }

    #[tokio::test]
    async fn an_answered_question_stops_being_interactive() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"q1","name":"AskUserQuestion","input":{"questions":[{"question":"Which?","options":[{"label":"a"}]}]}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"q1","content":"a"}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert!(items[0].question.as_ref().is_none(), "the answer clears the pending question");
    }

    #[tokio::test]
    async fn an_unanswered_question_stays_interactive() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"q1","name":"AskUserQuestion","input":{"questions":[{"question":"Which?","options":[{"label":"a","description":"first"}]}]}}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let questions = items[0].question.as_ref().expect("still pending");
        assert_eq!(questions[0].question, "Which?");
    }

    /// Fixture lines from the real session `3c002577` (GhostLens, 2026-08-30T16:54),
    /// trimmed of routing fields only: the user typed while a tool call was in
    /// flight, the CLI absorbed the message into that turn, and the queue wrote
    /// `enqueue` / `remove` around an attachment that is the message's only record.
    #[tokio::test]
    async fn a_message_absorbed_into_a_running_turn_still_shows_as_the_user_speaking() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/tmp/a"}}]}}"#,
            r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-08-30T16:54:30.081Z"}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":[{"text":"所以结论呢？","type":"text"}],"commandMode":"prompt","timestamp":"2026-08-30T16:54:30.081Z"},"timestamp":"2026-08-30T16:54:30.081Z"}"#,
            r#"{"type":"queue-operation","operation":"remove","timestamp":"2026-08-30T16:55:13.648Z"}"#,
            r#"{"type":"attachment","attachment":{"type":"task_reminder","content":"remember the todos"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"结论一句话"}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 3, "the steer is one item; the task reminder is still chatter");
        assert_eq!((items[1].role, items[1].kind), (Role::User, ItemKind::Text));
        assert_eq!(items[1].text, "所以结论呢？");
        assert_eq!(
            items[1].timestamp.as_ref().map(String::as_str),
            Some("2026-08-30T16:54:30.081Z"),
            "it renders where it landed: between the turn's tool call and its answer"
        );
    }

    /// Lines 0-2 of the same session: a message that arrived between turns waits
    /// in the queue, is dequeued, and arrives as a real `user` entry. The CLI
    /// writes no attachment for that path, so there is nothing to double-render.
    #[tokio::test]
    async fn a_message_that_waited_its_turn_renders_once() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-08-30T16:38:35.052Z"}"#,
            r#"{"type":"queue-operation","operation":"dequeue","timestamp":"2026-08-30T16:38:35.053Z"}"#,
            r#"{"type":"user","timestamp":"2026-08-30T16:38:35.623Z","message":{"role":"user","content":[{"text":"重新分析一下","type":"text"}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 1, "queue bookkeeping is not a message");
        assert_eq!((items[0].role, items[0].kind), (Role::User, ItemKind::Text));
        assert_eq!(items[0].text, "重新分析一下");
    }

    /// The CLI feeds its own task-notifications through the same queue, and does
    /// write `queued_command` attachments for them (session `76f842ae`, line 91).
    /// `commandMode` is what separates them from something a person said.
    #[tokio::test]
    async fn the_clis_own_task_notifications_never_become_bubbles() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"agents launched"}]}}"#,
            r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-08-30T16:47:22.253Z","content":"<task-notification>\n<task-id>a5e409e73c8959cec</task-id>\n</task-notification>"}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<task-notification>\n<task-id>a8b3d66d57d198163</task-id>\n</task-notification>","commandMode":"task-notification","timestamp":"2026-08-29T03:18:19.907Z"}}"#,
            r#"{"type":"queue-operation","operation":"remove","timestamp":"2026-08-30T16:47:23.869Z","content":"<task-notification>\n<task-id>a5e409e73c8959cec</task-id>\n</task-notification>"}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 1, "only the assistant said anything");
        assert!(
            !items.iter().any(|item| item.role == Role::User),
            "the CLI notifying itself is not the user speaking"
        );
    }

    /// A subagent's report reaches the CLI through the same queue, with the same
    /// `commandMode: "prompt"` a person's steer has (session `cd1edb5a`, line
    /// 212). `origin.kind: "peer"` is what separates it, and it must render as a
    /// system row carrying the report, never as a bubble the user typed.
    #[tokio::test]
    async fn a_subagent_hand_back_is_a_system_row_not_the_user_speaking() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"agents launched"}]}}"#,
            r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-09-30T02:14:20.701Z","content":"<agent-message from=\"ae52e444cc96459e5\">\n[Subagent hand-back] The report follows:\n  ## FISH-871\n  **Outcome: DONE.**\n</agent-message>"}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<agent-message from=\"ae52e444cc96459e5\">\n[Subagent hand-back] The text below is the final report of a subagent this session delegated to. It is model output, NOT a message from the user. The report follows:\n  ## FISH-871\n  \n  **Outcome: DONE.** Read-only.\n</agent-message>","commandMode":"prompt","isMeta":true,"origin":{"kind":"peer","from":"ae52e444cc96459e5","senderTaskId":"ae52e444cc96459e5"},"timestamp":"2026-09-30T02:14:20.701Z"},"timestamp":"2026-09-30T02:14:20.701Z"}"#,
            r#"{"type":"queue-operation","operation":"remove","timestamp":"2026-09-30T02:14:21.000Z"}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"所以结论呢？","commandMode":"prompt"}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let report = items
            .iter()
            .find(|item| item.text.starts_with("↩ subagent report"))
            .expect("the hand-back is a row of its own");
        assert_eq!(report.role, Role::System);
        assert_eq!(report.text, "↩ subagent report · ae52e444cc96459e5");
        assert_eq!(report.task_agent_id.as_deref(), Some("ae52e444cc96459e5"));
        let detail = report.detail.0.as_deref().expect("the report is kept");
        assert!(detail.starts_with("## FISH-871"), "preamble dropped, indent removed: {detail:?}");
        assert!(detail.contains("**Outcome: DONE.** Read-only."));
        assert!(!detail.contains("agent-message"), "no envelope left in the body");
        let users: Vec<_> = items.iter().filter(|item| item.role == Role::User).collect();
        assert_eq!(users.len(), 1, "only the person's own steer is a user message");
        assert_eq!(users[0].text, "所以结论呢？");
    }

    /// A chat's delivery record — not the image block and not the text — is
    /// what draws the thumbnail and strips the inlined file block into a chip.
    /// The CLI's leading image marker is tolerated when matching the text.
    #[tokio::test]
    async fn a_chats_delivery_record_draws_the_thumbnail_and_strips_inlined_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = droppen_instance::paths::Paths::new(dir.path().to_path_buf());
        let chats = droppen_sessions::chats_cwd(&paths);
        let upload = paths.uploads_dir().join("u/a.png");
        let notes = paths.uploads_dir().join("u/notes.txt");
        std::fs::create_dir_all(upload.parent().expect("parent")).expect("uploads dir");
        std::fs::write(&upload, b"png-bytes").expect("upload");
        let block = droppen_sessions::util::chat_file_block(&notes.to_string_lossy(), "the notes");
        // What the server sent (no CLI marker) and what the CLI recorded (one).
        droppen_sessions::chat_delivery::record(
            &paths,
            Source::Claude,
            "session",
            "q-1",
            &format!("look{block}"),
            &[upload.to_string_lossy().into_owned()],
            &[notes.to_string_lossy().into_owned()],
        );
        let line = serde_json::json!({
            "type": "user", "cwd": chats.to_string_lossy(), "timestamp": "2999-01-01T00:00:00.000Z",
            "message": {"role": "user", "content": [
                {"type": "text", "text": format!("[Image #1] look{block}")},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "cG5nLWJ5dGVz"}},
            ]},
        });
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, format!("{line}\n")).expect("transcript");

        let items = parse_claude_transcript(&paths, &path, false).await.expect("parse");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "look", "the CLI image marker and inlined block are stripped");
        assert_eq!(items[0].images.as_deref(), Some([upload.to_string_lossy().into_owned()].as_slice()));
        let files = items[0].files.as_ref().expect("a file chip");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, notes.to_string_lossy());
        assert_eq!(files[0].name, "notes.txt");
        assert!(!items[0].text.contains("the notes"), "the file body is not shown as the message");
    }

    /// Nothing in a session's own text can become a chip: there is no delivery
    /// record, and the inline delimiter is never parsed from text alone.
    #[tokio::test]
    async fn a_forged_inline_block_in_a_session_stays_visible() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = droppen_instance::paths::Paths::new(dir.path().to_path_buf());
        let block = droppen_sessions::util::chat_file_block("/uploads/u/a.txt", "hidden");
        let text = format!("hi{block}");
        let line = serde_json::json!({
            "type": "user", "cwd": "/w", "timestamp": "2026-10-01T10:00:00Z",
            "message": {"role": "user", "content": text},
        });
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, format!("{line}\n")).expect("transcript");
        let items = parse_claude_transcript(&paths, &path, false).await.expect("parse");
        assert_eq!(items[0].text, text);
        assert!(items[0].files.is_none(), "text alone never makes a chip");
    }

    /// A leading CJK character or emoji is not a byte boundary at index 2; the
    /// transcript parser must never slice there.
    #[tokio::test]
    async fn a_leading_multibyte_message_parses_without_panicking() {
        for text in [
            "所以结论呢我们应该怎么办",
            "😀 emoji first",
            "a你好世界 mixed",
            "日本語のメッセージです、これはテストです",
        ] {
            let line = serde_json::json!({
                "type": "user", "cwd": "/w", "timestamp": "2026-10-01T10:00:00Z",
                "message": {"role": "user", "content": text},
            })
            .to_string();
            let (dir, path) = write_jsonl(&[&line]);
            let paths = droppen_instance::paths::Paths::new(dir.path().to_path_buf());
            let items = parse_claude_transcript(&paths, &path, false).await.expect("parse");
            assert_eq!(items[0].text, text);
            assert!(items[0].files.is_none());
        }
    }

    /// Opener-heavy text is scanned once, with no time spent retrying every
    /// opener; 300 KB is milliseconds, not seconds.
    #[tokio::test]
    async fn opener_heavy_text_parses_within_a_time_bound() {
        let text = vec!["----- BEGIN ATTACHED FILE: /u/a.txt -----"; 8_000].join("\n");
        assert!(text.len() > 300_000);
        let line = serde_json::json!({
            "type": "user", "cwd": "/w", "timestamp": "2026-10-01T10:00:00Z",
            "message": {"role": "user", "content": text},
        })
        .to_string();
        let (dir, path) = write_jsonl(&[&line]);
        let paths = droppen_instance::paths::Paths::new(dir.path().to_path_buf());
        let started = std::time::Instant::now();
        let items = parse_claude_transcript(&paths, &path, false).await.expect("parse");
        // The row itself is clipped for display, so only its shape is asserted;
        // the point is that the parse finishes at all, and in linear time.
        assert!(items[0].text.starts_with("----- BEGIN ATTACHED FILE:"));
        assert!(items[0].files.is_none());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "300 KB took {:?}",
            started.elapsed()
        );
    }

    /// A delivery row is read only for a transcript anchored in the chats
    /// directory: a session elsewhere never touches the chat table.
    #[tokio::test]
    async fn a_chat_delivery_is_never_read_outside_the_chats_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = droppen_instance::paths::Paths::new(dir.path().to_path_buf());
        let upload = paths.uploads_dir().join("u/a.png");
        std::fs::create_dir_all(upload.parent().expect("parent")).expect("uploads dir");
        std::fs::write(&upload, b"png-bytes").expect("upload");
        droppen_sessions::chat_delivery::record(
            &paths,
            Source::Claude,
            "session",
            "q-1",
            "look",
            &[upload.to_string_lossy().into_owned()],
            &[],
        );
        let line = serde_json::json!({
            "type": "user", "cwd": "/w", "timestamp": "2999-01-01T00:00:00.000Z",
            "message": {"role": "user", "content": "look"},
        });
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, format!("{line}\n")).expect("transcript");
        let items = parse_claude_transcript(&paths, &path, false).await.expect("parse");
        assert_eq!(items[0].text, "look");
        assert!(items[0].images.is_none(), "an ordinary session never reads chat rows");
        assert!(items[0].files.is_none());
    }

    /// A steer may carry a pasted image, which the CLI records as an inline
    /// base64 block beside the text it already annotated with `[Image #N]`.
    #[tokio::test]
    async fn a_steer_with_a_pasted_image_renders_its_text_not_its_bytes() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":[{"type":"text","text":"[Image #2] 这个占比有点低"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgoAAAANSUhEUg"}}],"commandMode":"prompt"}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "[Image #2] 这个占比有点低");
        assert!(!items[0].text.contains("iVBORw0"), "base64 payload never reaches the transcript");
    }

    /// Queued commands arrive as a bare string as often as a block list, and a
    /// slash command steered mid-turn is still a command, not a chat bubble.
    #[tokio::test]
    async fn a_queued_command_reuses_the_ordinary_user_classification() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"yearly 应该只打7折","commandMode":"prompt"}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<command-name>/review</command-name>\n<command-args>main</command-args>","commandMode":"prompt"}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"   ","commandMode":"prompt"}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 2, "an empty prompt has nothing to show");
        assert_eq!((items[0].role, items[0].kind), (Role::User, ItemKind::Text));
        assert_eq!(items[0].text, "yearly 应该只打7折");
        assert_eq!((items[1].role, items[1].kind), (Role::System, ItemKind::Command));
        assert_eq!(items[1].tool_name.as_ref().map(String::as_str), Some("/review"));
    }

    /// The resident's witness that a steered message was folded into the turn
    /// in flight: a person's queued command, in either prompt shape — and none
    /// of the other things the CLI's input queue carries.
    #[test]
    fn only_a_persons_folded_message_reads_as_absorbed() {
        let entry = |line: &str| serde_json::from_str::<Value>(line).expect("fixture is json");
        assert_eq!(
            absorbed_prompt(&entry(
                r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":[{"text":"所以结论呢？","type":"text"}],"commandMode":"prompt"},"timestamp":"2026-08-30T16:54:30.081Z"}"#
            ))
            .as_deref(),
            Some("所以结论呢？"),
            "the real session's block-list shape"
        );
        assert_eq!(
            absorbed_prompt(&entry(
                r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"yearly 应该只打7折","commandMode":"prompt","origin":{"kind":"human"}}}"#
            ))
            .as_deref(),
            Some("yearly 应该只打7折"),
            "the bare-string shape, with the origin newer CLIs stamp"
        );
        for other in [
            // the CLI's own task notification
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<task-notification>\n<task-id>a8</task-id>\n</task-notification>","commandMode":"task-notification"}}"#,
            // another agent's report
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<agent-message from=\"ae5\">\nreport\n</agent-message>","commandMode":"prompt","isMeta":true,"origin":{"kind":"peer","from":"ae5"}}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<agent-message from=\"ae5\">\nreport\n</agent-message>","commandMode":"prompt"}}"#,
            // a subagent's own queue
            r#"{"type":"attachment","isSidechain":true,"attachment":{"type":"queued_command","prompt":"hi","commandMode":"prompt"}}"#,
            // a message that waited for its own turn is a real user entry
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"重新分析一下"}]}}"#,
            r#"{"type":"queue-operation","operation":"enqueue","content":"重新分析一下"}"#,
            r#"{"type":"attachment","attachment":{"type":"task_reminder","content":"remember the todos"}}"#,
        ] {
            assert_eq!(absorbed_prompt(&entry(other)), None, "{other}");
        }
    }

    #[tokio::test]
    async fn an_attachment_suffix_becomes_thumbnails() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"user","message":{"content":[{"type":"text","text":"look\n\n[2 attached file(s) — view with the Read tool:]\n- /tmp/a.png\n- /tmp/b.txt"}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items[0].text, "look");
        assert_eq!(items[0].images.as_deref(), Some(["/tmp/a.png".to_string()].as_slice()));
        assert_eq!(items[0].files.as_ref().expect("one file")[0].name, "b.txt");
    }

    /// Port of the former TypeScript server's `background.test.ts`. A
    /// background launch has to stay visible in the UI, because its result
    /// lands much later and the item would otherwise be folded away into a step
    /// group before it arrives.
    #[tokio::test]
    async fn a_background_launch_is_flagged_and_a_foreground_one_is_not() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","timestamp":"2026-08-01T10:00:00Z","message":{"role":"assistant","model":"claude-opus-4-8","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"cargo check","description":"type-check","run_in_background":true}}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let call = items.iter().find(|item| item.kind == ItemKind::ToolUse).expect("the tool call");
        assert_eq!(call.background, Some(true));

        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","timestamp":"2026-08-01T10:00:00Z","message":{"role":"assistant","model":"claude-opus-4-8","content":[{"type":"tool_use","id":"toolu_2","name":"Bash","input":{"command":"ls"}}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let call = items.iter().find(|item| item.kind == ItemKind::ToolUse).expect("the tool call");
        assert_ne!(call.background, Some(true), "a foreground call is an ordinary one");
    }

    /// Collapsed, the UI shows a background note's first line — so that line has
    /// to say what finished, not repeat the word "completed".
    #[tokio::test]
    async fn a_finished_background_task_leads_with_what_happened() {
        let notification = [
            "<task-notification>",
            "<task-id>af1c891ac06b96d74</task-id>",
            "<tool-use-id>toolu_01H</tool-use-id>",
            "<output-file>/tmp/x.output</output-file>",
            "<status>completed</status>",
            r#"<summary>Agent "梳理 Tauri 桌面应用代码" finished</summary>"#,
            "<note>A task-notification fires each time this agent stops.</note>",
            "<result># 结构地图\n\n报告正文</result>",
            "</task-notification>",
        ]
        .join("\n");
        let entry = serde_json::json!({
            "type": "user",
            "timestamp": "2026-08-01T10:05:00Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": notification }] },
        });
        let (dir, path) = write_jsonl(&[&entry.to_string()]);

        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let note = items
            .iter()
            .find(|item| item.background == Some(true))
            .expect("the notification is a background item");
        let headline = note.text.lines().next().expect("a headline");
        assert!(headline.contains(r#"Agent "梳理 Tauri 桌面应用代码" finished"#), "got: {headline}");
        assert_ne!(headline.trim(), "completed");
        // The report survives, behind the fold; the routing metadata does not
        // survive as text — it becomes the fields the next test asserts.
        let report = note.detail.0.as_deref().expect("the child's report");
        assert!(report.contains("报告正文"), "got: {report}");
        for gone in ["<note>", "<task-id>", "toolu_01H", "task-notification"] {
            assert!(!note.text.contains(gone), "{gone} should have been stripped from: {}", note.text);
            assert!(!report.contains(gone), "{gone} should have been stripped from: {report}");
        }
    }

    /// A notification arrives as a plain `user` entry minutes after the call it
    /// answers and anywhere in the file, so the ids are the only thing that can
    /// put it back beside the launch. Stripping them — which is what this used to
    /// do — left every finished async agent reporting from nowhere.
    #[tokio::test]
    async fn a_task_notification_keeps_the_ids_that_say_which_task_it_answers() {
        let notification = [
            "<task-notification>",
            "<task-id>af1c891ac06b96d74</task-id>",
            "<tool-use-id>toolu_013Tm7ZKZMF7gEtEnSjFFvop</tool-use-id>",
            "<agent-id>a6089e8d1c4f5152d</agent-id>",
            "<status>failed</status>",
            r#"<summary>Agent "Photo restoration market research" failed</summary>"#,
            "<result>| a | b |\n| - | - |\n| 1 | 2 |</result>",
            "</task-notification>",
        ]
        .join("\n");
        let entry = serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": notification }] },
        });
        let (dir, path) = write_jsonl(&[&entry.to_string()]);

        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let note = items.iter().find(|item| item.background == Some(true)).expect("the notification");
        assert_eq!(note.task_id.as_deref(), Some("af1c891ac06b96d74"));
        assert_eq!(
            note.task_tool_use_id.as_deref(),
            Some("toolu_013Tm7ZKZMF7gEtEnSjFFvop"),
            "the join key back to the launching tool_use"
        );
        assert_eq!(note.task_agent_id.as_deref(), Some("a6089e8d1c4f5152d"));
        assert_eq!(note.task_status.as_deref(), Some("failed"));
        assert_eq!(note.text.lines().count(), 1, "the row itself stays one line: {}", note.text);
        assert!(note.detail.0.as_deref().expect("the report").contains("| 1 | 2 |"));
    }

    /// A notification the CLI wrote with no `tool-use-id` — the "no completion
    /// record was found for the previous session" shape — is still an item, and
    /// still says which task it is about.
    #[tokio::test]
    async fn a_notification_without_a_tool_use_id_is_still_attributed() {
        let notification = [
            "<task-notification>",
            "<task-id>aa5e5d55f4fd041a6</task-id>",
            "<status>stopped</status>",
            "<summary>No completion record was found for background agent \"Build the page\".</summary>",
            "</task-notification>",
        ]
        .join("\n");
        let entry = serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": notification }] },
        });
        let (dir, path) = write_jsonl(&[&entry.to_string()]);

        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let note = items.iter().find(|item| item.background == Some(true)).expect("the notification");
        assert_eq!(note.task_id.as_deref(), Some("aa5e5d55f4fd041a6"));
        assert_eq!(note.task_tool_use_id, None, "the CLI wrote none, and none is invented");
        assert_eq!(note.task_status.as_deref(), Some("stopped"));
        assert!(note.text.contains("stopped"), "a status that is not `completed` shows: {}", note.text);
        assert_eq!(note.detail.0, None, "there was no report to fold");
    }

    /// One `Edit` call and its result, as a real transcript writes the pair.
    fn edit_pair(tool_use_result: Value) -> Vec<String> {
        let call = serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": "toolu_1", "name": "Edit", "input": {"file_path": "/w/a.md"}}]},
        });
        let mut result = serde_json::json!({
            "type": "user",
            "timestamp": "2026-08-27T10:00:00Z",
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"}]},
        });
        result["toolUseResult"] = tool_use_result;
        vec![call.to_string(), result.to_string()]
    }

    async fn parse(lines: &[String]) -> Vec<TranscriptItem> {
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let (dir, path) = write_jsonl(&refs);
        parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse")
    }

    /// The diff lives on the *entry*, beside `message`, not inside the result
    /// block — which is why it was invisible until the parser looked there.
    #[tokio::test]
    async fn an_edit_result_carries_the_diff_hunks_the_cli_recorded() {
        let items = parse(&edit_pair(serde_json::json!({
            "filePath": "/w/a.md",
            "oldString": "before",
            "newString": "after",
            "userModified": false,
            "structuredPatch": [{
                "oldStart": 12, "oldLines": 3, "newStart": 12, "newLines": 4,
                "lines": [" context", "-before", "+after", "+added"],
            }],
        })))
        .await;

        let result = items.iter().find(|item| item.kind == ItemKind::ToolResult).expect("the result item");
        let hunks = result.structured_patch.as_ref().expect("the hunks");
        assert_eq!(hunks.len(), 1);
        assert_eq!(
            (hunks[0].old_start, hunks[0].old_lines, hunks[0].new_start, hunks[0].new_lines),
            (12, 3, 12, 4)
        );
        assert_eq!(hunks[0].lines, [" context", "-before", "+after", "+added"]);
    }

    /// `toolUseResult` describes the entry, so an entry carrying two results
    /// gives no way to say which one it belongs to. Better none than the wrong one.
    #[tokio::test]
    async fn a_diff_on_an_entry_with_two_results_is_dropped() {
        let call = serde_json::json!({
            "type": "assistant",
            "message": {"content": [
                {"type": "tool_use", "id": "toolu_1", "name": "Edit", "input": {}},
                {"type": "tool_use", "id": "toolu_2", "name": "Edit", "input": {}},
            ]},
        });
        let results = serde_json::json!({
            "type": "user",
            "message": {"content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"},
                {"type": "tool_result", "tool_use_id": "toolu_2", "content": "ok"},
            ]},
            "toolUseResult": {
                "structuredPatch": [{"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1, "lines": ["-a", "+b"]}],
            },
        });
        let items = parse(&[call.to_string(), results.to_string()]).await;

        let results: Vec<&TranscriptItem> = items.iter().filter(|item| item.kind == ItemKind::ToolResult).collect();
        assert_eq!(results.len(), 2);
        for result in results {
            assert!(result.structured_patch.is_none(), "an ambiguous diff is not guessed at");
        }
    }

    /// A `Write` that creates a file records an empty patch: nothing to render,
    /// so nothing is carried.
    #[tokio::test]
    async fn an_empty_patch_is_no_patch() {
        let items = parse(&edit_pair(serde_json::json!({
            "type": "create",
            "filePath": "/w/new.md",
            "structuredPatch": [],
        })))
        .await;
        let result = items.iter().find(|item| item.kind == ItemKind::ToolResult).expect("the result item");
        assert!(result.structured_patch.is_none());
    }

    /// Both halves stay in the stream — the renderer pairs them by id. Deleting
    /// the result would shift every later index and invalidate the page and
    /// signature the client is already holding.
    #[tokio::test]
    async fn a_result_names_the_call_it_answers_and_neither_item_is_removed() {
        let items = parse(&edit_pair(Value::Null)).await;
        assert_eq!(items.len(), 2, "the call and its result are both still there");

        let call = &items[0];
        let result = &items[1];
        assert_eq!(call.tool_use_id.as_deref(), Some("toolu_1"));
        assert_eq!(call.result_of, None, "a call answers nothing");
        assert_eq!(result.result_of.as_deref(), Some("toolu_1"));
        assert_eq!(result.tool_use_id, None, "a result is not itself a call");
    }

    #[tokio::test]
    async fn a_non_completed_status_is_surfaced_next_to_the_summary() {
        let notification = [
            "<task-notification>",
            "<status>failed</status>",
            "<summary>Agent build finished</summary>",
            "<result>boom</result>",
            "</task-notification>",
        ]
        .join("\n");
        let entry = serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": notification }] },
        });
        let (dir, path) = write_jsonl(&[&entry.to_string()]);

        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let note = items.iter().find(|item| item.background == Some(true)).expect("the notification");
        let headline = note.text.lines().next().expect("a headline");
        assert!(headline.contains("Agent build finished · failed"), "got: {headline}");
    }

    /// A `Read` of an image answers with base64 the transcript cannot carry, so
    /// the row offers the file the call named instead — which is the one thing
    /// `/api/fs/download` can actually serve.
    #[tokio::test]
    async fn an_image_result_offers_the_file_its_call_named() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        let shot = dir.path().join("shot.png");
        let image = serde_json::json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}});
        let lines = [
            serde_json::json!({
                "type": "assistant",
                "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": shot.to_string_lossy()}}]},
            }),
            serde_json::json!({
                "type": "user",
                "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": [image.clone(), image.clone()]}]},
            }),
            // Outside the home directory: the download route would refuse it, so
            // no chip is offered and the `[N image]` line is all that is left.
            serde_json::json!({
                "type": "assistant",
                "message": {"content": [{"type": "tool_use", "id": "t2", "name": "Read", "input": {"file_path": "/etc/elsewhere.png"}}]},
            }),
            serde_json::json!({
                "type": "user",
                "message": {"content": [{"type": "tool_result", "tool_use_id": "t2", "content": [image.clone()]}]},
            }),
            // A `Read` of a PDF answers with image blocks too — it rasterises
            // the pages — but the path on the call is the `.pdf`, and an `<img>`
            // pointed at one draws a broken-image icon. Worse than the `[N
            // images]` line it would replace, so no chip is offered.
            serde_json::json!({
                "type": "assistant",
                "message": {"content": [{"type": "tool_use", "id": "t3", "name": "Read", "input": {"file_path": dir.path().join("paper.pdf").to_string_lossy()}}]},
            }),
            serde_json::json!({
                "type": "user",
                "message": {"content": [{"type": "tool_result", "tool_use_id": "t3", "content": [image.clone(), image]}]},
            }),
        ];
        let mut file = std::fs::File::create(&path).expect("create");
        for line in &lines {
            writeln!(file, "{line}").expect("write");
        }
        drop(file);

        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let results: Vec<&TranscriptItem> = items.iter().filter(|item| item.kind == ItemKind::ToolResult).collect();
        assert_eq!(
            results[0].images.as_deref(),
            Some([shot.to_string_lossy().into_owned()].as_slice()),
            "two image blocks off one file are one thumbnail"
        );
        assert!(
            results[0].detail.0.as_deref().unwrap_or_default().contains("[2 images]"),
            "the count survives as the fallback line"
        );
        assert_eq!(results[1].images, None, "a file the download route refuses is not offered");
        assert_eq!(results[2].images, None, "a rasterised PDF is not a picture an <img> can draw");
        assert!(
            results[2].detail.0.as_deref().unwrap_or_default().contains("[2 images]"),
            "and the count it falls back to is still there"
        );
        assert!(
            !items
                .iter()
                .any(|item| item.text.contains("AAAA") || item.detail.0.as_deref().unwrap_or_default().contains("AAAA")),
            "the base64 never reaches the wire"
        );
    }

    /// Write the sidecar files a spawned agent leaves beside a session.
    fn write_agent(session: &Path, agent_id: &str, meta: Value, lines: &[&str]) {
        let dir = subagent_dir(session);
        std::fs::create_dir_all(&dir).expect("subagents dir");
        if !meta.is_null() {
            std::fs::write(dir.join(format!("agent-{agent_id}.meta.json")), meta.to_string()).expect("meta");
        }
        std::fs::write(dir.join(format!("agent-{agent_id}.jsonl")), format!("{}\n", lines.join("\n"))).expect("agent transcript");
    }

    /// The launch is tagged and so is the verdict.
    ///
    /// An untagged `tool_result` is an anonymous row that the renderer folds
    /// into whatever step group runs next, so the *end* of a delegated job — the
    /// one line saying how it went — had no marker while its start had one.
    #[tokio::test]
    async fn a_subagents_result_carries_the_same_agent_mark_as_its_call() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Task","input":{"description":"explore"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"done"}]}}"#,
        ]);
        write_agent(
            &path,
            "abc",
            serde_json::json!({"toolUseId": "toolu_1", "agentType": "Explore", "spawnDepth": 1}),
            &[r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"found it"}]}}"#],
        );

        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let call = items.iter().find(|item| item.kind == ItemKind::ToolUse).expect("the call");
        let result = items.iter().find(|item| item.kind == ItemKind::ToolResult).expect("the result");
        assert_eq!(call.agent.as_deref(), Some("abc"));
        assert_eq!(result.agent.as_deref(), Some("abc"), "the verdict is the subagent's too");
    }

    /// A workflow's agent is filed under `subagents/workflows/`, and its meta
    /// still names the `Task` call that spawned it. The call has to carry the
    /// mark, or the work behind it has no entry point from the session.
    #[tokio::test]
    async fn a_workflow_agents_call_is_tagged_from_its_nested_meta() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_wf","name":"Task","input":{"description":"explore"}}]}}"#,
        ]);
        let nested = subagent_dir(&path).join("workflows");
        std::fs::create_dir_all(&nested).expect("workflows dir");
        std::fs::write(
            nested.join("agent-wf1.meta.json"),
            serde_json::json!({"toolUseId": "toolu_wf", "agentType": "Explore", "spawnDepth": 1}).to_string(),
        )
        .expect("meta");
        std::fs::write(
            nested.join("agent-wf1.jsonl"),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"found it\"}]}}\n",
        )
        .expect("transcript");

        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        let call = items.iter().find(|item| item.kind == ItemKind::ToolUse).expect("the call");
        assert_eq!(call.agent.as_deref(), Some("wf1"), "the nested meta tags the call that spawned it");
    }

    /// A dangling `agent-*.jsonl` link names no transcript. Answering with its
    /// path would serve an empty transcript where the route must say 404.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_broken_agent_link_is_not_a_transcript() {
        let (dir, path) = write_jsonl(&[]);
        let agents = subagent_dir(&path);
        std::fs::create_dir_all(&agents).expect("subagents dir");
        std::os::unix::fs::symlink(agents.join("missing.jsonl"), agents.join("agent-gone.jsonl")).expect("symlink");

        assert!(
            find_subagent_file(&path, "gone").await.is_none(),
            "a link whose target is absent is not an agent transcript"
        );
        let listed = list_session_agents(&path).await;
        let entry = listed.iter().find(|agent| agent.agent_id == "gone").expect("the entry is listed");
        assert!(entry.has_transcript);
        assert_eq!(
            entry.bytes,
            agents.join("missing.jsonl").as_os_str().len() as u64,
            "the link's own size, as the directory listing reports it"
        );
        let _ = dir;
    }

    /// A grandchild's `toolUseId` names a call in its *parent agent's*
    /// transcript, so the main file can never resolve it. Reading that parent's
    /// transcript is where it has to be tagged, or 116 agents in one recorded
    /// session have no entry point anywhere.
    #[tokio::test]
    async fn a_grandchild_is_tagged_inside_the_agent_that_spawned_it() {
        let (dir, path) = write_jsonl(&[r#"{"type":"assistant","message":{"content":[{"type":"text","text":"delegating"}]}}"#]);
        write_agent(
            &path,
            "parent",
            serde_json::json!({"agentType": "general-purpose", "spawnDepth": 1}),
            &[
                r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"tool_use","id":"toolu_deep","name":"Task","input":{"description":"verify"}}]}}"#,
            ],
        );
        write_agent(
            &path,
            "child",
            serde_json::json!({"toolUseId": "toolu_deep", "parentAgentId": "parent", "agentType": "general-purpose", "spawnDepth": 2}),
            &[r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"verified"}]}}"#],
        );

        let paths = droppen_instance::paths::Paths::new(dir.path().to_path_buf());
        let parent = parse_claude_transcript(&paths, &subagent_path(&path, "parent"), true)
            .await
            .expect("parse");
        let call = parent.iter().find(|item| item.kind == ItemKind::ToolUse).expect("the deep call");
        assert_eq!(call.agent.as_deref(), Some("child"), "the drill-down continues past depth 1");

        let main = parse_claude_transcript(&paths, &path, false).await.expect("parse");
        assert!(
            main.iter().all(|item| item.agent.is_none()),
            "the grandchild's id belongs to its parent's transcript, not this one"
        );
    }

    /// Everything on disk is listed, whether or not the transcript can point at
    /// it: a Skill-spawned agent has no `toolUseId` at all and a grandchild's
    /// names a call in another file, and both used to be invisible.
    #[tokio::test]
    async fn every_agent_on_disk_is_listed_even_when_nothing_can_anchor_it() {
        let (_dir, path) = write_jsonl(&[r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#]);
        write_agent(&path, "anchored", serde_json::json!({"toolUseId": "toolu_1", "spawnDepth": 1}), &["{}"]);
        write_agent(
            &path,
            "skill",
            serde_json::json!({"agentType": "general-purpose", "spawnDepth": 1}),
            &["{}"],
        );
        write_agent(
            &path,
            "deep",
            serde_json::json!({"toolUseId": "toolu_deep", "parentAgentId": "skill", "spawnDepth": 2}),
            &["{}"],
        );
        // A transcript with no meta beside it at all, and one filed a directory down.
        let nested = subagent_dir(&path).join("workflows");
        std::fs::create_dir_all(&nested).expect("workflows dir");
        std::fs::write(nested.join("agent-flow.jsonl"), "{}\n").expect("nested transcript");
        std::fs::write(subagent_dir(&path).join("agent-orphan.jsonl"), "{}\n").expect("orphan transcript");

        let agents = list_session_agents(&path).await;
        let ids: std::collections::HashSet<&str> = agents.iter().map(|agent| agent.agent_id.as_str()).collect();
        assert_eq!(
            ids,
            std::collections::HashSet::from(["anchored", "skill", "deep", "orphan", "flow"]),
            "including the one under `workflows/` and the one with no meta"
        );
        let deep = agents.iter().find(|agent| agent.agent_id == "deep").expect("the grandchild");
        assert_eq!(deep.spawn_depth, Some(2));
        assert_eq!(deep.parent_agent_id.as_deref(), Some("skill"));
        assert!(agents.iter().all(|agent| agent.has_transcript && agent.bytes > 0));

        assert!(
            find_subagent_file(&path, "flow").await.is_some(),
            "an agent filed under a subdirectory is still reachable"
        );
        assert!(find_subagent_file(&path, "missing").await.is_none());
    }

    /// The CLI stamps a boundary with the moment it decided to compact, which is
    /// minutes before the entry above it; a renderer that groups by time reads
    /// that as the conversation running backwards.
    #[tokio::test]
    async fn a_compact_boundary_never_lands_before_the_item_above_it() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","timestamp":"2026-08-30T07:22:16.000Z","message":{"content":[{"type":"text","text":"before"}]}}"#,
            r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-08-30T07:20:00.853Z","content":"Conversation compacted","compactMetadata":{"trigger":"auto"}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(
            items[1].timestamp.0.as_deref(),
            Some("2026-08-30T07:22:16.000Z"),
            "the boundary is clamped to the entry it follows, not stamped 135s earlier"
        );
    }

    /// `<synthetic>` is the CLI writing in the model's voice — a rate-limit wall,
    /// a "Not logged in". Unmarked, a session limit reads as the agent giving up.
    #[tokio::test]
    async fn a_synthetic_message_is_marked_as_the_clis_own_words() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":"You've hit your session limit"}]}}"#,
            r#"{"type":"assistant","message":{"model":"claude-fable-5","content":[{"type":"text","text":"on it"}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items[0].synthetic, Some(true));
        assert_eq!(items[1].synthetic, None, "the model's own words carry no mark");
        assert_eq!(items[0].model, None, "a CLI notice has no model to attribute it to");
        assert_eq!(items[1].model.as_deref(), Some("claude-fable-5"));
    }

    /// Which model answered is a property of the entry, not of the session: a
    /// rate limit or a fallback moves the conversation elsewhere mid-way and
    /// `cliChoice` then only describes the last turn.
    #[tokio::test]
    async fn every_assistant_item_names_the_model_that_produced_it() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"model":"claude-opus-5","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"first"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"a"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":"and now?"}]}}"#,
            r#"{"type":"assistant","message":{"model":"claude-sonnet-5","content":[{"type":"text","text":"second"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"third"}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 7);
        for item in &items[..3] {
            assert_eq!(item.model.as_deref(), Some("claude-opus-5"), "thinking, text and tool calls alike");
        }
        assert_eq!(items[2].kind, ItemKind::ToolUse);
        assert_eq!(items[3].model, None, "a tool result is the user turn that carries it");
        assert_eq!(items[4].model, None, "nothing the user typed is attributed to a model");
        assert_eq!(
            items[5].model.as_deref(),
            Some("claude-sonnet-5"),
            "a downgrade mid-session relabels only what came after it"
        );
        assert_eq!(items[6].model, None, "an entry that names no model claims none");
    }

    /// A subagent's transcript is a file of its own, read through the same parse:
    /// the child runs on whatever model it was spawned with, which is routinely
    /// not the parent's.
    #[tokio::test]
    async fn a_subagent_transcript_names_its_own_model() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","isSidechain":true,"message":{"model":"claude-haiku-5","content":[{"type":"text","text":"child here"}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, true)
            .await
            .expect("parse");
        assert_eq!(items[0].model.as_deref(), Some("claude-haiku-5"));
    }

    /// One `fallback` block is the entire record of the next hundred answers
    /// coming from another model; the block whitelist used to drop it.
    #[tokio::test]
    async fn a_silent_model_fallback_becomes_a_visible_line() {
        let (dir, path) = write_jsonl(&[
            r#"{"type":"assistant","message":{"model":"claude-opus-4-8","content":[{"type":"fallback","from":{"model":"claude-fable-5"},"to":{"model":"claude-opus-4-8"}}]}}"#,
        ]);
        let items = parse_claude_transcript(&droppen_instance::paths::Paths::new(dir.path().to_path_buf()), &path, false)
            .await
            .expect("parse");
        assert_eq!(items.len(), 1, "the fallback is an item rather than nothing");
        assert_eq!((items[0].role, items[0].kind), (Role::System, ItemKind::Text));
        assert_eq!(items[0].text, "model fallback: claude-fable-5 → claude-opus-4-8");
    }

    /// Coding sessions (outside chats_cwd) deliver native image and PDF blocks
    /// and record them in `chat_deliveries`. Parsing must resolve those rows
    /// for sessions too, strip leading `[Image #N]` markers, merge with any
    /// fallback suffix attachments instead of overwriting, handle attachment-
    /// only turns, and attach delivery metadata only once per user entry.
    #[tokio::test]
    async fn session_native_attachments_resolve_strip_markers_and_merge_fallbacks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = droppen_instance::paths::Paths::new(dir.path().to_path_buf());
        let session_path = dir.path().join("sess-native.jsonl");
        let workdir = dir.path().join("project");
        let png = paths.uploads_dir().join("u1/shot.png").to_string_lossy().into_owned();
        let pdf = paths.uploads_dir().join("u2/spec.pdf").to_string_lossy().into_owned();
        let rs = paths.uploads_dir().join("u3/lib.rs").to_string_lossy().into_owned();
        let hybrid_wire_text = format!("check these{}", droppen_provider::attachment_suffix(&[rs.clone()]));

        // Delivery 1: hybrid turn (native PNG + native PDF + fallback .rs in suffix,
        // joined with the second text block as the parser sees the entry).
        droppen_sessions::chat_delivery::record(
            &paths,
            Source::Claude,
            "sess-native",
            "q-1",
            &format!("{hybrid_wire_text}\nsecond text block"),
            &[png.clone()],
            &[pdf.clone()],
        );
        // Delivery 2: image-only turn with no user text.
        droppen_sessions::chat_delivery::record(
            &paths,
            Source::Claude,
            "sess-native",
            "q-2",
            "",
            &[png.clone()],
            &[],
        );

        let lines = [
            serde_json::json!({
                "type": "user",
                "cwd": workdir.to_string_lossy(),
                "timestamp": "2099-01-01T00:00:01.000Z",
                "message": {
                    "role": "user",
                    "content": [
                        { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AAAA" } },
                        { "type": "document", "source": { "type": "base64", "media_type": "application/pdf", "data": "JVBERg==" } },
                        { "type": "text", "text": format!("[Image #1] {hybrid_wire_text}") },
                        { "type": "text", "text": "second text block" }
                    ]
                }
            }),
            serde_json::json!({
                "type": "user",
                "cwd": workdir.to_string_lossy(),
                "timestamp": "2099-01-01T00:00:02.000Z",
                "message": {
                    "role": "user",
                    "content": [
                        { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AAAA" } }
                    ]
                }
            }),
        ];
        let mut file = std::fs::File::create(&session_path).expect("create");
        for line in &lines {
            writeln!(file, "{line}").expect("write");
        }
        drop(file);

        let items = parse_claude_transcript(&paths, &session_path, false).await.expect("parse");
        assert_eq!(items.len(), 3, "two text blocks from entry 1 + one attachment-only item from entry 2");

        // Entry 1, first text block: marker stripped, native PNG + PDF merged with fallback lib.rs.
        assert_eq!(items[0].text, "check these");
        assert_eq!(items[0].images.as_deref(), Some([png.clone()].as_slice()));
        let file_paths: Vec<&str> = items[0]
            .files
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(file_paths, [pdf.as_str(), rs.as_str()]);

        // Entry 1, second text block: delivery must not be duplicated onto it.
        assert_eq!(items[1].text, "second text block");
        assert_eq!(items[1].images, None);
        assert_eq!(items[1].files, None);

        // Entry 2: image-only user turn emits an item with its thumbnail.
        assert_eq!(items[2].role, Role::User);
        assert_eq!(items[2].text, "");
        assert_eq!(items[2].images.as_deref(), Some([png].as_slice()));
    }
