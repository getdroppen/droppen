//! Deterministic regression tests for offline ACP permission writes racing
//! with archive, immediate unarchive, and consecutive permission picks.

use super::*;

async fn idle_acp_session_with_yolo_agent(home: &Path) -> (AcpAlone, String, PathBuf) {
    let state = acp_alone(home);
    let runs = acp_of(&state);
    let gate = state.providers.gate();
    let workdir = workdirs(home, &["work"]).remove(0);
    runs.set_idle_override(Some(Some(Duration::from_millis(120))));
    configure_fake(&state.paths, home, "fake", "FAKE_AGENT_EXTRA_MODES=yolo");

    let start_opts = SendOptions {
        permission: Some("default".into()),
        ..SendOptions::default()
    };
    let id = runs
        .acp_start(gate, "fake", workdir.to_str().unwrap(), "initial turn", &start_opts)
        .await
        .expect("start acp session");
    until("session retired idle", || runs.acp_handle(&id).is_none()).await;
    let (_, transcript_file) = acp_store(&state.paths).locate_agent(&id).await.expect("active transcript");
    (state, id, transcript_file)
}

/// An offline `permission_picked` paused mid-write (after reading the
/// transcript and before opening it to append) while `archive` runs must NOT
/// recreate the moved transcript file, must NOT block a subsequent `unarchive`
/// with "already active", and must NOT leave a dangerous permission mode on
/// either the archived or unarchived transcript.
#[tokio::test]
async fn archive_during_mid_write_offline_permission_leaves_no_ghost_file_and_unarchives_cleanly() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    let pause = runs.pause_next_offline_open();
    let archive_waiting = runs.watch_next_archive_wait();
    state.providers.permission_picked(Source::Acp, &id, "yolo");

    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("offline write entered mid-write pause")
        .expect("entered sender");

    let mut archive_task = {
        let providers = state.providers.clone();
        let id = id.clone();
        tokio::spawn(async move { providers.archive(Source::Acp, &id).await })
    };

    // Wait until archive either finishes immediately (the buggy unserialized
    // path) or reaches the serialization wait (the fixed path), then release
    // the paused mid-write task.
    let archive_result = tokio::select! {
        res = &mut archive_task => Some(res.expect("join archive")),
        _ = archive_waiting => None,
    };

    let _ = pause.release.send(());
    tokio::time::timeout(Duration::from_secs(5), pause.done)
        .await
        .expect("offline write finished")
        .expect("done sender");

    let archive_result = match archive_result {
        Some(res) => res,
        None => tokio::time::timeout(Duration::from_secs(5), archive_task)
            .await
            .expect("archive finished after release")
            .expect("join archive"),
    };
    archive_result.expect("archive succeeds");

    assert!(
        !transcript_file.exists(),
        "late offline permission write must never recreate the moved transcript file at {}",
        transcript_file.display()
    );
    let (_, archived_file) = acp_store(&state.paths)
        .locate_agent_archived(&id)
        .await
        .expect("archived transcript exists");
    let archived_choice = crate::sessions::read_cli_choice(&archived_file).await.expect("archived choice");
    assert_ne!(
        archived_choice.permission.0.as_deref(),
        Some("yolo"),
        "dangerous permission must not remain in archived transcript: {archived_choice:?}"
    );

    runs.unarchive_acp(gate, &id)
        .await
        .expect("unarchive must succeed without 'already active' conflict");
    let unarchived_choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("unarchived choice");
    assert_ne!(
        unarchived_choice.permission.0.as_deref(),
        Some("yolo"),
        "dangerous permission must not return after unarchive: {unarchived_choice:?}"
    );
}

