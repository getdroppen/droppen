    use super::*;
    use std::io::Write;
    use droppen_sessions::mentions::{annotate_mentioned_files, candidate_paths, MAX_FILES_PER_ITEM};

    fn rollout(lines: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("rollout-2026-05-09T16-39-49-11111111-2222-3333-4444-555555555555.jsonl");
        let mut file = std::fs::File::create(&path).expect("create");
        for line in lines {
            writeln!(file, "{line}").expect("write");
        }
        (dir, path)
    }

    #[test]
    fn only_a_rollout_file_name_yields_an_id() {
        assert_eq!(
            id_from_file_name("rollout-2026-05-09T16-39-49-11111111-2222-3333-4444-555555555555.jsonl").as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(
            id_from_file_name("rollout-2026-05-09T16-39-49-11111111-2222-3333-4444-555555555555.jsonl.zst").as_deref(),
            Some("11111111-2222-3333-4444-555555555555"),
            "and the same rollout compressed"
        );
        assert!(id_from_file_name("rollout-2026-05-09.jsonl").is_none());
        assert!(id_from_file_name("11111111-2222-3333-4444-555555555555.jsonl").is_none());
        assert!(id_from_file_name("rollout-2026-05-09T16-39-49-11111111-2222-3333-4444-555555555555.zst").is_none());
    }

    #[tokio::test]
    async fn the_head_gives_a_cwd_and_the_first_real_user_message() {
        let (_dir, path) = rollout(&[
            r#"{"type":"session_meta","payload":{"cwd":"/w","id":"x"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>noise</environment_context>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"real question"}]}}"#,
        ]);
        let meta = file_meta(&path, "abc").await.expect("meta");
        assert_eq!(meta.cwd.as_deref(), Some("/w"));
        assert_eq!(
            meta.title_fallback.as_deref(),
            Some("real question"),
            "a wrapper preamble is never the title"
        );
    }

    /// The shared attachment parser must not slice at byte 2 of a user
    /// message: a leading CJK character or emoji is three or four bytes wide.
    #[tokio::test]
    async fn a_leading_multibyte_message_parses_without_panicking() {
        for text in [
            "所以结论呢我们应该怎么办",
            "😀 emoji first",
            "a你好世界 mixed",
            "日本語のメッセージです、これはテストです",
        ] {
            let line = serde_json::json!({
                "type": "response_item",
                "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]},
            })
            .to_string();
            let (dir, path) = rollout(&[r#"{"type":"session_meta","payload":{"cwd":"/w","id":"x"}}"#, &line]);
            let paths = Paths::new(dir.path().to_path_buf());
            let items = parse_codex_transcript(&paths, &path).await.expect("parse");
            assert!(items.iter().any(|item| item.text == text), "the message survives: {items:?}");
            assert!(items.iter().all(|item| item.files.is_none()));
        }
    }

    /// Opener-heavy text is scanned once, not from every opener.
    #[tokio::test]
    async fn opener_heavy_text_parses_within_a_time_bound() {
        let text = vec!["----- BEGIN ATTACHED FILE: /u/a.txt -----"; 8_000].join("\n");
        assert!(text.len() > 300_000);
        let line = serde_json::json!({
            "type": "response_item",
            "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]},
        })
        .to_string();
        let (dir, path) = rollout(&[r#"{"type":"session_meta","payload":{"cwd":"/w","id":"x"}}"#, &line]);
        let paths = Paths::new(dir.path().to_path_buf());
        let started = std::time::Instant::now();
        let items = parse_codex_transcript(&paths, &path).await.expect("parse");
        assert!(items.iter().any(|item| item.text.starts_with("----- BEGIN ATTACHED FILE:")));
        assert!(items.iter().all(|item| item.files.is_none()));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "300 KB took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn status_comes_from_the_last_meaningful_tail_entry() {
        let (_dir, waiting) = rollout(&[r#"{"type":"event_msg","payload":{"type":"agent_message"}}"#]);
        assert_eq!(codex_status(&waiting, now_ms()).await, SessionStatus::Waiting);

        let (_dir2, running) = rollout(&[
            r#"{"type":"event_msg","payload":{"type":"agent_message"}}"#,
            r#"{"type":"event_msg","payload":{"type":"user_message"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count"}}"#,
        ]);
        assert_eq!(
            codex_status(&running, now_ms()).await,
            SessionStatus::Running,
            "token_count carries no signal, so the user message decides"
        );

        let (_dir3, tool) = rollout(&[r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command"}}"#]);
        assert_eq!(codex_status(&tool, now_ms()).await, SessionStatus::Running);

        let (_dir4, old) = rollout(&[r#"{"type":"event_msg","payload":{"type":"user_message"}}"#]);
        assert_eq!(
            codex_status(&old, now_ms() - ACTIVE_WINDOW_MS - 1).await,
            SessionStatus::Idle,
            "an untouched session is idle whatever its tail says"
        );
    }

    /// Codex has nothing to ask with — approvals are off and every interactive
    /// request its app server makes is refused — so a finished turn is a wait
    /// and never a question.
    #[tokio::test]
    async fn a_finished_codex_turn_waits_but_never_asks() {
        let (_dir, path) = rollout(&[r#"{"type":"event_msg","payload":{"type":"agent_message"}}"#]);
        let meta = FileMeta {
            id: "t".into(),
            file_path: path,
            cwd: None,
            title_fallback: None,
            updated_ms: now_ms(),
            updated_at: String::new(),
            created_at: String::new(),
            size_bytes: 0,
        };
        let summary = with_codex_status(meta_to_summary(&meta, &HashMap::new()), meta.updated_ms).await;
        assert_eq!((summary.status, summary.asking), (SessionStatus::Waiting, false));
    }

    #[tokio::test]
    async fn a_transcript_normalises_messages_reasoning_and_tools() {
        let (dir, path) = rollout(&[
            r#"{"type":"response_item","timestamp":"2026-05-09T16:39:50.000Z","payload":{"type":"message","role":"system","content":[{"text":"instructions"}]}}"#,
            r#"{"type":"response_item","timestamp":"2026-05-09T16:39:51.000Z","payload":{"type":"message","role":"user","content":[{"text":"do it"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"text":"think"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"text":"think harder"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"ls\"}"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","output":"a.txt\nb.txt"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count"}}"#,
        ]);
        let items = parse_codex_transcript(&Paths::new(dir.path().to_path_buf()), &path).await.expect("parse");

        assert_eq!(items.len(), 4, "the system message and the event_msg are not transcript items");
        assert_eq!(items[0].role, Role::User);
        assert_eq!(items[0].text, "do it");
        assert_eq!(items[0].timestamp.as_ref().map(String::as_str), Some("2026-05-09T16:39:51.000Z"));
        assert_eq!(items[1].kind, ItemKind::Thinking);
        assert_eq!(items[1].text, "think harder", "cumulative reasoning replaces its own prefix");
        assert_eq!(items[2].kind, ItemKind::ToolUse);
        assert_eq!(items[2].text, "ls", "a codex command has no description, so the row is the command");
        assert_eq!(items[3].kind, ItemKind::ToolResult);
        assert_eq!(items[3].role, Role::User);
        assert_eq!(items[3].text, "a.txt");
    }

    #[tokio::test]
    async fn an_attachment_suffix_becomes_files_on_the_item() {
        let (dir, path) = rollout(&[
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"look at this\n\n[1 attached file(s) — view with the Read tool:]\n- /tmp/a.png\n"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"new wording\n\n[1 attached file(s):]\n- /tmp/b.txt\n"}]}}"#,
        ]);
        let items = parse_codex_transcript(&Paths::new(dir.path().to_path_buf()), &path).await.expect("parse");
        assert_eq!(items[0].text, "look at this");
        assert_eq!(items[0].images.as_deref(), Some(["/tmp/a.png".to_string()].as_slice()));
        assert_eq!(items[1].text, "new wording");
        assert_eq!(items[1].files.as_deref().unwrap()[0].path, "/tmp/b.txt");
    }

    /// Codex records native image attachments via `event_msg` `user_message`
    /// (`local_images`) alongside `response_item` `input_image` parts, in
    /// either order, and instant chats inline text files via `chat_file_block`.
    #[tokio::test]
    async fn codex_local_images_and_chat_inlines_render_in_transcript() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let chats = droppen_sessions::chats_cwd(&paths);
        let note = paths.uploads_dir().join("u/note.txt").to_string_lossy().into_owned();
        let img1 = paths.uploads_dir().join("u/one.png").to_string_lossy().into_owned();
        let img2 = paths.uploads_dir().join("u/two.png").to_string_lossy().into_owned();
        let img3 = paths.uploads_dir().join("u/three.png").to_string_lossy().into_owned();
        let chat_text = format!("review{}", droppen_sessions::util::chat_file_block(&note, "hello"));
        droppen_sessions::chat_delivery::record(
            &paths,
            Source::Codex,
            "11111111-1111-1111-1111-111111111111",
            "m-1",
            &chat_text,
            &[img3.clone()],
            &[note.clone()],
        );

        let lines = [
            serde_json::json!({
                "type": "session_meta",
                "payload": { "id": "11111111-1111-1111-1111-111111111111", "cwd": chats.to_string_lossy() }
            }),
            // Case 1: event_msg before response_item
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2099-01-01T00:00:01.000Z",
                "payload": { "type": "user_message", "message": "first", "local_images": [img1] }
            }),
            serde_json::json!({
                "type": "response_item",
                "timestamp": "2099-01-01T00:00:01.000Z",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [
                        { "type": "input_text", "text": "first" },
                        { "type": "input_image", "image_url": "data:image/png;base64,AAAA" }
                    ]
                }
            }),
            // Case 2: image-only response_item followed by trailing event_msg
            serde_json::json!({
                "type": "response_item",
                "timestamp": "2099-01-01T00:00:02.000Z",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [
                        { "type": "input_image", "image_url": "data:image/png;base64,BBBB" }
                    ]
                }
            }),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2099-01-01T00:00:02.000Z",
                "payload": { "type": "user_message", "message": "", "local_images": [img2] }
            }),
            // Case 3: chat turn with inlined file block stripped via chat_deliveries
            serde_json::json!({
                "type": "response_item",
                "timestamp": "2099-01-01T00:00:03.000Z",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [
                        { "type": "input_text", "text": chat_text },
                        { "type": "input_image", "image_url": "data:image/png;base64,CCCC" }
                    ]
                }
            }),
        ];
        let path = dir.path().join("rollout-2099-01-01T00-00-00-11111111-1111-1111-1111-111111111111.jsonl");
        let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&path, body).expect("write");

        let items = parse_codex_transcript(&paths, &path).await.expect("parse");
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].text, "first");
        assert_eq!(items[0].images.as_deref(), Some([img1].as_slice()));
        assert_eq!(items[1].text, "");
        assert_eq!(items[1].images.as_deref(), Some([img2].as_slice()));
        assert_eq!(items[2].text, "review");
        assert_eq!(items[2].images.as_deref(), Some([img3].as_slice()));
        assert_eq!(items[2].files.as_deref().unwrap()[0].path, note);
    }

    #[tokio::test]
    async fn the_cli_choice_comes_from_the_newest_turn_context() {
        let (_dir, path) = rollout(&[
            r#"{"type":"turn_context","timestamp":"2026-05-09T16:00:00.000Z","payload":{"model":"gpt-5.4","effort":"low","approval_policy":"never","sandbox_policy":{"type":"read-only"}}}"#,
            r#"{"type":"turn_context","timestamp":"2026-05-09T17:00:00.000Z","payload":{"model":"gpt-5.5","effort":"high","approval_policy":"never","sandbox_policy":{"type":"danger-full-access"}}}"#,
        ]);
        let choice = read_codex_cli_choice(&path).await.expect("choice");
        assert_eq!(choice.model.as_ref().map(String::as_str), Some("gpt-5.5"));
        assert_eq!(choice.effort.as_ref().map(String::as_str), Some("high"));
        assert_eq!(
            choice.permission.as_ref().map(String::as_str),
            Some("full-access"),
            "the sandbox the newest turn ran in"
        );
        assert_eq!(choice.at.as_ref().map(String::as_str), Some("2026-05-09T17:00:00.000Z"));
    }

    /// Codex writes a `turn_context` only as a turn starts, and one turn's
    /// output can run to many MB: the reading goes back as far as it takes.
    #[tokio::test]
    async fn the_cli_choice_is_read_past_a_long_turn() {
        let output = format!(
            r#"{{"type":"response_item","timestamp":"2026-05-09T17:00:01.000Z","payload":{{"type":"function_call_output","output":"{}"}}}}"#,
            "x".repeat(3 * 1024 * 1024)
        );
        let (_dir, path) = rollout(&[
            r#"{"type":"turn_context","timestamp":"2026-05-09T17:00:00.000Z","payload":{"model":"gpt-5.5","effort":"high","approval_policy":"never","sandbox_policy":{"type":"workspace-write"}}}"#,
            &output,
        ]);
        let choice = read_codex_cli_choice(&path).await.expect("choice");
        assert_eq!((choice.model.as_ref().map(String::as_str), choice.effort.as_ref().map(String::as_str)), (Some("gpt-5.5"), Some("high")));
        assert_eq!(choice.permission.as_ref().map(String::as_str), Some("auto"));
    }

    /// Each droppen mode round-trips to the policy codex records for it, and a
    /// turn that would ask for approvals (or ran an envelope droppen does not
    /// map) settles as "no reading" rather than as an older turn's mode.
    #[tokio::test]
    async fn a_turn_that_asked_for_approvals_records_no_permission_reading() {
        for (policy, expected) in [
            (r#"{"type":"workspace-write"}"#, Some("auto")),
            (r#"{"type":"read-only"}"#, Some("read-only")),
            (r#"{"type":"danger-full-access"}"#, Some("full-access")),
            (r#""workspace-write""#, Some("auto")),
            (r#"{"type":"custom"}"#, None),
        ] {
            let payload = format!(r#"{{"model":"gpt-5.5","approval_policy":"never","sandbox_policy":{policy}}}"#);
            let line = format!(r#"{{"type":"turn_context","timestamp":"2026-05-09T17:00:00.000Z","payload":{payload}}}"#);
            let (_dir, path) = rollout(&[&line]);
            let choice = read_codex_cli_choice(&path).await.expect("choice");
            assert_eq!(choice.permission.as_ref().map(String::as_str), expected, "{policy}");
        }

        let (_dir, path) = rollout(&[
            r#"{"type":"turn_context","timestamp":"2026-05-09T16:00:00.000Z","payload":{"model":"gpt-5.4","approval_policy":"never","sandbox_policy":{"type":"read-only"}}}"#,
            r#"{"type":"turn_context","timestamp":"2026-05-09T17:00:00.000Z","payload":{"model":"gpt-5.5","approval_policy":"on-request","sandbox_policy":{"type":"workspace-write"}}}"#,
        ]);
        let choice = read_codex_cli_choice(&path).await.expect("choice");
        assert_eq!(
            choice.permission.as_ref().map(String::as_str),
            None,
            "an interactive session's mode is not proof of what a headless droppen run would do"
        );
    }

    /// Codex names the model once per turn, in the `turn_context` that opens it,
    /// so an item takes the newest one above it — and a downgrade is visible only
    /// as the next `turn_context` saying something else.
    #[tokio::test]
    async fn items_take_the_model_of_the_newest_turn_context_above_them() {
        let (dir, path) = rollout(&[
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"before any turn"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"unattributed"}]}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-5.5","effort":"high"}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"text":"think"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"from the big one"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"ls\"}"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","output":"a.txt"}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-5.5-codex-mini","effort":"low"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"again"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"from the small one"}]}}"#,
        ]);
        let items = parse_codex_transcript(&Paths::new(dir.path().to_path_buf()), &path).await.expect("parse");

        assert_eq!(items.len(), 8, "a turn_context is context, not an item");
        assert_eq!(items[0].model, None, "nothing the user typed is attributed to a model");
        assert_eq!(items[1].model, None, "before the first turn_context the rollout has not said");
        assert_eq!(items[2].kind, ItemKind::Thinking);
        for item in &items[2..5] {
            assert_eq!(item.model.as_deref(), Some("gpt-5.5"), "thinking, text and tool calls alike");
        }
        assert_eq!(items[4].kind, ItemKind::ToolUse);
        assert_eq!(items[5].model, None, "a tool result is not the agent's own item");
        assert_eq!(items[6].model, None);
        assert_eq!(
            items[7].model.as_deref(),
            Some("gpt-5.5-codex-mini"),
            "the later turn_context relabels everything after it"
        );
    }

    #[tokio::test]
    async fn a_traversing_id_never_resolves() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        assert!(find_codex_session(&paths, "../../etc/passwd").await.is_none());
        assert!(find_codex_session(&paths, "").await.is_none());
    }

    /// A thread the user started in their own terminal is nobody's here — and
    /// it is still reached through this server, which is what the row says.
    ///
    /// The other half of `claude::tests::a_discovered_session_is_reachable_...`,
    /// on the CLI where discovery has no root to distinguish "mine" by.
    #[tokio::test]
    async fn a_discovered_thread_names_the_server_it_is_reachable_through() {
        let _guard = droppen_sessions::index::exclusive().await;
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(home.path().to_path_buf(), "alice");

        // No `state_5.sqlite`, so discovery falls back to scanning rollouts —
        // which is the path a fresh machine takes anyway.
        let id = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
        let day = paths.codex_sessions().join("2026").join("09").join("21");
        std::fs::create_dir_all(&day).expect("rollout dir");
        std::fs::write(
            day.join(format!("rollout-2026-09-21T10-00-00-{id}.jsonl")),
            "{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"/w\",\"id\":\"x\"}}\n",
        )
        .expect("rollout");

        let listed = list_codex_sessions(&paths).await;
        let row = listed.iter().find(|row| row.id == id).expect("the thread is listed");
        assert_eq!(row.scope, SessionScope::External, "the user's own thread is not this server's to drive");
        assert_eq!(row.server, "alice", "but this server is where it can be reached");
        let found = find_codex_session(&paths, id).await.expect("the same row, one at a time");
        assert_eq!((found.scope, found.server.as_str()), (SessionScope::External, "alice"));

        // Recorded as this instance's own: the value now comes off the row.
        CodexSessions.record_owned(&paths, id).await.expect("record");
        let mine = find_codex_session(&paths, id).await.expect("the row");
        assert_eq!(mine.scope, SessionScope::Owned);
        assert_eq!(mine.server, "alice");
    }

    /// A rollout head is up to 512 KiB, so this is the read most worth not
    /// repeating after a restart — and the one whose payload has to survive a
    /// serialise/deserialise round trip that nothing else in this file does.
    #[tokio::test]
    async fn a_rollout_read_once_is_not_read_again_after_a_restart() {
        let _guard = droppen_sessions::index::exclusive().await;
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        droppen_sessions::index::install(&paths);

        let id = "durable-index-fixture";
        let (_dir, path) = rollout(&[
            r#"{"type":"session_meta","payload":{"cwd":"/w","id":"x"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"from the rollout"}]}}"#,
        ]);
        let first = file_meta(&path, id).await.expect("meta");
        assert_eq!(first.title_fallback.as_deref(), Some("from the rollout"));

        META_CACHE.clear();
        let index = droppen_sessions::index::open(&paths);
        let metadata = std::fs::metadata(&path).expect("stat");
        let planted = FileMeta {
            title_fallback: Some("read out of the index".to_string()),
            ..first.clone()
        };
        index.remember_summary(Source::Codex, id, droppen_sessions::index::Watermark::of(&path, &metadata), &planted);

        let after = file_meta(&path, id).await.expect("meta");
        assert_eq!(
            after.title_fallback.as_deref(),
            Some("read out of the index"),
            "the head is not parsed again for a rollout that has not moved"
        );
        assert_eq!(after.cwd.as_deref(), Some("/w"), "and the rest of the row round-trips intact");
    }

    /// Codex's own compression, for the tests of what it leaves behind.
    mod compressed_rollouts {
        use super::*;

        const ID: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaab";

        fn text() -> String {
            [
                r#"{"type":"session_meta","timestamp":"2026-05-09T16:39:49.000Z","payload":{"id":"x","cwd":"/w"}}"#,
                r#"{"type":"turn_context","timestamp":"2026-05-09T16:39:50.000Z","payload":{"model":"gpt-5.5","effort":"high"}}"#,
                r#"{"type":"response_item","timestamp":"2026-05-09T16:39:51.000Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"a week ago"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-05-09T16:39:52.000Z","payload":{"type":"reasoning","summary":[{"text":"think"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-05-09T16:39:53.000Z","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"still here"}]}}"#,
            ]
            .join("\n")
                + "\n"
        }

        fn rollout_in(paths: &Paths, id: &str) -> PathBuf {
            let day = paths.codex_sessions().join("2026").join("05").join("09");
            std::fs::create_dir_all(&day).expect("rollout dir");
            day.join(format!("rollout-2026-05-09T16-39-49-{id}.jsonl"))
        }

        /// Compress `plain` as Codex does: `<name>.zst` beside it, with its
        /// mtime, and the plain file deleted.
        fn compress_as_codex(plain: &Path) -> PathBuf {
            let text = std::fs::read(plain).expect("read");
            let mtime = std::fs::metadata(plain).and_then(|metadata| metadata.modified()).expect("mtime");
            let zst = compressed::compressed_path(plain);
            std::fs::write(&zst, compressed::compress(&text)).expect("zst");
            set_mtime(&zst, mtime);
            std::fs::remove_file(plain).expect("rm");
            zst
        }

        /// And back, as Codex does before it appends: the plain file, with the
        /// compressed one's mtime, and the compressed one deleted.
        fn decompress_as_codex(plain: &Path, text: &str) {
            let zst = compressed::compressed_path(plain);
            let mtime = std::fs::metadata(&zst).and_then(|metadata| metadata.modified()).expect("mtime");
            std::fs::write(plain, text).expect("plain");
            set_mtime(plain, mtime);
            std::fs::remove_file(zst).expect("rm");
        }

        fn set_mtime(path: &Path, mtime: std::time::SystemTime) {
            std::fs::File::options()
                .write(true)
                .open(path)
                .and_then(|file| file.set_modified(mtime))
                .expect("mtime");
        }

        /// Codex's thread index, with its spawn edges, and the threads `rows`
        /// (`id`, `source`, nickname, parent): each row names the plain
        /// rollout and goes on naming it.
        fn state_db(paths: &Paths, rows: &[(&str, &str, Option<&str>, Option<&str>)]) {
            let connection = rusqlite::Connection::open(CodexHome::of(paths).state_db()).expect("state db");
            connection
                .execute_batch(
                    "CREATE TABLE threads (
                        id TEXT PRIMARY KEY, title TEXT, first_user_message TEXT, cwd TEXT,
                        git_branch TEXT, updated_at INTEGER, updated_at_ms INTEGER,
                        rollout_path TEXT, archived INTEGER, source TEXT, created_at INTEGER,
                        agent_nickname TEXT, agent_role TEXT
                     );
                     CREATE TABLE thread_spawn_edges (parent_thread_id TEXT NOT NULL, child_thread_id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL);",
                )
                .expect("schema");
            for (id, source, nickname, parent) in rows {
                connection
                    .execute(
                        "INSERT INTO threads VALUES (?1, 'a quiet week', 'a week ago', '/w', 'main', 1778344793, 1778344793000, ?2, 0, ?3, 1778344789, ?4, NULL)",
                        rusqlite::params![id, rollout_in(paths, id).to_string_lossy(), source, nickname],
                    )
                    .expect("thread");
                if let Some(parent) = parent {
                    connection
                        .execute("INSERT INTO thread_spawn_edges VALUES (?1, ?2, 'open')", [parent, id])
                        .expect("edge");
                }
            }
        }

        async fn listed(paths: &Paths, id: &str) -> Option<SessionSummary> {
            list_codex_sessions(paths).await.into_iter().find(|row| row.id == id)
        }

        fn sources() -> droppen_sessions::TranscriptSources {
            let mut sources = droppen_sessions::TranscriptSources::default();
            sources.register(std::sync::Arc::new(CodexSessions));
            sources
        }

        /// The row's transcript as the feed, the history and the cloud copy
        /// read it: its signature, its items and its fingerprint chain, read
        /// anew rather than out of the parse cache.
        async fn read(paths: &Paths, row: &SessionSummary) -> (String, Value, Vec<droppen_sessions::loader::Fp>) {
            let path = Path::new(&row.file_path);
            let sig = droppen_sessions::file_signature(path).await.expect("a signature");
            droppen_sessions::loader::forget_transcript(path);
            let transcript = sources().load(paths, Source::Codex, path, &sig).await;
            let items = serde_json::to_value(transcript.items.as_ref()).expect("json");
            (sig, items, transcript.chain().to_vec())
        }

        /// What the Codex desktop app does to a thread idle for a week: the
        /// rollout becomes `.jsonl.zst`, the plain file is deleted, and the
        /// state database goes on naming the plain one. The thread is still
        /// the same session: the same row (its plain path, the size of its
        /// text), the same signature, the same items and the same fingerprint
        /// chain, so nothing above the readers sees a change, the cloud copy
        /// included. Decompressed and appended to, it reads on; while both
        /// forms are on disk the plain one is read, as Codex reads it.
        #[tokio::test]
        async fn a_rollout_codex_compressed_is_the_same_session() {
            let _guard = droppen_sessions::index::exclusive().await;
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            let plain = rollout_in(&paths, ID);
            std::fs::write(&plain, text()).expect("rollout");
            state_db(&paths, &[(ID, "cli", None, None)]);

            let before = listed(&paths, ID).await.expect("listed");
            let read_before = read(&paths, &before).await;
            assert_eq!(read_before.1.as_array().map(Vec::len), Some(3), "{}", read_before.1);

            compress_as_codex(&plain);
            let row = listed(&paths, ID).await.expect("a compressed thread is still listed");
            assert_eq!(
                row.file_path,
                plain.to_string_lossy(),
                "the row names the plain file, as the database does"
            );
            assert_eq!(row.size_bytes, text().len() as u64, "the size of the text, not of its compressed form");
            assert_eq!(
                serde_json::to_value(&row).expect("json"),
                serde_json::to_value(&before).expect("json"),
                "the same row"
            );
            assert_eq!(read(&paths, &row).await, read_before, "the same signature, items and chain");
            let found = find_codex_session(&paths, ID).await.expect("and it opens by its id");
            assert_eq!(found.file_path, row.file_path);
            let choice = read_codex_cli_choice(&plain).await.expect("a choice");
            assert_eq!(choice.model.0.as_deref(), Some("gpt-5.5"), "the tail is decoded too");

            // Codex decompresses before it appends: still the same session.
            decompress_as_codex(&plain, &text());
            assert_eq!(read(&paths, &listed(&paths, ID).await.expect("listed")).await, read_before);
            let appended = r#"{"type":"response_item","timestamp":"2026-05-17T09:00:00.000Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"back again"}]}}"#;
            std::fs::write(&plain, format!("{}{appended}\n", text())).expect("appended");
            let (_, items, chain) = read(&paths, &listed(&paths, ID).await.expect("listed")).await;
            assert_eq!(
                items.as_array().and_then(|items| items.last()).map(|item| &item["text"]),
                Some(&Value::from("back again"))
            );
            assert_eq!(chain[..read_before.2.len()], read_before.2[..], "the chain grows from where it was");

            // Mid-way through either, both forms are on disk: the plain one is read.
            std::fs::write(compressed::compressed_path(&plain), compressed::compress(text().as_bytes())).expect("zst");
            let (_, items, _) = read(&paths, &listed(&paths, ID).await.expect("listed")).await;
            assert_eq!(items.as_array().map(Vec::len), Some(4));
            std::fs::remove_file(&plain).expect("rm");
            std::fs::remove_file(compressed::compressed_path(&plain)).expect("rm");
            assert!(listed(&paths, ID).await.is_none(), "with neither, the thread is not offered");
            assert!(find_codex_session(&paths, ID).await.is_none());
        }

        /// Subagent threads Codex compressed are still in their parent's tree,
        /// still say how their last turn ended, and still open by their id.
        /// How it ended is read once per file: more of them than the decoded
        /// tails kept, made unreadable at the same length and mtime between
        /// two passes, still answer from what the first pass read.
        #[tokio::test]
        async fn compressed_subagents_stay_in_the_tree_and_open() {
            let _guard = droppen_sessions::index::exclusive().await;
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            let failed = r#"{"type":"event_msg","timestamp":"2026-05-09T16:40:00.000Z","payload":{"type":"error","message":"boom"}}"#;
            let children: Vec<String> = (0..6).map(|n| format!("cccccccc-1111-4111-8111-cccccccccc{n:02}")).collect();
            std::fs::write(rollout_in(&paths, ID), text()).expect("parent");
            let spawned = format!(r#"{{"subagent":{{"thread_spawn":{{"parent_thread_id":"{ID}","depth":1}}}}}}"#);
            let mut rows = vec![(ID, "cli", None, None)];
            for child in &children {
                std::fs::write(rollout_in(&paths, child), format!("{}{failed}\n", text())).expect("child");
                compress_as_codex(&rollout_in(&paths, child));
                rows.push((child.as_str(), spawned.as_str(), Some("Turing"), Some(ID)));
            }
            state_db(&paths, &rows);

            async fn tree(paths: &Paths) -> Vec<(String, SessionChildStatus)> {
                let mut parent = listed(paths, ID).await.expect("the parent");
                droppen_sessions::Transcripts::children(&CodexSessions, paths, vec![&mut parent], &BTreeMap::new()).await;
                let mut tree: Vec<_> = parent.children.into_iter().map(|child| (child.id, child.status)).collect();
                tree.sort_by(|a, b| a.0.cmp(&b.0));
                tree
            }
            let expected: Vec<_> = children.iter().map(|child| (child.clone(), SessionChildStatus::Failed)).collect();
            assert_eq!(tree(&paths).await, expected, "each compressed subagent, and how it ended");

            let child = find_codex_session(&paths, &children[0])
                .await
                .expect("a compressed subagent opens by its id");
            assert_eq!(child.parent_id.0.as_deref(), Some(ID));
            assert_eq!(child.file_path, rollout_in(&paths, &children[0]).to_string_lossy());

            for child in &children {
                let zst = compressed::compressed_path(&rollout_in(&paths, child));
                let metadata = std::fs::metadata(&zst).expect("stat");
                std::fs::write(&zst, vec![0u8; metadata.len() as usize]).expect("unreadable");
                set_mtime(&zst, metadata.modified().expect("mtime"));
            }
            assert_eq!(tree(&paths).await, expected, "not read again");
        }

        /// Five or more open views on different compressed rollouts exceed the
        /// 4-entry decoded-tail LRU in `compressed.rs`; caching the derived
        /// model choice and context usage per `(path, mtime, len)` keeps every
        /// subsequent 2 s poll from re-decoding any of them.
        #[tokio::test]
        async fn five_or_more_compressed_threads_do_not_redecode_on_poll() {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            let files: Vec<(String, PathBuf)> = (1..=6)
                .map(|n| {
                    let id = format!("cccccccc-000{n}-4000-8000-00000000000{n}");
                    let plain = rollout_in(&paths, &id);
                    let body = format!(
                        concat!(
                            r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"/tmp"}}}}"#, "\n",
                            r#"{{"type":"turn_context","payload":{{"model":"gpt-5.{n}","effort":"high","approval_policy":"never","sandbox_policy":{{"type":"workspace-write"}}}}}}"#, "\n",
                            r#"{{"type":"event_msg","payload":{{"type":"token_count","info":{{"model_context_window":200000,"last_token_usage":{{"input_tokens":{tokens}}}}}}}}}"#, "\n",
                        ),
                        id = id,
                        n = n,
                        tokens = n * 1000,
                    );
                    std::fs::write(&plain, body).expect("rollout");
                    compress_as_codex(&plain);
                    (format!("gpt-5.{n}"), plain)
                })
                .collect();

            for (idx, (model, plain)) in files.iter().enumerate() {
                let choice = read_codex_cli_choice(plain).await.expect("choice");
                assert_eq!(choice.model.0.as_deref(), Some(model.as_str()));
                let usage = read_codex_context(plain).await.expect("context");
                assert_eq!(usage.tokens, (idx as u64 + 1) * 1000);
            }

            // Overwrite every `.jsonl.zst` with unreadable bytes of the exact
            // same length and mtime: any cache miss would fail to decode.
            for (_, plain) in &files {
                let zst = compressed::compressed_path(plain);
                let metadata = std::fs::metadata(&zst).expect("stat");
                std::fs::write(&zst, vec![0u8; metadata.len() as usize]).expect("corrupt");
                set_mtime(&zst, metadata.modified().expect("mtime"));
            }

            for _ in 0..2 {
                for (idx, (model, plain)) in files.iter().enumerate() {
                    let choice = read_codex_cli_choice(plain).await.expect("cached choice");
                    assert_eq!(choice.model.0.as_deref(), Some(model.as_str()));
                    let usage = read_codex_context(plain).await.expect("cached context");
                    assert_eq!(usage.tokens, (idx as u64 + 1) * 1000);
                }
            }

            // Restoring a plain rollout invalidates the cache immediately.
            let (_, first) = &files[0];
            std::fs::write(
                first,
                concat!(
                    r#"{"type":"turn_context","payload":{"model":"gpt-5.9","effort":"medium","approval_policy":"never","sandbox_policy":{"type":"read-only"}}}"#,
                    "\n",
                    r#"{"type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":200000,"last_token_usage":{"input_tokens":9999}}}}"#,
                    "\n",
                ),
            )
            .expect("restored plain");
            assert_eq!(read_codex_cli_choice(first).await.and_then(|c| c.model.0).as_deref(), Some("gpt-5.9"));
            assert_eq!(read_codex_context(first).await.map(|u| u.tokens), Some(9999));
        }

        /// After a restart (empty in-memory `FAILED` cache), the first relist
        /// reads each compressed subagent's `failed` flag from `index.db`
        /// instead of decoding every compressed subagent rollout again, and
        /// invalidates the durable entry once the rollout changes on disk.
        #[tokio::test]
        async fn compressed_subagent_failed_flag_survives_restart_via_index() {
            let _guard = droppen_sessions::index::exclusive().await;
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            std::fs::write(rollout_in(&paths, ID), text()).expect("parent");
            compress_as_codex(&rollout_in(&paths, ID));

            let failed_id = "dddddddd-0001-4000-8000-000000000001";
            let ok_id = "dddddddd-0002-4000-8000-000000000002";
            let failed_line = r#"{"type":"event_msg","payload":{"type":"turn_aborted"}}"#;
            let ok_line = r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#;
            let spawned = format!(r#"{{"subagent":{{"thread_spawn":{{"parent_thread_id":"{ID}","depth":1}}}}}}"#);

            std::fs::write(rollout_in(&paths, failed_id), format!("{}{failed_line}\n", text())).expect("failed child");
            compress_as_codex(&rollout_in(&paths, failed_id));
            std::fs::write(rollout_in(&paths, ok_id), format!("{}{ok_line}\n", text())).expect("ok child");
            compress_as_codex(&rollout_in(&paths, ok_id));
            state_db(
                &paths,
                &[
                    (ID, "cli", None, None),
                    (failed_id, spawned.as_str(), Some("Ada"), Some(ID)),
                    (ok_id, spawned.as_str(), Some("Grace"), Some(ID)),
                ],
            );

            async fn tree(paths: &Paths) -> Vec<(String, SessionChildStatus)> {
                let mut parent = listed(paths, ID).await.expect("the parent");
                droppen_sessions::Transcripts::children(&CodexSessions, paths, vec![&mut parent], &BTreeMap::new()).await;
                let mut tree: Vec<_> = parent.children.into_iter().map(|child| (child.id, child.status)).collect();
                tree.sort_by(|a, b| a.0.cmp(&b.0));
                tree
            }

            let expected = vec![
                (failed_id.to_string(), SessionChildStatus::Failed),
                (ok_id.to_string(), SessionChildStatus::Done),
            ];
            assert_eq!(tree(&paths).await, expected, "initial list records durable flags");

            // Simulate a process restart: wipe the in-memory near tier and make
            // both compressed files unreadable at the same length & mtime.
            FAILED.clear();
            for child in [failed_id, ok_id] {
                let zst = compressed::compressed_path(&rollout_in(&paths, child));
                let metadata = std::fs::metadata(&zst).expect("stat");
                std::fs::write(&zst, vec![0u8; metadata.len() as usize]).expect("unreadable");
                set_mtime(&zst, metadata.modified().expect("mtime"));
            }

            assert_eq!(tree(&paths).await, expected, "first relist after restart hits index.db without decoding");

            // Restoring a plain rollout with a completed turn invalidates the
            // cached failure immediately.
            std::fs::write(rollout_in(&paths, failed_id), format!("{}{ok_line}\n", text())).expect("recovered");
            assert_eq!(
                tree(&paths).await,
                vec![
                    (failed_id.to_string(), SessionChildStatus::Done),
                    (ok_id.to_string(), SessionChildStatus::Done),
                ]
            );
        }

        /// Without the database the rollouts are walked: a compressed one is a
        /// thread like any other, named by its plain path; one whose plain file
        /// is there too is one thread; and each counts once in the usage.
        #[tokio::test]
        async fn the_scan_finds_a_compressed_rollout_once() {
            let _guard = droppen_sessions::index::exclusive().await;
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            let only_compressed = rollout_in(&paths, ID);
            std::fs::write(&only_compressed, text()).expect("rollout");
            compress_as_codex(&only_compressed);
            let both = "bbbbbbbb-1111-4111-8111-bbbbbbbbbbbb";
            let both = (rollout_in(&paths, both), both);
            std::fs::write(&both.0, text()).expect("rollout");
            std::fs::write(compressed::compressed_path(&both.0), compressed::compress(text().as_bytes())).expect("zst");

            let rows = list_codex_sessions(&paths).await;
            assert_eq!(rows.len(), 2, "one row per thread: {rows:?}");
            let row = rows.iter().find(|row| row.id == ID).expect("the compressed thread");
            assert_eq!(row.file_path, only_compressed.to_string_lossy());
            assert_eq!(row.title, "a week ago", "titled from its decoded head");
            assert_eq!(row.size_bytes, text().len() as u64);
            let found = find_codex_session(&paths, ID).await.expect("found by id");
            assert_eq!(found.file_path, row.file_path);
            let row = rows.iter().find(|row| row.id == both.1).expect("the other");
            assert_eq!(row.file_path, both.0.to_string_lossy());

            let ids = rollout_ids(&paths).await.expect("a corpus");
            assert_eq!(ids, HashSet::from([ID.to_string(), both.1.to_string()]));
            let usage = droppen_sessions::Transcripts::usage_files(&CodexSessions, &paths, 0.0).await;
            let mut usage: Vec<PathBuf> = usage.into_iter().map(|file| file.path).collect();
            usage.sort();
            let mut expected = vec![only_compressed, both.0];
            expected.sort();
            assert_eq!(usage, expected, "each rollout's usage counted once, by its plain path");
        }

        /// A symlinked rollout counts toward the usage, as it always has.
        #[cfg(unix)]
        #[tokio::test]
        async fn a_symlinked_rollout_still_counts_toward_the_usage() {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            let elsewhere = home.path().join("kept-elsewhere.jsonl");
            std::fs::write(&elsewhere, text()).expect("rollout");
            let link = rollout_in(&paths, ID);
            std::os::unix::fs::symlink(&elsewhere, &link).expect("symlink");
            let usage = droppen_sessions::Transcripts::usage_files(&CodexSessions, &paths, 0.0).await;
            assert_eq!(usage.into_iter().map(|file| file.path).collect::<Vec<_>>(), vec![link]);
        }
    }

    /// What Codex says to the user: the speech the attention clock, the unread
    /// count and the push read out of its rollouts ([`Transcripts::spoken_texts`]).
    /// The sessions core's own tests read a stand-in; these pin Codex's rules.
    mod speech {
        use super::*;
        use droppen_sessions::attention::derive::{echo, spoken, AssistantEcho};
        use droppen_sessions::attention::unread::{refresh, Ledger};
        use droppen_sessions::util::try_parse;
        use droppen_sessions::Transcripts;

        const FALLBACK: &str = "2026-01-01T09:59:59.000Z";

        fn codex_echo(tail: &[String]) -> Option<AssistantEcho> {
            echo(&CodexSessions, tail)
        }

        fn lines(raw: &[&str]) -> Vec<String> {
            raw.iter().map(|l| (*l).to_string()).collect()
        }

        fn at(n: u32) -> String {
            format!("2026-01-01T10:{:02}:{:02}.000Z", n / 60, n % 60)
        }

        fn write(dir: &Path, lines: &[String]) -> std::path::PathBuf {
            let path = dir.join("t.jsonl");
            let mut body = lines.join("\n");
            body.push('\n');
            std::fs::write(&path, body).expect("write");
            path
        }

        fn size(path: &Path) -> u64 {
            std::fs::metadata(path).expect("stat").len()
        }

        async fn ledger(reader: &dyn Transcripts, path: &Path, read_at: Option<&str>) -> Ledger {
            refresh(reader, path, None, size(path), read_at, FALLBACK).await.expect("a ledger")
        }

        #[test]
        fn a_transcript_with_no_assistant_text_has_no_clock() {
            let tail = lines(&[r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"text","text":"go"}]}}"#]);
            assert_eq!(codex_echo(&tail), None);
        }

        /// A codex wrapper is instructions, for the echo as for the count.
        #[test]
        fn a_codex_wrapper_is_not_speech_for_either_reader() {
            let tail = lines(&[
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:01.000Z","payload":{"type":"message","role":"assistant","content":[{"text":"real"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:02.000Z","payload":{"type":"message","role":"assistant","content":[{"text":"<environment_context>x</environment_context>"}]}}"#,
            ]);
            assert_eq!(codex_echo(&tail).expect("an echo").text, "real");
            assert_eq!(spoken(&CodexSessions, &try_parse(&tail[1]).expect("parses")), None);
        }

        #[test]
        fn codex_reads_assistant_messages_and_ignores_the_rest() {
            let tail = lines(&[
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:01.000Z","payload":{"type":"message","role":"assistant","content":[{"text":"the answer"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:02.000Z","payload":{"type":"reasoning","summary":[{"text":"thinking"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:03.000Z","payload":{"type":"function_call","name":"exec_command","arguments":"{}"}}"#,
                r#"{"type":"event_msg","timestamp":"2026-01-01T00:00:04.000Z","payload":{"type":"token_count"}}"#,
            ]);
            let echo = codex_echo(&tail).expect("an echo");
            assert_eq!(echo.at.as_deref(), Some("2026-01-01T00:00:01.000Z"));
            assert_eq!(echo.text, "the answer");
        }

        #[test]
        fn a_codex_user_message_is_not_the_assistant() {
            let tail = lines(&[
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:01.000Z","payload":{"type":"message","role":"assistant","content":[{"text":"mine"}]}}"#,
                r#"{"type":"response_item","timestamp":"2026-01-01T00:00:02.000Z","payload":{"type":"message","role":"user","content":[{"text":"yours"}]}}"#,
            ]);
            assert_eq!(codex_echo(&tail).expect("an echo").text, "mine");
        }


        #[tokio::test]
        async fn codex_counts_assistant_text_parts_only() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = write(
                dir.path(),
                &[
                    format!(
                        r#"{{"type":"response_item","timestamp":"{}","payload":{{"type":"message","role":"user","content":[{{"text":"go"}}]}}}}"#,
                        at(0)
                    ),
                    format!(
                        r#"{{"type":"response_item","timestamp":"{}","payload":{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"the answer"}}]}}}}"#,
                        at(1)
                    ),
                    format!(
                        r#"{{"type":"response_item","timestamp":"{}","payload":{{"type":"reasoning","summary":[{{"text":"thinking"}}]}}}}"#,
                        at(2)
                    ),
                    format!(
                        r#"{{"type":"response_item","timestamp":"{}","payload":{{"type":"function_call","name":"exec_command","arguments":"{{}}"}}}}"#,
                        at(3)
                    ),
                    format!(
                        r#"{{"type":"event_msg","timestamp":"{}","payload":{{"type":"agent_message","message":"the answer"}}}}"#,
                        at(4)
                    ),
                    format!(
                        r#"{{"type":"response_item","timestamp":"{}","payload":{{"type":"message","role":"assistant","content":[{{"text":"<environment_context>x</environment_context>"}},{{"text":"more"}}]}}}}"#,
                        at(5)
                    ),
                ],
            );
            let ledger = ledger(&CodexSessions, &path, None).await;
            assert_eq!(ledger.stamps, vec![at(1), at(5)], "the event_msg echo and the wrapper are not messages");
            assert_eq!(ledger.count(Some(&at(1))), Some(1));
        }

    }

    /// Codex's token usage, one rollout entry at a time
    /// ([`Transcripts::usage_fold`]). The sessions core adds the folds up by day
    /// and model; these pin what each entry is.
    mod usage {
        use super::*;
        use droppen_sessions::Transcripts;
        use serde_json::json;

        /// What each entry of a literal rollout folds to, in order.
        fn folds(entries: Value) -> Vec<Option<TokenUsage>> {
            let mut fold = CodexSessions.usage_fold();
            entries
                .as_array()
                .expect("array")
                .iter()
                .map(|entry| fold.fold(entry.as_object().expect("object")))
                .collect()
        }

        fn tokens(date: &str, model: &str, [input, output, cache_read, cache_write]: [f64; 4]) -> Option<TokenUsage> {
            Some(TokenUsage {
                date: date.to_string(),
                model: model.to_string(),
                input,
                output,
                cache_read,
                cache_write,
            })
        }

        #[test]
        fn codex_usage_counts_per_turn_deltas_and_attributes_the_active_model() {
            let folded = folds(json!([
                { "type": "turn_context", "timestamp": "2026-07-22T02:00:00.000Z", "payload": { "model": "gpt-5.6-sol" } },
                {
                    "type": "event_msg",
                    "timestamp": "2026-07-22T02:01:00.000Z",
                    "payload": {
                        "type": "token_count",
                        "info": {
                            "total_token_usage": { "total_tokens": 9958 },
                            "last_token_usage": { "input_tokens": 9865, "cached_input_tokens": 7552, "output_tokens": 93 }
                        }
                    }
                },
                {
                    "type": "event_msg",
                    "timestamp": "2026-07-22T02:02:00.000Z",
                    "payload": {
                        "type": "token_count",
                        "info": {
                            "total_token_usage": { "total_tokens": 22391 },
                            "last_token_usage": { "input_tokens": 12395, "cached_input_tokens": 7552, "output_tokens": 38 }
                        }
                    }
                }
            ]));
            assert_eq!(
                folded,
                vec![
                    None,
                    // fresh input = input - cached: 9865-7552, then 12395-7552
                    tokens("2026-07-22", "gpt-5.6-sol", [2313.0, 93.0, 7552.0, 0.0]),
                    tokens("2026-07-22", "gpt-5.6-sol", [4843.0, 38.0, 7552.0, 0.0]),
                ]
            );
        }

        #[test]
        fn codex_usage_ignores_duplicate_token_count_reports() {
            let repeated = json!({
                "type": "event_msg",
                "timestamp": "2026-07-22T02:01:00.000Z",
                "payload": {
                    "type": "token_count",
                    "info": { "total_token_usage": { "total_tokens": 100 }, "last_token_usage": { "input_tokens": 100, "output_tokens": 0 } }
                }
            });
            let folded = folds(json!([repeated, repeated]));
            assert_eq!(folded, vec![tokens("2026-07-22", "codex", [100.0, 0.0, 0.0, 0.0]), None], "the default model until a turn_context is seen");
        }
    }

    fn session(lines: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.jsonl");
        let mut file = std::fs::File::create(&path).expect("create");
        for line in lines {
            writeln!(file, "{line}").expect("write");
        }
        (dir, path)
    }

    /// The cumulative total is spend, not occupancy: this entry reports 24M
    /// against a 258k window, and reading it would peg the ring forever.
    #[tokio::test]
    async fn codex_reads_the_turn_not_the_running_total() {
        let (_dir, path) = session(&[
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":258400,"last_token_usage":{"input_tokens":202004,"cached_input_tokens":11008,"output_tokens":629},"total_token_usage":{"input_tokens":24141990,"total_tokens":24251793}}}}"#,
        ]);
        let usage = read_codex_context(&path).await.expect("a reading");
        assert_eq!(usage.tokens, 202_004);
        assert_eq!(usage.window, Some(258_400), "codex states its own window, so nothing is inferred");
    }

    #[tokio::test]
    async fn codex_without_a_stated_window_leaves_it_to_the_model_id() {
        let (_dir, path) = session(&[
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"output_tokens":10}}}}"#,
        ]);
        let usage = read_codex_context(&path).await.expect("a reading");
        assert_eq!(usage.tokens, 1_200);
        assert_eq!(usage.window, None);
    }

    /// The reading is looked for as far back as the context budget
    /// (`droppen_sessions::context::TAIL_BYTES`), further than this reader's own
    /// tail for discovery.
    #[tokio::test]
    async fn the_context_reading_is_found_further_back_than_the_discovery_tail() {
        let reading = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"output_tokens":10}}}}"#;
        let filler = format!(r#"{{"type":"event_msg","payload":{{"type":"agent_message","message":"{}"}}}}"#, "x".repeat(1000));
        let lines: Vec<&str> = std::iter::once(reading).chain(std::iter::repeat_n(filler.as_str(), 90)).collect();
        let (_dir, path) = session(&lines);
        let behind = std::fs::metadata(&path).expect("size").len() - reading.len() as u64;
        assert!(TAIL_BYTES < behind && behind < droppen_sessions::context::TAIL_BYTES, "{behind}");
        assert_eq!(read_codex_context(&path).await.map(|usage| usage.tokens), Some(1_200));
    }

    #[test]
    fn codex_file_citations_preserve_the_entire_quoted_path() {
        let path = "/Users/ada/Downloads/Garden/每周花园记录/outputs/种植计划汇总版_20260907-0913/种植计划（汇总版）.xlsx";
        let text = format!("生成汇总版：:codex-file-citation{{path=\"{path}\" purpose=\"output\"}}");
        assert_eq!(candidate_paths(&text, file_citations), vec![path]);
        let path = "/home/me/weekly reports/strategy (verified) {final}.xlsx";
        let text = format!(":codex-file-citation{{purpose=\"output\" path=\"{path}\"}}");
        assert_eq!(
            candidate_paths(&text, file_citations),
            vec![path],
            "quoted punctuation is not trimmed and fragments are not rediscovered"
        );
    }

    #[test]
    fn codex_file_citations_decode_escapes_and_deduplicate_normal_mentions() {
        let text = r#":codex-file-citation{path="/home/me/report \"final\".txt" purpose="output"} :codex-file-citation{path="/home/me/a.md"} `/home/me/a.md`"#;
        assert_eq!(candidate_paths(text, file_citations), vec!["/home/me/report \"final\".txt", "/home/me/a.md"]);
        assert_eq!(
            candidate_paths(r#":codex-file-citation{ path = "~/\u62a5\u544a.xlsx" }"#, file_citations),
            vec!["~/报告.xlsx"]
        );
    }

    #[test]
    fn malformed_or_ambiguous_file_citations_are_not_interpreted() {
        for text in [
            r#":codex-file-citation{path="a.md" path="b.md"}"#,
            r#":codex-file-citation{path="a.md"garbage}"#,
            r#":codex-file-citation{purpose="path=a.md"}"#,
            r#":codex-file-citation{path="a.md""#,
            r#":codex-file-citation{path="bad\q.txt"}"#,
            r#":codex-file-citation{path="bad\u0000.txt"}"#,
            r#":codex-file-citation{path=""}"#,
        ] {
            assert!(file_citations(text).is_empty(), "{text}");
        }
    }

    #[tokio::test]
    async fn citations_use_the_same_existence_boundary_budget_and_deduplication() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        let real = home.path().join("综合策略 (核查版).xlsx");
        std::fs::write(&real, b"PK\0test").unwrap();
        let reference = format!(
            ":codex-file-citation{{path={} purpose=\"output\"}}",
            serde_json::to_string(&real.to_string_lossy()).unwrap()
        );
        let missing = ":codex-file-citation{path=\"missing.xlsx\" purpose=\"output\"}";
        let forbidden = format!(":codex-file-citation{{path=\"{}\"}}", outside.path().display());
        let mut items = vec![
            make_item(
                Role::Assistant,
                ItemKind::Text,
                &format!("生成：{reference} {reference} {missing} {forbidden}"),
                None,
            ),
            make_item(Role::User, ItemKind::Text, &reference, None),
            make_item(Role::Assistant, ItemKind::Thinking, &reference, None),
        ];
        annotate_mentioned_files(home.path(), &mut items, home.path().to_str(), file_citations).await;
        let files = items[0].files.as_ref().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, real.to_string_lossy());
        assert_eq!(files[0].name, "综合策略 (核查版).xlsx");
        assert!(
            !items[0].text.contains(&reference),
            "a verified citation becomes a readable label, not raw internal markup"
        );
        assert!(items[0].text.contains(missing), "a missing reference is not silently hidden");
        assert!(items[0].text.contains(&forbidden), "an inaccessible reference is not silently hidden");
        assert_eq!(items[1].text, reference);
        assert!(items[1].files.is_none());
        assert!(items[2].files.is_none());
        annotate_mentioned_files(home.path(), &mut items, home.path().to_str(), file_citations).await;
        assert_eq!(
            items[0].files.as_ref().unwrap().len(),
            1,
            "reannotation does not duplicate existing chips"
        );
    }

    #[tokio::test]
    async fn over_budget_citations_keep_their_visible_reference() {
        let home = tempfile::tempdir().unwrap();
        let mut references = Vec::new();
        for n in 0..MAX_FILES_PER_ITEM + 1 {
            std::fs::write(home.path().join(format!("报告 {n}.txt")), "hi").unwrap();
            references.push(format!(":codex-file-citation{{path=\"报告 {n}.txt\"}}"));
        }
        let mut items = vec![make_item(Role::Assistant, ItemKind::Text, &references.join("\n"), None)];
        annotate_mentioned_files(home.path(), &mut items, home.path().to_str(), file_citations).await;
        assert_eq!(items[0].files.as_ref().unwrap().len(), MAX_FILES_PER_ITEM);
        assert!(items[0].text.contains(references.last().unwrap()));
    }

    /// Codex's parse hands its own directive to the crate: a file a message
    /// cites becomes a chip, and the directive its label.
    #[tokio::test]
    async fn a_file_a_codex_message_cites_becomes_a_chip() {
        let text = r#"wrote :codex-file-citation{path="~/report.txt" purpose="output"}"#;
        let line = serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}});
        let (dir, path) = rollout(&[&line.to_string()]);
        std::fs::write(dir.path().join("report.txt"), "hi").expect("write");
        let items = parse_codex_transcript(&Paths::new(dir.path().to_path_buf()), &path).await.expect("parse");
        let files: Vec<&str> = items[0].files.iter().flatten().map(|file| file.name.as_str()).collect();
        assert_eq!(files, ["report.txt"]);
        assert_eq!(items[0].text, r"wrote report\.txt");
    }

    /// A citation becomes its label only while its file exists, so a file
    /// created or deleted between two parses changes the message's text as
    /// well as its chip. Neither moves a fingerprint.
    #[tokio::test]
    async fn a_cited_file_created_or_deleted_between_parses_changes_no_fingerprint() {
        let text = r#"wrote :codex-file-citation{path="~/report.txt" purpose="output"}"#;
        let lines = [
            serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}}),
            serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "anything else?"}]}}),
        ]
        .map(|line| line.to_string());
        let (dir, path) = rollout(&lines.each_ref().map(String::as_str));
        let paths = Paths::new(dir.path().to_path_buf());
        let chain = |items: &[TranscriptItem]| droppen_sessions::loader::fingerprint_chain(&path, items);

        let absent = parse_codex_transcript(&paths, &path).await.expect("parse");
        assert_eq!((absent[0].text.as_str(), absent[0].files.is_none()), (text, true));
        std::fs::write(dir.path().join("report.txt"), "hi").expect("write");
        let created = parse_codex_transcript(&paths, &path).await.expect("parse");
        assert_eq!(created[0].text, r"wrote report\.txt");
        assert!(created[0].files.is_some());
        std::fs::remove_file(dir.path().join("report.txt")).expect("remove");
        let deleted = parse_codex_transcript(&paths, &path).await.expect("parse");
        assert_eq!((deleted[0].text.as_str(), deleted[0].files.is_none()), (text, true));

        assert_eq!(chain(&created), chain(&absent));
        assert_eq!(chain(&deleted), chain(&absent));
    }

    #[tokio::test]
    async fn codex_is_archived_checks_state_db_and_archived_sessions_dir() {
        use droppen_sessions::Transcripts;

        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        let db_path = CodexHome::of(&paths).state_db();
        std::fs::create_dir_all(db_path.parent().unwrap()).expect("codex dir");

        let archived_id = "11111111-2222-4333-8444-555555555555";
        let active_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

        // Without state DB, fallback checks ~/.codex/archived_sessions.
        let archived_dir = paths.codex_dir().join("archived_sessions");
        std::fs::create_dir_all(&archived_dir).expect("archived_sessions dir");
        std::fs::write(archived_dir.join(format!("rollout-2026-05-01T00-00-00-{archived_id}.jsonl")), "{}\n")
            .expect("archived rollout");
        assert!(CodexSessions.is_archived(&paths, archived_id).await);
        assert!(!CodexSessions.is_archived(&paths, active_id).await);

        // With state DB present, `archived = 1` vs `archived = 0` is authoritative.
        let connection = rusqlite::Connection::open(&db_path).expect("state db");
        connection
            .execute_batch(
                "CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    rollout_path TEXT, archived INTEGER, source TEXT, created_at INTEGER,
                    updated_at INTEGER, cwd TEXT, title TEXT, first_user_message TEXT,
                    cli_version TEXT, agent_nickname TEXT, agent_role TEXT
                );",
            )
            .expect("schema");
        connection
            .execute(
                "INSERT INTO threads (id, archived, source) VALUES (?, 1, 'cli'), (?, 0, 'cli')",
                rusqlite::params![archived_id, active_id],
            )
            .expect("insert");
        assert!(CodexSessions.is_archived(&paths, archived_id).await);
        assert!(!CodexSessions.is_archived(&paths, active_id).await);
        assert!(!CodexSessions.is_archived(&paths, "../escape").await);
    }

    #[tokio::test]
    async fn codex_disk_presence_treats_fs_errors_as_present() {
        use droppen_sessions::{DiskPresence, Transcripts};

        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        let active_id = "11111111-2222-4333-8444-555555555555";
        let archived_id = "22222222-3333-4444-8555-666666666666";
        let db_err_id = "33333333-4444-4555-8666-777777777777";
        let gone_id = "44444444-5555-4666-8777-888888888888";

        let day_dir = paths.codex_sessions().join("2026").join("05").join("09");
        std::fs::create_dir_all(&day_dir).expect("sessions dir");
        std::fs::write(day_dir.join(format!("rollout-2026-05-09T00-00-00-{active_id}.jsonl")), "{}\n")
            .expect("active rollout");

        // Replace `archived_sessions` with a regular file -> `ENOTDIR` even as UID 0.
        let archived_dir = paths.codex_dir().join("archived_sessions");
        std::fs::write(&archived_dir, "not-a-directory").expect("broken archived_sessions");

        assert_eq!(
            CodexSessions.transcript_disk_presence(&paths, active_id).await,
            DiskPresence::Present,
            "active rollout found in sessions/ still reports Present"
        );
        assert_eq!(
            CodexSessions.transcript_disk_presence(&paths, gone_id).await,
            DiskPresence::Error,
            "I/O error on archived_sessions must report Error, never Missing"
        );

        // Fix `archived_sessions` into a real directory containing an archived `.jsonl.zst`.
        std::fs::remove_file(&archived_dir).expect("remove broken file");
        std::fs::create_dir_all(&archived_dir).expect("archived dir");
        std::fs::write(
            archived_dir.join(format!("rollout-2026-05-01T00-00-00-{archived_id}.jsonl.zst")),
            b"zst",
        )
        .expect("archived compressed rollout");

        // Also seed `state_5.sqlite` pointing `db_err_id` at a path through a regular file
        // (`ENOTDIR` on `compressed::locate`) to verify DB rollout stat errors report `Error`.
        let blocker = paths.codex_dir().join("not-a-dir-blocker");
        std::fs::write(&blocker, "file").expect("blocker");
        let db_path = CodexHome::of(&paths).state_db();
        let connection = rusqlite::Connection::open(&db_path).expect("state db");
        connection
            .execute_batch(
                "CREATE TABLE threads (
                    id TEXT PRIMARY KEY,
                    rollout_path TEXT, archived INTEGER, source TEXT, created_at INTEGER,
                    updated_at INTEGER, cwd TEXT, title TEXT, first_user_message TEXT,
                    cli_version TEXT, agent_nickname TEXT, agent_role TEXT
                );",
            )
            .expect("schema");
        connection
            .execute(
                "INSERT INTO threads (id, rollout_path, archived, source) VALUES (?, ?, 0, 'cli')",
                rusqlite::params![db_err_id, blocker.join("rollout.jsonl").to_string_lossy().to_string()],
            )
            .expect("insert");

        assert_eq!(CodexSessions.transcript_disk_presence(&paths, active_id).await, DiskPresence::Present);
        assert_eq!(CodexSessions.transcript_disk_presence(&paths, archived_id).await, DiskPresence::Present);
        assert_eq!(CodexSessions.transcript_disk_presence(&paths, db_err_id).await, DiskPresence::Error);
        assert_eq!(CodexSessions.transcript_disk_presence(&paths, gone_id).await, DiskPresence::Missing);
    }

    #[tokio::test]
    async fn codex_subagent_guard_is_fail_closed_and_discovers_latest_state_db() {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let active_rollout_content = format!(
            "{{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\"}}}}\n"
        );
        let completed_rollout_content = format!(
            "{{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\"}}}}\n"
        );

        // 1. Corrupt state_5.sqlite -> Err (fail-closed).
        {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            std::fs::create_dir_all(paths.codex_dir()).unwrap();
            std::fs::write(paths.codex_dir().join("state_5.sqlite"), b"not a valid sqlite database").unwrap();
            let res = has_active_subagent_threads(&paths, "parent-1").await;
            assert!(res.is_err(), "corrupt state_5.sqlite must fail-closed (Err): {res:?}");
        }

        // 2. Missing `thread_spawn_edges` table -> Ok(false).
        {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            std::fs::create_dir_all(paths.codex_dir()).unwrap();
            let conn = rusqlite::Connection::open(paths.codex_dir().join("state_5.sqlite")).unwrap();
            conn.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, archived INTEGER);").unwrap();
            let res = has_active_subagent_threads(&paths, "parent-1").await;
            assert_eq!(res, Ok(false), "older schema without thread_spawn_edges must report Ok(false)");
        }

        // 3. Row conversion failure (NULL child_thread_id where TEXT is expected) -> Err (fail-closed).
        {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            std::fs::create_dir_all(paths.codex_dir()).unwrap();
            let conn = rusqlite::Connection::open(paths.codex_dir().join("state_5.sqlite")).unwrap();
            conn.execute_batch(
                "CREATE TABLE threads (id TEXT, rollout_path TEXT, archived INTEGER, updated_at INTEGER, updated_at_ms INTEGER, agent_nickname TEXT, agent_role TEXT, title TEXT);
                 CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT);
                 INSERT INTO threads (id, rollout_path, archived, updated_at, updated_at_ms) VALUES ('c1', '/tmp/x', 0, 1, NULL);
                 INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id) VALUES ('parent-1', NULL);",
            )
            .unwrap();
            // Also test wrong column type on joined row (`id` NULL via `LEFT JOIN` or NULL rollout_path):
            let conn2 = rusqlite::Connection::open(paths.codex_dir().join("state_6.sqlite")).unwrap();
            conn2
                .execute_batch(
                    "CREATE TABLE threads (id TEXT, rollout_path TEXT, archived INTEGER, updated_at INTEGER, updated_at_ms INTEGER, agent_nickname TEXT, agent_role TEXT, title TEXT);
                     CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT);
                     INSERT INTO threads (id, rollout_path, archived, updated_at, updated_at_ms) VALUES ('c1', NULL, 0, 'bad-int', NULL);
                     INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id) VALUES ('parent-1', 'c1');",
                )
                .unwrap();
            let res = has_active_subagent_threads(&paths, "parent-1").await;
            assert!(res.is_err(), "row conversion error in state_6.sqlite must fail-closed (Err): {res:?}");
        }

        // 4. Higher-numbered `state_6.sqlite` wins over `state_5.sqlite`, sidecar `-wal`/`-shm`
        //    files are ignored, depth 8 active child is detected, depth 9 is capped, and cycles terminate.
        {
            let home = tempfile::tempdir().expect("tempdir");
            let paths = Paths::new(home.path().to_path_buf());
            std::fs::create_dir_all(paths.codex_dir()).unwrap();

            // Older state_5.sqlite has NO active edges.
            let c5 = rusqlite::Connection::open(paths.codex_dir().join("state_5.sqlite")).unwrap();
            c5.execute_batch(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, archived INTEGER, updated_at INTEGER, updated_at_ms INTEGER, agent_nickname TEXT, agent_role TEXT, title TEXT);
                 CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT);",
            )
            .unwrap();
            // Sidecars must be ignored when scanning.
            std::fs::write(paths.codex_dir().join("state_6.sqlite-wal"), b"").unwrap();
            std::fs::write(paths.codex_dir().join("state_6.sqlite-shm"), b"").unwrap();

            let active_rollout = home.path().join("active.jsonl");
            let done_rollout = home.path().join("done.jsonl");
            std::fs::write(&active_rollout, &active_rollout_content).unwrap();
            std::fs::write(&done_rollout, &completed_rollout_content).unwrap();

            let c6 = rusqlite::Connection::open(paths.codex_dir().join("state_6.sqlite")).unwrap();
            c6.execute_batch(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, archived INTEGER, updated_at INTEGER, updated_at_ms INTEGER, agent_nickname TEXT, agent_role TEXT, title TEXT);
                 CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT);",
            )
            .unwrap();

            // Build chain root -> n1 -> ... -> n8 (active) -> n9 (active)
            let mut insert_thread = c6
                .prepare("INSERT INTO threads (id, rollout_path, archived, updated_at, updated_at_ms) VALUES (?1, ?2, 0, ?3, NULL)")
                .unwrap();
            let mut insert_edge = c6
                .prepare("INSERT INTO thread_spawn_edges (parent_thread_id, child_thread_id) VALUES (?1, ?2)")
                .unwrap();

            for i in 1..=9 {
                let id = format!("n{i}");
                let rp = if i == 8 { &active_rollout } else { &done_rollout };
                insert_thread
                    .execute(rusqlite::params![id, rp.to_string_lossy().to_string(), now_secs])
                    .unwrap();
                let parent = if i == 1 { "root-8".to_string() } else { format!("n{}", i - 1) };
                insert_edge.execute(rusqlite::params![parent, id]).unwrap();
            }
            // Cycle: cyc-a -> cyc-b -> cyc-a (both completed)
            insert_thread
                .execute(rusqlite::params!["cyc-a", done_rollout.to_string_lossy().to_string(), now_secs])
                .unwrap();
            insert_thread
                .execute(rusqlite::params!["cyc-b", done_rollout.to_string_lossy().to_string(), now_secs])
                .unwrap();
            insert_edge.execute(rusqlite::params!["cyc-a", "cyc-b"]).unwrap();
            insert_edge.execute(rusqlite::params!["cyc-b", "cyc-a"]).unwrap();

            // Depth-9 only chain: deep-0 -> d1..d8 (done) -> d9 (active)
            for i in 1..=9 {
                let id = format!("d{i}");
                let rp = if i == 9 { &active_rollout } else { &done_rollout };
                insert_thread
                    .execute(rusqlite::params![id, rp.to_string_lossy().to_string(), now_secs])
                    .unwrap();
                let parent = if i == 1 { "root-9".to_string() } else { format!("d{}", i - 1) };
                insert_edge.execute(rusqlite::params![parent, id]).unwrap();
            }
            drop(insert_thread);
            drop(insert_edge);
            drop(c6);

            assert_eq!(
                has_active_subagent_threads(&paths, "root-8").await,
                Ok(true),
                "state_6.sqlite active subagent at depth 8 must block idle exit"
            );
            assert_eq!(
                has_active_subagent_threads(&paths, "root-9").await,
                Ok(false),
                "depth 9 exceeds max depth 8 and returns Ok(false)"
            );
            assert_eq!(
                has_active_subagent_threads(&paths, "cyc-a").await,
                Ok(false),
                "cycle in thread_spawn_edges must terminate cleanly"
            );
        }
    }
