//! The drive's routes (`droppen_drive::routes`) on the drive the server
//! builds, with its providers, logins and transcript readers (`crate::app`):
//! where a session may run, what a chat may attach, and search in the feed's
//! numbering.

use std::sync::Arc;

use gotcha::State;

use droppen_auth::MaybeIdentity;
use droppen_http::extract::{ApiJson, ApiPath};
use droppen_http::openapi_ext::Optional;
use droppen_sessions::{chats_cwd, file_signature, SessionScope, Source};

use droppen_drive::routes::{send_message, SearchQuery, SendMessage};
use droppen_drive::{Drive, DriveState};
use droppen_drive::feed;
use droppen_provider_claude_code::sessions::claude;

fn drive() -> (tempfile::TempDir, Arc<Drive>) {
    drive_with(crate::app::register_providers)
}

/// [`drive`], with the providers `register` adds.
fn drive_with(register: fn(&mut droppen_provider::ProviderRegistry, &Arc<droppen_provider::InjectionRegistry>)) -> (tempfile::TempDir, Arc<Drive>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(droppen_instance::paths::Paths::new(dir.path().to_path_buf()));
    let instance = droppen_instance::instance::InstanceDirs::new(&paths.data_dir(), droppen_instance::instance::DEFAULT_INSTANCE).expect("valid name");
    let auth = droppen_auth::Auth::new(&paths, &instance, &droppen_http::config::AuthSettings::default(), false, crate::app::loopback_credentials());
    let drive = Drive::new(paths.clone(), &instance, auth, crate::app::transcript_sources(), register, crate::app::logins(), crate::app::NotifyDecoration::new(paths.clone(), instance.clone()));
    (dir, drive)
}

/// The route's own contract, through the shared helper it now delegates to.
#[test]
fn a_cwd_can_never_leave_the_home_directory() {
    let (dir, drive) = drive();
    let home = dir.path();
    let resolve = |requested| droppen_workbench::files::resolve_safe(&drive.paths, Some(requested));
    assert_eq!(resolve("~").expect("home"), home);
    assert_eq!(resolve("~/proj").expect("under home"), home.join("proj"));
    assert_eq!(resolve("").expect("empty is home"), home);
    assert!(resolve("/etc").is_err());
    assert!(resolve("~/../..").is_err(), "a traversal is caught after normalisation");
}

/// An upload on disk, as `POST /api/uploads` leaves one: `uploads/<dir>/<name>`.
fn uploaded(drive: &Drive, name: &str) -> String {
    let path = drive.paths.uploads_dir().join("abc").join(name);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("uploads dir");
    std::fs::write(&path, b"x").expect("upload");
    path.to_string_lossy().into_owned()
}

/// A message with an attachment to a chat no provider runs is refused by the
/// send block before the chat check is reached. Both CLIs' chats read what a
/// message attaches now (Claude Code through its one Read tool), so the
/// "this chat cannot read attachments" arm is a guard with no provider behind
/// it today; [`droppen_provider::ProviderRegistry::chat_refuses_attachments`]
/// is pinned directly in the provider registry tests.
#[tokio::test]
async fn a_chat_no_provider_runs_refuses_an_attachment() {
    let (_dir, drive) = drive_with(|_, _| {});
    let id = "11111111-2222-4333-8444-555555555555";
    let project = droppen_provider_claude_code::claude_roots::ClaudeRoots::of(&drive.paths).managed_projects().join("-chats");
    std::fs::create_dir_all(&project).expect("project");
    let chats = chats_cwd(&drive.paths).to_string_lossy().into_owned();
    let line = serde_json::json!({
        "type": "user", "sessionId": id, "cwd": chats, "uuid": "u1", "timestamp": "2026-10-01T10:00:00Z",
        "message": {"role": "user", "content": "hi"},
    });
    std::fs::write(project.join(format!("{id}.jsonl")), format!("{line}\n")).expect("transcript");
    let state = DriveState {
        drive: drive.clone(),
        paths: drive.paths.clone(),
        global: droppen_drive::feed::global::GlobalFeed::new(),
        refresh: droppen_http::refresh::Refresh::new(droppen_drive::feed::global::GlobalFeed::new()),
    };
    let body = SendMessage {
        text: "look".into(),
        images: Optional(Some(vec![uploaded(&drive, "a.png")])),
        files: Optional(None),
        model: Optional(None),
        effort: Optional(None),
        permission: Optional(None),
        account_id: None,
        client_message_id: Optional(None),
    };
    let error = send_message(State(state), MaybeIdentity(None), None, ApiPath((Source::Claude, id.to_string())), ApiJson(body))
        .await
        .expect_err("refused");
    assert_eq!(
        (error.status().as_u16(), error.body()["error"].as_str()),
        (409, Some("no provider runs claude sessions"))
    );
}

