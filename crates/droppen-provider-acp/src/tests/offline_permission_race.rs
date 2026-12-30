//! Deterministic regression tests for offline ACP permission writes racing
//! with archive, immediate unarchive, file removal, and concurrent picks.

use super::*;

#[derive(Default)]
struct StoredPicks(std::sync::Mutex<Option<String>>);

impl StoredPicks {
    fn put(&self, permission: &str) {
        *self.0.lock().unwrap() = Some(permission.to_string());
    }
}

impl droppen_provider::PermissionPicks for StoredPicks {
    fn fell_back(&self, _source: Source, _id: &str, permission: &str) {
        self.put(permission);
    }

    fn clear_permission(&self, _source: Source, _id: &str) {
        let mut held = self.0.lock().unwrap();
        if held.as_deref().is_some_and(droppen_provider::models::is_dangerous_permission) {
            *held = None;
        }
    }

    fn matches_permission(&self, _source: Source, _id: &str, permission: &str) -> bool {
        self.0.lock().unwrap().as_deref() == Some(permission)
    }
}

async fn idle_acp_session_with_yolo_agent(home: &Path) -> (AcpAlone, String, PathBuf, Arc<StoredPicks>) {
    let state = acp_alone(home);
    let runs = acp_of(&state);
    let stored = Arc::new(StoredPicks::default());
    runs.host.attach_picks(stored.clone());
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
    (state, id, transcript_file, stored)
}

/// An offline `permission_picked` paused mid-write (after opening the
/// transcript handle and before appending) while `archive` runs must NOT
/// append a cleared dangerous permission into the moved archive inode, must
/// NOT recreate a file at the active path, and must allow `unarchive` cleanly.
#[tokio::test]
async fn archive_during_mid_write_offline_permission_leaves_no_ghost_file_and_unarchives_cleanly() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file, stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    let pause = runs.pause_next_offline_append();
    let archive_waiting = runs.watch_next_archive_wait();
    stored.put("yolo");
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

    // Wait until archive either finishes immediately (unserialized path) or
    // reaches the serialization wait (fixed path), then release the paused
    // mid-write task.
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

/// If the transcript disappears between reading its current choice and opening
/// it for append, `record_offline_permission_change_at` must open without
/// `create(true)` so it never recreates a missing file.
#[tokio::test]
async fn mid_write_offline_permission_does_not_recreate_removed_transcript() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file, stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);

    let pause = runs.pause_next_offline_open();
    stored.put("yolo");
    state.providers.permission_picked(Source::Acp, &id, "yolo");

    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("offline write entered mid-write pause")
        .expect("entered sender");

    std::fs::remove_file(&transcript_file).expect("remove transcript mid-write");

    let _ = pause.release.send(());
    tokio::time::timeout(Duration::from_secs(5), pause.done)
        .await
        .expect("offline write finished")
        .expect("done sender");

    assert!(
        !transcript_file.exists(),
        "offline permission write must never recreate a removed transcript file at {}",
        transcript_file.display()
    );
}

/// A late offline `permission_picked("yolo")` that only executes AFTER
/// `archive` and an immediate `unarchive` (so the transcript is already back at
/// its active path) must NOT restore the cleared dangerous permission mode.
#[tokio::test]
async fn late_offline_permission_write_after_archive_and_unarchive_does_not_restore_dangerous_mode() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file, stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    let pause = runs.pause_next_offline_start();
    stored.put("yolo");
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
    let (state, id, transcript_file, stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);

    let pause_first = runs.pause_next_offline_start();
    stored.put("yolo");
    state.providers.permission_picked(Source::Acp, &id, "yolo");
    tokio::time::timeout(Duration::from_secs(5), pause_first.entered)
        .await
        .expect("first pick paused")
        .expect("entered sender");

    stored.put("plan");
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

