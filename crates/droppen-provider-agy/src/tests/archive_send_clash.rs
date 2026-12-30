//! Deterministic regression tests for concurrent Antigravity send/cold-open
//! and archive/unarchive clashes and non-overwriting transcript moves.

use super::*;

async fn idle_agy_session(home: &Path, first_text: &str) -> (Arc<ProviderRegistry>, String, PathBuf, PathBuf, crate::testing::AgyBinGuard) {
    let bin = home.join("bin");
    let work = home.join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.join("agy-log.jsonl");
    let (paths, _accounts, providers) = setup_agy_providers(home);
    let agy_bin = install_fake_agy(&bin, &log, None);
    let guard = crate::testing::AgyBinGuard::for_home(home, &agy_bin);
    let agy = providers.provider::<Agy>().expect("agy provider");
    let runs = agy.runs.clone();

    let work_str = work.to_string_lossy().into_owned();
    let id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: first_text,
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start agy session");

    wait_turn_done(&providers, &id, 1, &log).await;
    runs.handle_for_test(&id).expect("live agy handle").shutdown().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while runs.handle(&id).is_some() {
        assert!(tokio::time::Instant::now() < deadline, "agy session did not exit");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let store = agy_store(&paths);
    let active_file = store.locate_flat(&id).await.expect("active transcript");
    let archived_file = store.flat_archived_file(&id).expect("archived path");
    (providers, id, active_file, archived_file, guard)
}

/// Archiving a resting Antigravity session before `send_to_session` acquires
/// `SpawnGate` must refuse the send with an archived error, leave no new active
/// file or leftover handle, keep the archived file intact, and unarchive cleanly.
#[tokio::test]
async fn agy_send_archived_before_gate_is_refused_without_recreating_transcript() {
    let home = tempfile::tempdir().expect("tempdir");
    let (providers, id, active_file, archived_file, _guard) = idle_agy_session(home.path(), "original agy turn").await;
    let runs = providers.provider::<Agy>().expect("agy").runs.clone();
    let original_bytes = std::fs::read(&active_file).expect("read original bytes");

    let pause = runs.pause_next_send_before_gate();
    let steps_before = runs.host.steps().len();
    let send_task = {
        let providers = providers.clone();
        let id = id.clone();
        tokio::spawn(async move {
            providers
                .send_to_session(Source::Agy, &id, None, "after archive", &SendOptions::default())
                .await
        })
    };

    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("send paused before gate")
        .expect("entered sender");

    providers.archive(Source::Agy, &id).await.expect("archive succeeds");
    assert!(!active_file.exists(), "active transcript moved");
    assert_eq!(std::fs::read(&archived_file).expect("archived bytes"), original_bytes);

    let _ = pause.release.send(());
    let err = tokio::time::timeout(Duration::from_secs(5), send_task)
        .await
        .expect("send finished")
        .expect("join send")
        .expect_err("send to archived agy session must be refused");
    assert!(
        err.to_string().contains("archived"),
        "expected archived refusal, got: {err}"
    );

    assert!(!active_file.exists(), "refused send must not recreate active transcript");
    assert!(runs.handle(&id).is_none(), "refused send must not leave a handle behind");
    assert!(
        runs.host.steps()[steps_before..].iter().all(|s| s.what != "agent placeholder"),
        "refused send must not insert a placeholder for an archived session"
    );
    assert_eq!(std::fs::read(&archived_file).expect("archived untouched"), original_bytes);

    providers.unarchive(Source::Agy, &id).await.expect("unarchive succeeds");
    assert_eq!(std::fs::read(&active_file).expect("restored bytes"), original_bytes);
}

/// Archiving or unarchiving an Antigravity session when the destination file
/// already exists must fail without modifying either file.
#[tokio::test]
async fn agy_archive_and_unarchive_refuse_to_overwrite_existing_file() {
    let home = tempfile::tempdir().expect("tempdir");
    let (providers, id, active_file, archived_file, _guard) = idle_agy_session(home.path(), "active agy copy").await;

    std::fs::create_dir_all(archived_file.parent().unwrap()).expect("archived dir");
    let existing_archived = b"{\"type\":\"session\",\"id\":\"existing\"}\n{\"type\":\"user\",\"text\":\"preserved agy conversation\"}\n";
    std::fs::write(&archived_file, existing_archived).expect("seed archived file");
    let active_bytes = std::fs::read(&active_file).expect("read active bytes");

    let arch_err = providers
        .archive(Source::Agy, &id)
        .await
        .expect_err("archive must refuse to overwrite existing archived transcript");
    assert!(
        arch_err.contains("archived") && arch_err.contains("already exists"),
        "unexpected archive error: {arch_err}"
    );
    assert_eq!(std::fs::read(&active_file).expect("active untouched"), active_bytes);
    assert_eq!(std::fs::read(&archived_file).expect("archived untouched"), existing_archived);

    let unarch_err = providers
        .unarchive(Source::Agy, &id)
        .await
        .expect_err("unarchive must refuse to overwrite existing active transcript");
    assert!(
        unarch_err.contains("already active"),
        "unexpected unarchive error: {unarch_err}"
    );
    assert_eq!(std::fs::read(&active_file).expect("active untouched after unarchive"), active_bytes);
    assert_eq!(
        std::fs::read(&archived_file).expect("archived untouched after unarchive"),
        existing_archived
    );
}

/// Cold-opening an Antigravity session whose transcript disappears before
/// `cold_open_session` opens the file must fail without recreating it.
#[tokio::test]
async fn agy_cold_open_with_missing_transcript_fails_without_creating_new_file() {
    let home = tempfile::tempdir().expect("tempdir");
    let (providers, id, active_file, _archived_file, _guard) = idle_agy_session(home.path(), "original agy turn").await;
    let runs = providers.provider::<Agy>().expect("agy").runs.clone();

    let pause = runs.pause_next_cold_open_before_transcript();
    let send_task = {
        let providers = providers.clone();
        let id = id.clone();
        tokio::spawn(async move {
            providers
                .send_to_session(Source::Agy, &id, None, "reopen turn", &SendOptions::default())
                .await
        })
    };

    tokio::time::timeout(Duration::from_secs(5), pause.entered)
        .await
        .expect("cold open paused before opening transcript")
        .expect("entered sender");

    std::fs::remove_file(&active_file).expect("remove transcript before open");
    let _ = pause.release.send(());

    let err = tokio::time::timeout(Duration::from_secs(10), send_task)
        .await
        .expect("send finished")
        .expect("join send")
        .expect_err("cold open must fail when transcript is missing");
    assert!(
        err.to_string().contains("missing") || err.to_string().contains("cannot open"),
        "unexpected error: {err}"
    );
    assert!(!active_file.exists(), "failed cold open must not recreate missing transcript file");
    assert!(runs.handle(&id).is_none(), "failed cold open must clean up placeholder");
}