fn search(q: &str) -> SearchQuery {
    SearchQuery {
        q: q.to_string(),
        limit: None,
    }
}

/// A claude transcript in the user's own `~/.claude`, which is a session
/// this server did not start.
fn external_claude_session(drive: &Drive, id: &str, lines: &[serde_json::Value]) {
    let project = droppen_provider_claude_code::claude_roots::ClaudeRoots::of(&drive.paths).local_projects().join("-w-repo");
    std::fs::create_dir_all(&project).expect("project");
    let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(project.join(format!("{id}.jsonl")), body).expect("transcript");
}

/// The first unread is found against the marker the client kept, in the
/// numbering the history route pages by — and like search, for a session
/// that is not this server's own.
#[tokio::test]
async fn the_first_unread_is_an_index_in_the_feeds_numbering() {
    let _guard = droppen_sessions::index::exclusive().await;
    let (_dir, drive) = drive();
    let id = "88888888-8888-4888-8888-888888888888";
    let entry = |kind: &str, uuid: &str, at: &str, content: serde_json::Value| serde_json::json!({"type":kind,"message":{"role":kind,"content":content},"timestamp":at,"cwd":"/w/repo","sessionId":id,"uuid":uuid});
    external_claude_session(
        &drive,
        id,
        &[
            entry("user", "u1", "2026-10-01T10:00:00.000Z", serde_json::json!("hi")),
            entry(
                "assistant",
                "a1",
                "2026-10-01T10:00:01.000Z",
                serde_json::json!([{"type":"text","text":"first answer"}]),
            ),
            entry("user", "u2", "2026-10-01T10:01:00.000Z", serde_json::json!("more")),
            entry(
                "assistant",
                "t1",
                "2026-10-01T10:01:01.000Z",
                serde_json::json!([{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]),
            ),
            entry(
                "user",
                "r1",
                "2026-10-01T10:01:02.000Z",
                serde_json::json!([{"type":"tool_result","tool_use_id":"toolu_1","content":"a b"}]),
            ),
            entry(
                "assistant",
                "a2",
                "2026-10-01T10:01:03.000Z",
                serde_json::json!([{"type":"text","text":"second answer"}]),
            ),
            entry(
                "assistant",
                "a3",
                "2026-10-01T10:01:04.000Z",
                serde_json::json!([{"type":"text","text":"third answer"}]),
            ),
        ],
    );
    let summary = claude::load_claude_summary(&drive.paths, id).await.expect("the session is there");
    let sig = file_signature(std::path::Path::new(&summary.file_path)).await.expect("sig");
    let items = drive
        .transcripts
        .load_items(&drive.paths, Source::Claude, std::path::Path::new(&summary.file_path), &sig)
        .await;

    let found = drive
        .first_unread_of(Source::Claude, id, Some("2026-10-01T10:00:30.000Z"))
        .await
        .expect("readable");
    assert_eq!(found.count, 2);
    let index = found.index.0.expect("an unread message");
    assert_eq!(items[index].text, "second answer", "index {index} is the message it names");

    let never = drive.first_unread_of(Source::Claude, id, None).await.expect("readable");
    assert_eq!(
        (never.index.0.map(|index| items[index].text.as_str()), never.count),
        (Some("first answer"), 3)
    );
    let read = drive
        .first_unread_of(Source::Claude, id, Some("2026-10-01T11:00:00.000Z"))
        .await
        .expect("readable");
    assert_eq!((read.index.0, read.count), (None, 0), "nothing newer than the marker");
    assert!(drive
        .first_unread_of(Source::Claude, "77777777-7777-4777-8777-777777777777", None)
        .await
        .is_err());
}

/// Reading is never gated: somebody else's session is searched exactly like
/// one of this server's own, in the feed's numbering.
#[tokio::test]
async fn an_external_session_is_searchable_in_the_feeds_numbering() {
    let _guard = droppen_sessions::index::exclusive().await;
    let (_dir, drive) = drive();
    let id = "55555555-5555-4555-8555-555555555555";
    let entry = |kind: &str, uuid: &str, content: serde_json::Value| serde_json::json!({"type":kind,"message":{"role":kind,"content":content},"timestamp":"2026-10-01T10:00:00.000Z","cwd":"/w/repo","sessionId":id,"uuid":uuid});
    external_claude_session(
        &drive,
        id,
        &[
            entry("user", "u1", serde_json::json!("why does the Login page flicker?")),
            entry(
                "assistant",
                "a1",
                serde_json::json!([{"type":"text","text":"The login page re-renders on every tick."}]),
            ),
            entry(
                "assistant",
                "t1",
                serde_json::json!([{"type":"tool_use","id":"toolu_1","name":"Grep","input":{"pattern":"useTicker","path":"src/login"}}]),
            ),
            entry(
                "user",
                "r1",
                serde_json::json!([{"type":"tool_result","tool_use_id":"toolu_1","content":"src/login/page.tsx:12: useTicker()"}]),
            ),
        ],
    );
    let summary = claude::load_claude_summary(&drive.paths, id).await.expect("the session is there");
    assert_eq!(summary.scope, SessionScope::External, "not this server's own");

    let found = drive.search_session(Source::Claude, id, &search("LOGIN page")).await.expect("searchable");
    assert_eq!(found.total, 3);
    let indices: Vec<usize> = found.matches.iter().map(|m| m.index).collect();
    assert_eq!(indices, vec![0, 1, 3], "the result's `src/login/page.tsx` holds both terms too");
    assert_eq!(found.query, "LOGIN page");

    // The same numbering the history route pages by.
    let sig = file_signature(std::path::Path::new(&summary.file_path)).await.expect("sig");
    let items = drive
        .transcripts
        .load_items(&drive.paths, Source::Claude, std::path::Path::new(&summary.file_path), &sig)
        .await;
    let ticker = drive.search_session(Source::Claude, id, &search("useticker")).await.expect("searchable");
    for hit in &ticker.matches {
        let item = &items[hit.index];
        assert_eq!(
            (hit.role, hit.kind),
            (item.role, item.kind),
            "index {} is the item it describes",
            hit.index
        );
    }
    let fields: Vec<feed::search::SearchField> = ticker.matches.iter().map(|m| m.field).collect();
    assert_eq!(
        fields,
        vec![feed::search::SearchField::Tool, feed::search::SearchField::Detail],
        "the pattern is on the Grep call headline and in the result's output"
    );
}

#[tokio::test]
async fn a_codex_thread_is_searchable_too() {
    let _guard = droppen_sessions::index::exclusive().await;
    let (_dir, drive) = drive();
    let id = "66666666-6666-4666-8666-666666666666";
    let day = drive.paths.codex_sessions().join("2026").join("10").join("01");
    std::fs::create_dir_all(&day).expect("rollout dir");
    let lines = [
        r#"{"type":"session_meta","payload":{"cwd":"/w","id":"x"}}"#,
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"列出 迁移脚本"}]}}"#,
        r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"text":"look for the migrations first"}]}}"#,
        r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"ls migrations\"}"}}"#,
        r#"{"type":"response_item","payload":{"type":"function_call_output","output":"0001_init.sql\n0002_迁移.sql"}}"#,
    ];
    std::fs::write(day.join(format!("rollout-2026-10-01T10-00-00-{id}.jsonl")), lines.join("\n") + "\n").expect("rollout");

    let found = drive.search_session(Source::Codex, id, &search("迁移")).await.expect("searchable");
    let shape: Vec<(usize, droppen_sessions::util::ItemKind)> = found.matches.iter().map(|m| (m.index, m.kind)).collect();
    assert_eq!(found.total, 2, "{shape:?}");
    assert_eq!(found.matches[0].field, feed::search::SearchField::Text, "the user's own words");
    assert_eq!(found.matches[1].field, feed::search::SearchField::Detail, "the command's output");

    let calls = drive
        .search_session(Source::Codex, id, &search("ls MIGRATIONS"))
        .await
        .expect("searchable");
    assert_eq!(calls.total, 1);
    assert_eq!(calls.matches[0].field, feed::search::SearchField::Tool);
    assert_eq!(calls.matches[0].snippet, "shell · ls migrations");
}

