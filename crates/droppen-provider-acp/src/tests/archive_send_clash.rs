//! Deterministic regression tests for concurrent ACP send/reopen and
//! archive/unarchive clashes and non-overwriting transcript moves.

use super::*;

async fn idle_acp_session(home: &Path, first_text: &str) -> (AcpAlone, String, PathBuf, PathBuf) {
    let state = acp_alone(home);
    let runs = acp_of(&state);
    let gate = state.providers.gate();
    let workdir = workdirs(home, &["work"]).remove(0);
    runs.set_idle_override(Some(Some(Duration::from_millis(120))));
    configure_fake(&state.paths, home, "fake", "");

    let id = runs
        .acp_start(gate, "fake", workdir.to_str().unwrap(), first_text, &SendOptions::default())
        .await
        .expect("start acp session");
    until("session retired idle", || runs.acp_handle(&id).is_none()).await;
    let (_, active_file) = acp_store(&state.paths).locate_agent(&id).await.expect("active transcript");
    let archived_file = active_file.with_file_name("archived").join(format!("{id}.jsonl"));
    (state, id, active_file, archived_file)
}

/// Archiving a resting ACP session after `acp_send` already located the file
/// (and before it acquires `SpawnGate`) must refuse the send, leave no new file
/// at the active path, leave the archived transcript byte-for-byte intact, and
/// allow a clean unarchive with the original conversation preserved.
#[tokio::test]
async fn send_archived_after_initial_locate_is_refused_without_recreating_transcript() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, active_file, archived_file) = idle_acp_session(home.path(), "original conversation").await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();
    let original_bytes = std::fs::read(&active_file).expect("read original transcript");

    let pause = runs.pause_next_send_before_gate();
    let send_task = {
        let runs = runs.clone();
        let providers = state.providers.clone();
        let id = id.clone();
        tokio::spawn(async move { runs.acp_send(providers.gate(), &id, "after archive", &SendOptions::default()).await })
    };

    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("send paused before gate")
        .expect("entered sender");

    runs.archive_acp(gate, &id).await.expect("archive succeeds");
    assert!(!active_file.exists(), "active transcript moved to archive");
    assert_eq!(std::fs::read(&archived_file).expect("archived bytes"), original_bytes);

    let _ = pause.release.send(());
    let send_result = tokio::time::timeout(Duration::from_secs(5), send_task)
        .await
        .expect("send finished")
        .expect("join send");
    let err = send_result.expect_err("send to archived session must be refused");
    assert!(
        err.to_string().contains("archived") || err.to_string().contains("not found"),
        "expected archived/not-found refusal, got: {err}"
    );

    assert!(!active_file.exists(), "refused send must not recreate active transcript");
    assert!(runs.acp_handle(&id).is_none(), "refused send must not leave a handle behind");
    assert_eq!(
        std::fs::read(&archived_file).expect("archived bytes after refused send"),
        original_bytes,
        "archived transcript must remain byte-for-byte unchanged"
    );

    runs.unarchive_acp(gate, &id).await.expect("unarchive succeeds cleanly");
    assert_eq!(
        std::fs::read(&active_file).expect("restored bytes"),
        original_bytes,
        "original conversation must still be intact after unarchive"
    );
}

/// Archiving when an archived transcript already exists at the destination must
/// fail with a clear error and leave both files byte-for-byte untouched.
#[tokio::test]
async fn archive_refuses_when_archived_copy_already_exists_and_keeps_both_files() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, active_file, archived_file) = idle_acp_session(home.path(), "active copy").await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    std::fs::create_dir_all(archived_file.parent().unwrap()).expect("archived dir");
    let existing_archived = b"{\"type\":\"session\",\"id\":\"existing\"}\n{\"type\":\"user\",\"text\":\"preserved conversation\"}\n";
    std::fs::write(&archived_file, existing_archived).expect("seed existing archived transcript");
    let active_bytes = std::fs::read(&active_file).expect("read active bytes");

    let err = runs
        .archive_acp(gate, &id)
        .await
        .expect_err("archive must refuse to overwrite an existing archived transcript");
    assert!(
        err.contains("archived") && err.contains("already exists"),
        "archive refusal should explain the existing archived copy: {err}"
    );
    assert_eq!(std::fs::read(&active_file).expect("active untouched"), active_bytes);
    assert_eq!(std::fs::read(&archived_file).expect("archived untouched"), existing_archived);
}

