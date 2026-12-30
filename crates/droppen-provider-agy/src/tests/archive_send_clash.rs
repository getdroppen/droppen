//! Deterministic regression tests for concurrent Antigravity send/cold-open
//! and archive/unarchive clashes and non-overwriting transcript moves.

use super::*;
use droppen_acp::runtime::Transcript;
use droppen_acp::transcript::Record;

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

#[derive(Default)]
struct AgyStoredPicks {
    permission: std::sync::Mutex<Option<String>>,
    on_clear: std::sync::Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl AgyStoredPicks {
    fn put(&self, permission: &str) {
        *self.permission.lock().unwrap() = Some(permission.to_string());
    }

    fn get(&self) -> Option<String> {
        self.permission.lock().unwrap().clone()
    }

    fn set_on_clear(&self, hook: impl Fn() + Send + 'static) {
        *self.on_clear.lock().unwrap() = Some(Box::new(hook));
    }

    fn clear_hook(&self) {
        *self.on_clear.lock().unwrap() = None;
    }
}

impl droppen_provider::PermissionPicks for AgyStoredPicks {
    fn fell_back(&self, _source: Source, _id: &str, permission: &str) {
        self.put(permission);
    }

    fn clear_permission(&self, _source: Source, _id: &str) {
        if let Some(hook) = self.on_clear.lock().unwrap().as_ref() {
            hook();
        }
        let mut held = self.permission.lock().unwrap();
        if held.as_deref().is_some_and(droppen_provider::models::is_dangerous_permission) {
            *held = None;
        }
    }
}

/// Archiving an Antigravity session does NOT modify the active transcript file
/// (so a failed archive leaves the active file byte-for-byte untouched). On
/// unarchive, any dangerous `config` permission (`turbo`) is cleared while
/// preserving `model`, `effort`, original record timestamp, file mtime, and
/// any safe permission selection (`plan`).
#[tokio::test]
async fn agy_archive_leaves_file_untouched_and_unarchive_clears_dangerous_config_preserving_timestamp_and_mtime() {
    let home = tempfile::tempdir().expect("tempdir");
    let (providers, id, active_file, archived_file, _guard) = idle_agy_session(home.path(), "turbo turn").await;

    let old_ts = "2025-02-03T04:05:06.000Z";
    let old_mtime = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_738_555_506);
    let mut transcript = Transcript::open_existing(&active_file).await.expect("open active");
    transcript
        .append(&[Record::Config {
            model: Some("gemini-pro"),
            effort: Some("high"),
            permission: Some("turbo"),
        }
        .stamped_at(Some(old_ts))])
        .await;
    drop(transcript);
    let active_bytes_before = std::fs::read(&active_file).expect("read active before");

    // Block `archive_file` with a regular file at the `archived` directory path.
    let archived_dir = archived_file.parent().unwrap();
    std::fs::write(archived_dir, b"blocker").expect("block archived dir");
    providers
        .archive(Source::Agy, &id)
        .await
        .expect_err("archive must fail when archived dir is blocked");
    assert_eq!(
        std::fs::read(&active_file).expect("read active after failed archive"),
        active_bytes_before,
        "failed archive must not modify the active Antigravity transcript"
    );
    std::fs::remove_file(archived_dir).expect("remove blocker");

    providers.archive(Source::Agy, &id).await.expect("archive succeeds");
    assert_eq!(
        std::fs::read(&archived_file).expect("archived bytes match active"),
        active_bytes_before,
        "Antigravity archive moves the transcript without modifying it"
    );

    std::fs::File::options()
        .write(true)
        .open(&archived_file)
        .expect("open archived for mtime")
        .set_modified(old_mtime)
        .expect("set mtime");

    providers.unarchive(Source::Agy, &id).await.expect("unarchive succeeds");
    let restored_choice = droppen_acp::transcript::read_cli_choice(&active_file)
        .await
        .expect("restored cli choice");
    assert_eq!(restored_choice.model.0.as_deref(), Some("gemini-pro"));
    assert_eq!(restored_choice.effort.0.as_deref(), Some("high"));
    assert_eq!(
        restored_choice.permission.0.as_deref(),
        None,
        "unarchive must clear dangerous turbo permission from Antigravity transcript"
    );
    assert_eq!(
        restored_choice.at.0.as_deref(),
        Some(old_ts),
        "unarchive clearing must preserve original config timestamp"
    );
    let mtime_after = std::fs::metadata(&active_file).expect("meta").modified().expect("mtime");
    assert_eq!(mtime_after, old_mtime, "unarchive clearing must preserve file mtime");