#[tokio::test]
async fn an_empty_query_is_refused_before_the_session_is_looked_up() {
    let (_dir, drive) = drive();
    for blank in ["", "   ", "\t\n"] {
        let error = drive
            .search_session(Source::Claude, "no-such-session", &search(blank))
            .await
            .expect_err("refused");
        assert_eq!(error.status(), gotcha::axum::http::StatusCode::BAD_REQUEST, "{blank:?}");
    }
    let error = drive
        .search_session(Source::Claude, "no-such-session", &search("x"))
        .await
        .expect_err("missing");
    assert_eq!(error.status(), gotcha::axum::http::StatusCode::NOT_FOUND);
}

/// A message to a session this server did not start is refused with its CLI's
/// own reason: Codex's, for a thread in the user's own `~/.codex`.
#[tokio::test]
async fn a_message_to_a_codex_thread_started_elsewhere_is_refused_with_codex_s_reason() {
    use gotcha::axum::extract::FromRef;
    let _guard = droppen_sessions::index::exclusive().await;
    let home = tempfile::tempdir().expect("tempdir");
    let state = crate::api::test_support::state(home.path()).await;
    let id = "77777777-7777-4777-8777-777777777777";
    let day = state.drive.paths.codex_sessions().join("2026").join("10").join("01");
    std::fs::create_dir_all(&day).expect("rollout dir");
    let meta = r#"{"type":"session_meta","payload":{"cwd":"/w","id":"x"}}"#;
    std::fs::write(day.join(format!("rollout-2026-10-01T10-00-00-{id}.jsonl")), format!("{meta}\n")).expect("rollout");
    let body = SendMessage {
        text: "hi".into(),
        images: Optional(None),
        files: Optional(None),
        model: Optional(None),
        effort: Optional(None),
        permission: Optional(None),
        account_id: None,
        client_message_id: Optional(None),
    };
    let error = send_message(State(DriveState::from_ref(&state)), MaybeIdentity(None), None, ApiPath((Source::Codex, id.to_string())), ApiJson(body))
        .await
        .expect_err("refused");
    assert_eq!(error.status().as_u16(), 409);
    assert_eq!(
        error.body().to_string(),
        r#"{"error":"external_session","hint":"this codex session was started elsewhere; continue it where it was started"}"#
    );
}