/// After an archive -> unarchive cycle, a fresh offline permission pick still
/// updates the transcript immediately.
#[tokio::test]
async fn offline_permission_pick_after_archive_and_unarchive_still_records_new_value() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file, stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    state.providers.archive(Source::Acp, &id).await.expect("archive");
    runs.unarchive_acp(gate, &id).await.expect("unarchive");

    stored.put("yolo");
    state.providers.permission_picked(Source::Acp, &id, "yolo");
    until("post-unarchive pick recorded", || runs.offline_permissions.is_idle()).await;

    let choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice");
    assert_eq!(choice.permission.0.as_deref(), Some("yolo"));
}

/// Even if `permission_picked` is invoked after a concurrent archive already
/// cleared the stored preference, re-checking the stored permission drops the
/// stale write.
#[tokio::test]
async fn stale_offline_permission_pick_is_dropped_when_stored_pick_was_cleared() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file, _stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);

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

/// Two concurrent updates (`yolo` stored first, `plan` stored second) whose
/// `permission_picked` notifications arrive in reverse order (`plan` first,
/// `yolo` second) must still leave the latest stored value (`plan`) in the
/// transcript.
#[tokio::test]
async fn reversed_offline_permission_announcements_keep_stored_pick() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file, stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);

    stored.put("yolo");
    stored.put("plan");
    let pause_plan = runs.pause_next_offline_start();
    state.providers.permission_picked(Source::Acp, &id, "plan");
    tokio::time::timeout(Duration::from_secs(5), pause_plan.entered)
        .await
        .expect("plan paused")
        .expect("entered sender");

    state.providers.permission_picked(Source::Acp, &id, "yolo");
    let _ = pause_plan.release.send(());
    tokio::time::timeout(Duration::from_secs(5), pause_plan.done)
        .await
        .expect("plan done")
        .expect("done sender");
    until("all offline permission ops idle", || runs.offline_permissions.is_idle()).await;

    let choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice");
    assert_eq!(
        choice.permission.0.as_deref(),
        Some("plan"),
        "reversed announcements must keep the stored pick: {choice:?}"
    );
}

/// An archive that fails (cannot move the transcript) must not discard a
/// waiting offline permission update for the session.
#[tokio::test]
async fn failed_archive_does_not_drop_waiting_offline_permission_pick() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file, stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);

    stored.put("plan");
    // Block `archive_file` by placing a regular file where the `archived` dir belongs.
    std::fs::write(transcript_file.with_file_name("archived"), b"blocking").expect("blocker");

    let pause = runs.pause_next_offline_start();
    state.providers.permission_picked(Source::Acp, &id, "plan");
    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("entered")
        .expect("entered sender");

    state.providers.archive(Source::Acp, &id).await.expect_err("archive must fail");

    let _ = pause.release.send(());
    tokio::time::timeout(Duration::from_secs(5), pause.done)
        .await
        .expect("done")
        .expect("done sender");

    let choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice");
    assert_eq!(
        choice.permission.0.as_deref(),
        Some("plan"),
        "failed archive must not drop waiting permission pick: {choice:?}"
    );
}

/// A refused unarchive (session is not archived) must not discard a waiting
/// offline permission update for the active session.
#[tokio::test]
async fn refused_unarchive_does_not_drop_waiting_offline_permission_pick() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file, stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    stored.put("plan");
    let pause = runs.pause_next_offline_start();
    state.providers.permission_picked(Source::Acp, &id, "plan");
    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("entered")
        .expect("entered sender");

    runs.unarchive_acp(gate, &id).await.expect_err("unarchive of active session must fail");

    let _ = pause.release.send(());
    tokio::time::timeout(Duration::from_secs(5), pause.done)
        .await
        .expect("done")
        .expect("done sender");

    let choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice");
    assert_eq!(
        choice.permission.0.as_deref(),
        Some("plan"),
        "refused unarchive must not drop waiting permission pick: {choice:?}"
    );
}