    // Safe permission (`plan`) is preserved untouched across archive + unarchive.
    let mut restored = Transcript::open_existing(&active_file).await.expect("open restored");
    restored
        .append(&[Record::Config {
            model: Some("gemini-pro"),
            effort: Some("high"),
            permission: Some("plan"),
        }
        .stamped_at(Some(old_ts))])
        .await;
    drop(restored);
    let safe_bytes = std::fs::read(&active_file).expect("safe bytes");

    providers.archive(Source::Agy, &id).await.expect("second archive succeeds");
    providers.unarchive(Source::Agy, &id).await.expect("second unarchive succeeds");
    assert_eq!(
        std::fs::read(&active_file).expect("safe bytes after unarchive"),
        safe_bytes,
        "safe permission transcript must stay byte-for-byte untouched"
    );
}

/// Unarchiving an Antigravity session clears both a dangerous stored pick left
/// behind by an archive/pick clash (BEFORE moving the file to active) and any
/// dangerous `config` record in the archived transcript, so stored picks,
/// transcript `cliChoice`, and the next cold open all run in safe mode;
/// picking `turbo` again after unarchive still spawns with
/// `--dangerously-skip-permissions`.
#[tokio::test]
async fn agy_unarchive_clears_clashed_pick_and_legacy_dangerous_transcript_then_allows_repick() {
    let home = tempfile::tempdir().expect("tempdir");
    let (providers, id, active_file, archived_file, _guard) = idle_agy_session(home.path(), "initial agy turn").await;
    let runs = providers.provider::<Agy>().expect("agy").runs.clone();
    let stored = Arc::new(AgyStoredPicks::default());
    runs.host.attach_picks(stored.clone());
    let log = home.path().join("agy-log.jsonl");

    providers.archive(Source::Agy, &id).await.expect("archive succeeds");

    // Simulate both: (a) a concurrent pick clash leaving `turbo` in stored
    // picks after archive, and (b) an archived transcript ending with
    // `Config { permission: "turbo" }`.
    stored.put("turbo");
    let old_ts = "2025-03-04T05:06:07.000Z";
    let mut legacy = Transcript::open_existing(&archived_file).await.expect("open archived");
    legacy
        .append(&[Record::Config {
            model: Some("gemini-pro"),
            effort: Some("medium"),
            permission: Some("turbo"),
        }
        .stamped_at(Some(old_ts))])
        .await;
    drop(legacy);

    // Assert `clear_permission` runs BEFORE `unarchive_file` moves the file.
    let cleared_while_archived = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let flag = cleared_while_archived.clone();
        let active_check = active_file.clone();
        let archived_check = archived_file.clone();
        stored.set_on_clear(move || {
            assert!(
                archived_check.exists() && !active_check.exists(),
                "clear_permission must run BEFORE unarchive moves the transcript to active"
            );
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    }

    providers.unarchive(Source::Agy, &id).await.expect("unarchive succeeds");
    stored.clear_hook();
    assert!(
        cleared_while_archived.load(std::sync::atomic::Ordering::SeqCst),
        "unarchive must invoke clear_permission before moving the transcript"
    );

    // 1. Stored pick is cleared.
    assert_eq!(stored.get(), None, "unarchive must clear clashed turbo pick");
    // 2. Transcript cliChoice is safe (model/effort/timestamp preserved).
    let restored_choice = droppen_acp::transcript::read_cli_choice(&active_file)
        .await
        .expect("restored choice");
    assert_eq!(restored_choice.model.0.as_deref(), Some("gemini-pro"));
    assert_eq!(restored_choice.effort.0.as_deref(), Some("medium"));
    assert_eq!(restored_choice.at.0.as_deref(), Some(old_ts));
    assert_eq!(
        restored_choice.permission.0.as_deref(),
        None,
        "unarchive must clear legacy dangerous transcript config"
    );
    // 3. Cold reopen runs WITHOUT `--dangerously-skip-permissions`.
    let log_before = std::fs::read_to_string(&log).unwrap_or_default().lines().count();
    let safe_opts = SendOptions {
        picks: droppen_provider::Picks {
            permission: stored.get(),
            ..droppen_provider::Picks::default()
        },
        ..SendOptions::default()
    };
    providers
        .send_to_session(Source::Agy, &id, None, "post-unarchive safe turn", &safe_opts)
        .await
        .expect("post-unarchive send");
    wait_turn_done(&providers, &id, 2, &log).await;
    let acp_spawns_safe: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .skip(log_before)
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry["cmd"] == "acp")
        .collect();
    assert!(!acp_spawns_safe.is_empty(), "expected a cold agy spawn after unarchive");
    assert!(
        acp_spawns_safe
            .iter()
            .all(|entry| !entry["args"].as_array().is_some_and(|args| args.iter().any(|a| a == "--dangerously-skip-permissions"))),
        "post-unarchive Antigravity cold resume must NOT enable turbo: {acp_spawns_safe:?}"
    );

    // Shut down idle process, pick `turbo` AFTER unarchive, and verify it takes effect.
    runs.handle_for_test(&id).expect("live handle").shutdown().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while runs.handle(&id).is_some() {
        assert!(tokio::time::Instant::now() < deadline, "agy handle did not exit");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    stored.put("turbo");
    let log_before_turbo = std::fs::read_to_string(&log).unwrap_or_default().lines().count();
    let turbo_opts = SendOptions {
        picks: droppen_provider::Picks {
            permission: stored.get(),
            ..droppen_provider::Picks::default()
        },
        ..SendOptions::default()
    };
    providers
        .send_to_session(Source::Agy, &id, None, "post-unarchive turbo turn", &turbo_opts)
        .await
        .expect("post-unarchive turbo send");
    wait_turn_done(&providers, &id, 3, &log).await;
    let acp_spawns_turbo: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .skip(log_before_turbo)
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry["cmd"] == "acp")
        .collect();
    assert!(
        acp_spawns_turbo
            .iter()
            .any(|entry| entry["args"].as_array().is_some_and(|args| args.iter().any(|a| a == "--dangerously-skip-permissions"))),
        "re-picking turbo after unarchive must enable --dangerously-skip-permissions: {acp_spawns_turbo:?}"
    );
}