/// Seed a managed owned Claude session so `AgentsCaller` resolves as an owned
/// non-chat caller for `unarchive_agent_session` / `archive_agent_session`.
fn seed_owned_caller_session(paths: &droppen_instance::paths::Paths, home: &std::path::Path, id: &str) {
    let project = droppen_provider_claude_code::claude_roots::ClaudeRoots::of(paths)
        .managed_projects()
        .join("-ws");
    std::fs::create_dir_all(&project).expect("managed project dir");
    let cwd = home.join("ws");
    std::fs::create_dir_all(&cwd).expect("caller cwd");
    let line = serde_json::json!({
        "type": "user",
        "sessionId": id,
        "cwd": cwd.to_string_lossy(),
        "uuid": "u-caller",
        "timestamp": "2026-10-01T10:00:00Z",
        "message": {"role": "user", "content": "boss"},
    });
    std::fs::write(project.join(format!("{id}.jsonl")), format!("{line}\n")).expect("caller transcript");
}

struct UnarchiveDisconnectCase<'a> {
    source: Source,
    target_id: &'a str,
    active_file: &'a std::path::Path,
    archived_file: &'a std::path::Path,
    entered_rx: tokio::sync::oneshot::Receiver<()>,
    release_tx: std::sync::mpsc::Sender<()>,
}