/// A safe permission pick (`plan`) preserved across archive -> unarchive must
/// still be recorded in the restored transcript when its offline write arrives
/// after unarchive completes.
#[tokio::test]
async fn safe_offline_permission_pick_waiting_across_archive_and_unarchive_is_recorded() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file, stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    stored.put("plan");
    let pause = runs.pause_next_offline_start();
    state.providers.permission_picked(Source::Acp, &id, "plan");
    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("entered")
        .expect("entered sender");

    state.providers.archive(Source::Acp, &id).await.expect("archive");
    runs.unarchive_acp(gate, &id).await.expect("unarchive");

    let _ = pause.release.send(());
    tokio::time::timeout(Duration::from_secs(5), pause.done)
        .await
        .expect("done")
        .expect("done sender");

    let choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice");
    assert_eq!(
        choice.permission.0.as_deref(),
        Some("plan"),
        "preserved safe permission pick must be recorded after archive+unarchive: {choice:?}"
    );
}

/// If a concurrent pick raced with archive and left `yolo` in stored picks
/// after archive completed, `ProviderRegistry::unarchive` must clear it before
/// restoring the session so stored picks, transcript `cliChoice`, and the next
/// cold resume all start from a safe mode; picking `yolo` again AFTER unarchive
/// must still take effect normally.
#[tokio::test]
async fn clashed_yolo_pick_is_cleared_on_unarchive_and_post_unarchive_pick_still_works() {
    let home = tempfile::tempdir().expect("tempdir");
    let (state, id, transcript_file, stored) = idle_acp_session_with_yolo_agent(home.path()).await;
    let runs = acp_of(&state);
    let gate = state.providers.gate();

    state.providers.archive(Source::Acp, &id).await.expect("archive");

    // Simulate a dangerous pick that raced past the route pre-check right as
    // archive ran and persisted `yolo` after archive's clear_permission.
    stored.put("yolo");
    assert_eq!(stored.0.lock().unwrap().as_deref(), Some("yolo"));

    state.providers.unarchive(Source::Acp, &id).await.expect("unarchive");

    // 1. Stored pick is cleared.
    assert_eq!(
        stored.0.lock().unwrap().as_deref(),
        None,
        "unarchive must clear any dangerous stored pick left over from an archive clash"
    );
    // 2. Transcript cliChoice is safe.
    let choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice after unarchive");
    assert_ne!(
        choice.permission.0.as_deref(),
        Some("yolo"),
        "unarchived transcript must not report yolo: {choice:?}"
    );
    // 3. Cold resume runs in safe mode, not yolo.
    let cold_opts = SendOptions {
        picks: droppen_provider::Picks {
            permission: stored.0.lock().unwrap().clone(),
            ..droppen_provider::Picks::default()
        },
        ..SendOptions::default()
    };
    runs.acp_send(gate, &id, "turn after unarchive", &cold_opts)
        .await
        .expect("cold send after unarchive");
    until("cold turn retired idle", || runs.acp_handle(&id).is_none()).await;
    let after_cold = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice after cold turn");
    assert_ne!(
        after_cold.permission.0.as_deref(),
        Some("yolo"),
        "cold resume after unarchive must run in safe mode: {after_cold:?}"
    );

    // 4. Picking `yolo` AFTER unarchive works normally.
    stored.put("yolo");
    state.providers.permission_picked(Source::Acp, &id, "yolo");
    until("post-unarchive yolo recorded", || runs.offline_permissions.is_idle()).await;
    let after_repick = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice after repick");
    assert_eq!(after_repick.permission.0.as_deref(), Some("yolo"));
    let yolo_opts = SendOptions {
        picks: droppen_provider::Picks {
            permission: stored.0.lock().unwrap().clone(),
            ..droppen_provider::Picks::default()
        },
        ..SendOptions::default()
    };
    runs.acp_send(gate, &id, "turn after post-unarchive yolo", &yolo_opts)
        .await
        .expect("cold send with post-unarchive yolo");
    until("yolo turn retired idle", || runs.acp_handle(&id).is_none()).await;
    let after_yolo_turn = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice after yolo turn");
    assert_eq!(after_yolo_turn.permission.0.as_deref(), Some("yolo"));
}