/// Archiving when the archived destination is already a hard link to the same
/// active transcript (for example after an interrupted fallback move) must
/// pass the pre-check, unlink the active copy, and leave the archived copy
/// intact and restorable.
#[tokio::test]
async fn archive_completes_when_archived_copy_is_same_hard_linked_file() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, active_file, archived_file) = idle_acp_session(home.path(), "half moved conversation").await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();
    let original_bytes = std::fs::read(&active_file).expect("read active bytes");

    std::fs::create_dir_all(archived_file.parent().unwrap()).expect("archived dir");
    std::fs::hard_link(&active_file, &archived_file).expect("hard link active to archived");

    runs.archive_acp(gate, &id)
        .await
        .expect("archive_acp must recover when archived copy is the same hard-linked file");
    assert!(!active_file.exists(), "active hard link must be removed");
    assert_eq!(
        std::fs::read(&archived_file).expect("archived bytes"),
        original_bytes,
        "archived transcript must remain intact"
    );

    runs.unarchive_acp(gate, &id).await.expect("unarchive succeeds cleanly");
    assert_eq!(std::fs::read(&active_file).expect("restored bytes"), original_bytes);
}

/// Unarchiving when an active transcript already exists at the destination must
/// fail without touching either file.
#[tokio::test]
async fn unarchive_refuses_when_active_copy_already_exists_and_keeps_both_files() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, active_file, archived_file) = idle_acp_session(home.path(), "active copy").await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    std::fs::create_dir_all(archived_file.parent().unwrap()).expect("archived dir");
    let existing_archived = b"{\"type\":\"session\",\"id\":\"existing\"}\n{\"type\":\"user\",\"text\":\"preserved conversation\"}\n";
    std::fs::write(&archived_file, existing_archived).expect("seed existing archived transcript");
    let active_bytes = std::fs::read(&active_file).expect("read active bytes");

    let err = runs
        .unarchive_acp(gate, &id)
        .await
        .expect_err("unarchive must refuse to overwrite an existing active transcript");
    assert!(err.contains("already active"), "unexpected unarchive error: {err}");
    assert_eq!(std::fs::read(&active_file).expect("active untouched"), active_bytes);
    assert_eq!(std::fs::read(&archived_file).expect("archived untouched"), existing_archived);
}

/// Reopening an existing session whose transcript disappears before `acp_open`
/// opens the file must fail without creating a brand-new transcript file.
#[tokio::test]
async fn reopen_with_missing_transcript_fails_without_creating_new_file() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, active_file, _archived_file) = idle_acp_session(home.path(), "original conversation").await;
    let runs = acp_of(&state);

    let pause = runs.pause_next_reopen_before_transcript();
    let send_task = {
        let runs = runs.clone();
        let providers = state.providers.clone();
        let id = id.clone();
        tokio::spawn(async move { runs.acp_send(providers.gate(), &id, "reopen message", &SendOptions::default()).await })
    };

    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("reopen paused before opening transcript")
        .expect("entered sender");

    std::fs::remove_file(&active_file).expect("remove transcript before open");
    let _ = pause.release.send(());

    let err = tokio::time::timeout(Duration::from_secs(10), send_task)
        .await
        .expect("send finished")
        .expect("join send")
        .expect_err("reopen must fail when transcript is missing");
    assert!(
        err.to_string().contains("missing") || err.to_string().contains("not found"),
        "expected missing transcript error, got: {err}"
    );
    assert!(!active_file.exists(), "failed reopen must not recreate missing transcript file");
    until("failed reopen placeholder removed", || runs.acp_handle(&id).is_none()).await;
}

/// Reopening an existing but empty (0-byte) transcript file preserves the
/// recovery path: it writes the session header, appends any replay, and serves
/// the new turn normally.
#[tokio::test]
async fn reopen_with_existing_empty_transcript_writes_header_and_serves_turn() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, active_file, _archived_file) = idle_acp_session(home.path(), "original conversation").await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    std::fs::write(&active_file, b"").expect("truncate existing transcript to empty");
    assert_eq!(std::fs::metadata(&active_file).expect("metadata").len(), 0);

    runs.acp_send(gate, &id, "turn after empty file", &SendOptions::default())
        .await
        .expect("reopen onto existing empty transcript must succeed");
    until("turn retired idle", || runs.acp_handle(&id).is_none()).await;

    let content = std::fs::read_to_string(&active_file).expect("read recovered transcript");
    assert!(
        content.lines().next().is_some_and(|line| line.contains("\"type\":\"session\"")),
        "empty existing transcript must get a session header: {content}"
    );
    assert!(
        content.contains("turn after empty file"),
        "new turn must be recorded in recovered transcript: {content}"
    );
}