async fn assert_unarchive_disconnect_blocks_rearchive(
    state: &crate::api::AppState,
    home: &std::path::Path,
    case: UnarchiveDisconnectCase<'_>,
) {
    let UnarchiveDisconnectCase {
        source,
        target_id,
        active_file,
        archived_file,
        entered_rx,
        release_tx,
    } = case;
    use droppen_drive::agents::{
        archive_agent_session, store as agent_store, unarchive_agent_session, AgentsCaller, ArchiveAgentSessionBody,
        UnarchiveAgentSessionBody,
    };
    use gotcha::axum::extract::FromRef;

    let caller_id = "11111111-1111-4111-8111-111111111111";
    seed_owned_caller_session(&state.paths, home, caller_id);
    let caller_ref = format!("claude/{caller_id}");
    let target_ref = format!("{source}/{target_id}");
    let original_bytes = std::fs::read(archived_file).expect("read original archived transcript");

    let drive_state = DriveState::from_ref(state);
    let mut refresh_rx = drive_state.global.listen_refresh_requests();
    drive_state.drive.agent_status.seed_cached_index_for_test();
    assert!(drive_state.drive.agent_status.has_cached_index_for_test());

    let unarchive_done_rx = droppen_drive::testing::register_unarchive_task_done_waiter(&state.paths.home, &target_ref);
    let unarchive_handler = tokio::spawn({
        let drive_state = drive_state.clone();
        let target_ref = target_ref.clone();
        let caller = AgentsCaller::parse(&caller_ref).expect("caller");
        async move {
            unarchive_agent_session(
                State(drive_state),
                caller,
                ApiJson(UnarchiveAgentSessionBody {
                    target: target_ref,
                    reason: Some("restore before disconnect".to_string()),
                }),
            )
            .await
        }
    });

    // Wait deterministically until the blocking hard-link fallback move has
    // created `active_file` and paused right before unlinking `archived_file`.
    tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
        .await
        .expect("timed out waiting for hard-link move pause")
        .expect("entered_tx dropped");
    assert!(active_file.exists(), "hard link created active transcript");
    assert!(archived_file.exists(), "archived link still exists before source unlink");
    assert!(state.drive.providers.gate().held(), "SpawnGate held during unarchive move");

    // Simulate HTTP/MCP caller disconnect mid-move.
    unarchive_handler.abort();
    let _ = unarchive_handler.await;

    // The detached unarchive task must keep SpawnGate held while the blocking
    // hard-link + unlink move is still in flight.
    assert!(
        state.drive.providers.gate().held(),
        "SpawnGate must remain held after unarchive request disconnects"
    );

    // Immediately trigger archive for the same session. Because `active_file`
    // already exists (hard-linked), archive resolves the target and must block
    // on SpawnGate until the detached unarchive completes.
    let archive_handler = tokio::spawn({
        let drive_state = drive_state.clone();
        let target_ref = target_ref.clone();
        let caller = AgentsCaller::parse(&caller_ref).expect("caller");
        async move {
            archive_agent_session(
                State(drive_state),
                caller,
                ApiJson(ArchiveAgentSessionBody {
                    target: target_ref,
                    reason: "immediate re-archive".to_string(),
                    force: false,
                }),
            )
            .await
        }
    });

    let wait_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.drive.providers.gate().waiting() == 0 {
        assert!(
            !archive_handler.is_finished(),
            "re-archive must wait on SpawnGate instead of racing with in-flight unarchive unlink"
        );
        assert!(
            tokio::time::Instant::now() < wait_deadline,
            "timed out waiting for re-archive to queue on SpawnGate"
        );
        tokio::task::yield_now().await;
    }
    assert!(
        !archive_handler.is_finished(),
        "re-archive must stay blocked until unarchive finishes"
    );

    // Release the paused source unlink so the detached unarchive finishes its
    // unlink, cache invalidation, audit entry, and refresh, then releases SpawnGate.
    let _ = release_tx.send(());

    tokio::time::timeout(std::time::Duration::from_secs(5), unarchive_done_rx)
        .await
        .expect("timed out waiting for detached unarchive task to exit")
        .expect("unarchive_done_rx dropped");

    let archive_result = tokio::time::timeout(std::time::Duration::from_secs(5), archive_handler)
        .await
        .expect("timed out waiting for re-archive to finish")
        .expect("re-archive task join");
    assert!(
        archive_result.is_ok(),
        "re-archive after detached unarchive must succeed: {archive_result:?}"
    );

    // Conversation transcript must remain intact on disk at the archived path
    // (without detached unarchive, the late source unlink deletes `archived_file`
    // after re-archive unlinked `active_file`, losing both paths).
    assert!(
        archived_file.exists(),
        "archived transcript must survive disconnect + immediate re-archive"
    );
    assert!(
        !active_file.exists(),
        "active transcript must be moved back to archive"
    );
    assert_eq!(
        std::fs::read(archived_file).expect("read surviving archived transcript"),
        original_bytes,
        "conversation bytes must be preserved byte-for-byte"
    );

    // Detached unarchive must have invalidated agent_status, written its audit
    // entry, and requested a global refresh (followed by archive's refresh).
    assert!(
        !drive_state.drive.agent_status.has_cached_index_for_test(),
        "detached unarchive must invalidate agent_status cache"
    );
    let audits = agent_store::list_audit(&state.paths, Some(&target_ref), 10);
    assert!(
        audits.iter().any(|entry| {
            entry.action == "unarchive_session"
                && entry.caller_ref == caller_ref
                && entry.reason.as_deref() == Some("restore before disconnect")
                && entry.summary == "unarchived session"
        }),
        "detached unarchive must write unarchive_session audit entry: {audits:?}"
    );
    assert_eq!(
        refresh_rx.try_recv(),
        Ok(None),
        "detached unarchive must request global refresh"
    );
    assert_eq!(
        refresh_rx.try_recv(),
        Ok(None),
        "subsequent archive must also request global refresh"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unarchive_acp_survives_disconnect_during_hard_link_move_and_blocks_rearchive() {
    let _guard = droppen_sessions::index::exclusive().await;
    let home = tempfile::tempdir().expect("tempdir");
    let state = crate::api::test_support::state(home.path()).await;

    let session_id = "22222222-2222-4222-8222-222222222222";
    let workdir = home.path().join("acp-work");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let store = droppen_provider_acp::sessions::store(&state.paths);
    let agent_dir = store.dir().join("test-acp");
    let archived_dir = agent_dir.join("archived");
    std::fs::create_dir_all(&archived_dir).expect("archived dir");
    let active_file = agent_dir.join(format!("{session_id}.jsonl"));
    let archived_file = archived_dir.join(format!("{session_id}.jsonl"));
    let body = format!(
        "{}\n{}\n{}\n",
        serde_json::json!({
            "type": "session",
            "id": session_id,
            "agent": "test-acp",
            "agentSessionId": "remote-acp-1",
            "cwd": workdir.to_string_lossy(),
            "timestamp": "2026-10-01T10:00:00Z",
        }),
        serde_json::json!({
            "type": "user",
            "text": "acp conversation must survive disconnect",
            "timestamp": "2026-10-01T10:00:01Z",
        }),
        serde_json::json!({
            "type": "assistant",
            "text": "acp reply",
            "timestamp": "2026-10-01T10:00:02Z",
        }),
    );
    std::fs::write(&archived_file, body).expect("seed archived acp transcript");

    let acp = state.drive.providers.provider::<droppen_provider_acp::Acp>().expect("acp provider");
    let pause = droppen_provider_acp::testing::pause_next_unarchive_after_hard_link(acp);
    assert_unarchive_disconnect_blocks_rearchive(
        &state,
        home.path(),
        UnarchiveDisconnectCase {
            source: Source::Acp,
            target_id: session_id,
            active_file: &active_file,
            archived_file: &archived_file,
            entered_rx: pause.entered,
            release_tx: pause.release,
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unarchive_agy_survives_disconnect_during_hard_link_move_and_blocks_rearchive() {
    let _guard = droppen_sessions::index::exclusive().await;
    let home = tempfile::tempdir().expect("tempdir");
    let state = crate::api::test_support::state(home.path()).await;

    let session_id = "33333333-3333-4333-8333-333333333333";
    let workdir = home.path().join("agy-work");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let store = droppen_provider_agy::sessions::store(&state.paths);
    let active_file = store.flat_file(session_id).expect("active agy path");
    let archived_file = store.flat_archived_file(session_id).expect("archived agy path");
    std::fs::create_dir_all(archived_file.parent().expect("archived parent")).expect("archived dir");
    let body = format!(
        "{}\n{}\n{}\n",
        serde_json::json!({
            "type": "session",
            "id": session_id,
            "agent": "agy",
            "agentSessionId": "remote-agy-1",
            "cwd": workdir.to_string_lossy(),
            "timestamp": "2026-10-01T10:00:00Z",
        }),
        serde_json::json!({
            "type": "user",
            "text": "antigravity conversation must survive disconnect",
            "timestamp": "2026-10-01T10:00:01Z",
        }),
        serde_json::json!({
            "type": "assistant",
            "text": "antigravity reply",
            "timestamp": "2026-10-01T10:00:02Z",
        }),
    );
    std::fs::write(&archived_file, body).expect("seed archived agy transcript");

    let agy = state.drive.providers.provider::<droppen_provider_agy::Agy>().expect("agy provider");
    let pause = droppen_provider_agy::testing::pause_next_unarchive_after_hard_link(agy);
    assert_unarchive_disconnect_blocks_rearchive(
        &state,
        home.path(),
        UnarchiveDisconnectCase {
            source: Source::Agy,
            target_id: session_id,
            active_file: &active_file,
            archived_file: &archived_file,
            entered_rx: pause.entered,
            release_tx: pause.release,
        },
    )
    .await;
}