/// Refused and duplicate/concurrent Antigravity unarchives must never clear an
/// active session's `turbo` pick or mutate either transcript file.
#[tokio::test]
async fn agy_refused_and_concurrent_unarchive_preserve_dangerous_pick_and_files() {
    let home = tempfile::tempdir().expect("tempdir");
    let (providers, id, active_file, archived_file, _guard) = idle_agy_session(home.path(), "initial agy turn").await;
    let runs = providers.provider::<Agy>().expect("agy").runs.clone();
    let stored = Arc::new(AgyStoredPicks::default());
    runs.host.attach_picks(stored.clone());

    // 1. Active session (not archived) keeps `turbo` when unarchive fails.
    stored.put("turbo");
    providers
        .unarchive(Source::Agy, &id)
        .await
        .expect_err("unarchive of active agy session must fail");
    assert_eq!(stored.get().as_deref(), Some("turbo"));

    // 2. Two-file session (distinct archived copy with dangerous config beside
    //    active copy) fails with "already active", keeps `turbo`, and leaves
    //    both files byte-for-byte untouched.
    std::fs::create_dir_all(archived_file.parent().unwrap()).expect("archived dir");
    let archived_seed = format!(
        "{{\"type\":\"session\",\"id\":\"{id}\"}}\n{{\"type\":\"config\",\"model\":\"gemini-pro\",\"permission\":\"turbo\",\"timestamp\":\"2025-01-01T00:00:00Z\"}}\n"
    );
    std::fs::write(&archived_file, archived_seed.as_bytes()).expect("seed archived copy");
    let active_bytes = std::fs::read(&active_file).expect("read active");
    let archived_bytes = std::fs::read(&archived_file).expect("read archived");

    let err = providers
        .unarchive(Source::Agy, &id)
        .await
        .expect_err("unarchive with existing active copy must fail");
    assert!(err.contains("already active"), "unexpected error: {err}");
    assert_eq!(stored.get().as_deref(), Some("turbo"));
    assert_eq!(std::fs::read(&active_file).expect("active untouched"), active_bytes);
    assert_eq!(std::fs::read(&archived_file).expect("archived untouched"), archived_bytes);

    // 3. Two concurrent unarchives: one wins and clears pre-archive turbo; a
    //    fresh `turbo` pick made after unarchive survives a late duplicate.
    std::fs::remove_file(&archived_file).expect("remove extra archived");
    providers.archive(Source::Agy, &id).await.expect("archive");
    stored.put("turbo");
    let (r1, r2) = tokio::join!(providers.unarchive(Source::Agy, &id), providers.unarchive(Source::Agy, &id));
    assert_ne!(r1.is_ok(), r2.is_ok(), "exactly one concurrent agy unarchive must succeed: r1={r1:?} r2={r2:?}");
    assert_eq!(stored.get(), None);

    stored.put("turbo");
    providers
        .unarchive(Source::Agy, &id)
        .await
        .expect_err("late duplicate agy unarchive must fail");
    assert_eq!(
        stored.get().as_deref(),
        Some("turbo"),
        "late duplicate unarchive must not drop freshly picked turbo"
    );
}