/// A late offline `permission_picked("yolo")` that only executes AFTER
/// `archive` and an immediate `unarchive` (so the transcript is already back at
/// its active path) must NOT restore the cleared dangerous permission mode.
#[tokio::test]
async fn late_offline_permission_write_after_archive_and_unarchive_does_not_restore_dangerous_mode() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    let pause = runs.pause_next_offline_start();
    state.providers.permission_picked(Source::Acp, &id, "yolo");

    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("late offline write paused at start")
        .expect("entered sender");

    state.providers.archive(Source::Acp, &id).await.expect("archive succeeds");
    runs.unarchive_acp(gate, &id).await.expect("unarchive succeeds");
    assert!(transcript_file.exists(), "transcript is back at active path");

    let _ = pause.release.send(());
    tokio::time::timeout(Duration::from_secs(5), pause.done)
        .await
        .expect("late offline write completed")
        .expect("done sender");

    let choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice after late write");
    assert_ne!(
        choice.permission.0.as_deref(),
        Some("yolo"),
        "late pre-archive yolo write must not overwrite the unarchived transcript: {choice:?}"
    );
}

/// Two consecutive offline permission picks (`yolo` followed immediately by
/// `plan`) must always settle on the later pick even when the first task is
/// scheduled after the second completes.
#[tokio::test]
async fn consecutive_offline_permission_picks_keep_latest_value() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);

    let pause_first = runs.pause_next_offline_start();
    state.providers.permission_picked(Source::Acp, &id, "yolo");
    tokio::time::timeout(Duration::from_secs(5), pause_first.entered)
        .await
        .expect("first pick paused")
        .expect("entered sender");

    state.providers.permission_picked(Source::Acp, &id, "plan");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if crate::sessions::read_cli_choice(&transcript_file)
            .await
            .and_then(|c| c.permission.0)
            .as_deref()
            == Some("plan")
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "second pick was not recorded in time");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let _ = pause_first.release.send(());
    tokio::time::timeout(Duration::from_secs(5), pause_first.done)
        .await
        .expect("first pick finished")
        .expect("done sender");

    let final_choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("final choice");
    assert_eq!(
        final_choice.permission.0.as_deref(),
        Some("plan"),
        "older delayed pick must not overwrite newer pick: {final_choice:?}"
    );
}

/// After an archive -> unarchive cycle invalidates pre-archive writes, a fresh
/// offline permission pick still updates the transcript immediately.
#[tokio::test]
async fn offline_permission_pick_after_archive_and_unarchive_still_records_new_value() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    state.providers.archive(Source::Acp, &id).await.expect("archive");
    runs.unarchive_acp(gate, &id).await.expect("unarchive");

    state.providers.permission_picked(Source::Acp, &id, "yolo");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if crate::sessions::read_cli_choice(&transcript_file)
            .await
            .and_then(|c| c.permission.0)
            .as_deref()
            == Some("yolo")
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "post-unarchive pick was not recorded");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Even if `permission_picked` is invoked after a concurrent archive already
/// cleared the stored preference (e.g. an in-flight preference update finishing
/// after archive + unarchive), re-checking the current stored permission drops
/// the stale write.
#[tokio::test]
async fn stale_offline_permission_pick_is_dropped_when_stored_pick_was_cleared() {
    struct StoredPicks(std::sync::Mutex<Option<String>>);
    impl droppen_provider::PermissionPicks for StoredPicks {
        fn fell_back(&self, _source: Source, _id: &str, permission: &str) {
            *self.0.lock().unwrap() = Some(permission.to_string());
        }
        fn clear_permission(&self, _source: Source, _id: &str) {
            *self.0.lock().unwrap() = None;
        }
        fn current_permission(&self, _source: Source, _id: &str) -> Option<Option<String>> {
            Some(self.0.lock().unwrap().clone())
        }
    }

    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);
    let stored = Arc::new(StoredPicks(std::sync::Mutex::new(None)));
    runs.host.attach_picks(stored);

    let pause = runs.pause_next_offline_start();
    state.providers.permission_picked(Source::Acp, &id, "yolo");
    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("entered")
        .expect("entered sender");
    let _ = pause.release.send(());
    tokio::time::timeout(Duration::from_secs(5), pause.done)
        .await
        .expect("done")
        .expect("done sender");

    let choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice");
    assert_eq!(
        choice.permission.0.as_deref(),
        Some("default"),
        "stale yolo pick must be dropped when stored pick is already cleared: {choice:?}"
    );
}
