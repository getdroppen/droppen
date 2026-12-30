use std::time::{Duration, SystemTime};

use droppen_base::time::{mtime_ms, now_ms};

use super::*;

fn sample_transcript(id: &str, agent: &str) -> String {
    format!(
        "{{\"type\":\"session\",\"id\":\"{id}\",\"agent\":\"{agent}\",\"agentSessionId\":\"a-1\",\"cwd\":\"/tmp\",\"timestamp\":\"2026-01-01T00:00:00Z\"}}\n\
         {{\"type\":\"user\",\"text\":\"hello world\",\"images\":[],\"files\":[],\"timestamp\":\"2026-01-01T00:00:01Z\"}}\n\
         {{\"type\":\"assistant\",\"text\":\"hi back\",\"timestamp\":\"2026-01-01T00:00:02Z\"}}\n"
    )
}

fn backdate(path: &Path) -> SystemTime {
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(old)
        .expect("set_modified");
    std::fs::metadata(path).expect("stat").modified().expect("modified")
}

#[test]
fn valid_agent_id_enforces_slug_rules() {
    assert!(valid_agent_id("my-agent-1"));
    assert!(valid_agent_id("0a"));
    assert!(!valid_agent_id(""));
    assert!(!valid_agent_id("-leading"));
    assert!(!valid_agent_id("Upper"));
    assert!(!valid_agent_id("has_under"));
    assert!(!valid_agent_id(&"a".repeat(MAX_AGENT_ID + 1)));
}

#[tokio::test]
async fn flat_store_locate_archive_unarchive_and_purge() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = TranscriptStore::of(&paths, "agy-transcripts", Layout::Flat);
    let id = "11111111-2222-3333-4444-555555555555";
    let path = store.flat_file(id).expect("valid flat path");
    tokio::fs::create_dir_all(path.parent().unwrap()).await.unwrap();
    tokio::fs::write(&path, sample_transcript(id, "agy")).await.unwrap();

    assert_eq!(store.locate_flat(id).await, Some(path.clone()));
    assert!(store.has_any_active().await);
    assert_eq!(store.disk_presence(id).await, DiskPresence::Present);
    assert_eq!(store.disk_presence("../escape").await, DiskPresence::Missing);
    assert!(store.find_session(&paths, Source::Agy, id).await.is_some());
    assert_eq!(store.list_sessions(&paths, Source::Agy, false, None).await.len(), 1);

    // Archive moves file under archived/ and preserves disk presence.
    let archived = store.flat_archived_file(id).expect("archived path");
    archive_file(&path, &archived).await.expect("archive");
    assert!(store.locate_flat(id).await.is_none());
    assert!(!store.has_any_active().await);
    assert_eq!(store.locate_flat_archived(id).await, Some(archived.clone()));
    assert_eq!(store.disk_presence(id).await, DiskPresence::Present);
    assert_eq!(store.list_sessions(&paths, Source::Agy, true, None).await.len(), 1);

    // Purge with skip=true keeps it; skip=false deletes it when cutoff is in the future.
    let future_ms = i64::MAX / 2;
    let skipped = store.purge_archived(future_ms, &|_| true).await;
    assert_eq!(skipped.sessions, 0);
    assert!(store.locate_flat_archived(id).await.is_some());

    // Unarchive restores active path.
    unarchive_file(&archived, &path).await.expect("unarchive");
    assert!(store.locate_flat(id).await.is_some());
    assert!(store.locate_flat_archived(id).await.is_none());

    archive_file(&path, &archived).await.expect("re-archive");
    let purged = store.purge_archived(future_ms, &|_| false).await;
    assert_eq!(purged.sessions, 1);
    assert_eq!(store.disk_presence(id).await, DiskPresence::Missing);
}

#[tokio::test]
async fn per_agent_store_discovers_and_archives_across_agents() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = TranscriptStore::of(&paths, "acp-transcripts", Layout::PerAgent);
    let id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let agent_dir = store.agent_dir("alpha").expect("valid agent");
    tokio::fs::create_dir_all(&agent_dir).await.unwrap();
    let file = agent_dir.join(format!("{id}.jsonl"));
    tokio::fs::write(&file, sample_transcript(id, "alpha")).await.unwrap();

    assert_eq!(store.agent_dirs().await, vec!["alpha"]);
    assert_eq!(store.locate_agent(id).await, Some(("alpha".to_string(), file.clone())));
    assert_eq!(store.disk_presence(id).await, DiskPresence::Present);

    let archived = agent_dir.join("archived").join(format!("{id}.jsonl"));
    archive_file(&file, &archived).await.expect("archive");
    assert!(store.locate_agent(id).await.is_none());
    assert_eq!(store.locate_agent_archived(id).await.map(|(a, _)| a), Some("alpha".to_string()));
}

#[tokio::test]
async fn archive_file_refuses_to_overwrite_existing_archived_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let active = dir.path().join("sess.jsonl");
    let archived = dir.path().join("archived").join("sess.jsonl");
    tokio::fs::create_dir_all(archived.parent().unwrap()).await.unwrap();
    let active_bytes = b"{\"type\":\"session\",\"text\":\"active\"}\n";
    let archived_bytes = b"{\"type\":\"session\",\"text\":\"original-archived\"}\n";
    tokio::fs::write(&active, active_bytes).await.unwrap();
    tokio::fs::write(&archived, archived_bytes).await.unwrap();
    let original_active_mtime = backdate(&active);

    let err = archive_file(&active, &archived)
        .await
        .expect_err("archive_file must refuse to overwrite an existing archived transcript");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "unexpected error: {err}");
    assert!(
        err.to_string().contains("archived"),
        "error should explain that an archived copy already exists: {err}"
    );
    assert_eq!(tokio::fs::read(&active).await.unwrap(), active_bytes);
    assert_eq!(tokio::fs::read(&archived).await.unwrap(), archived_bytes);
    assert_eq!(
        std::fs::metadata(&active).unwrap().modified().unwrap(),
        original_active_mtime,
        "collision must leave active transcript mtime unchanged"
    );
}

#[tokio::test]
async fn unarchive_file_refuses_to_overwrite_existing_active_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let active = dir.path().join("sess.jsonl");
    let archived = dir.path().join("archived").join("sess.jsonl");
    tokio::fs::create_dir_all(archived.parent().unwrap()).await.unwrap();
    let active_bytes = b"{\"type\":\"session\",\"text\":\"active\"}\n";
    let archived_bytes = b"{\"type\":\"session\",\"text\":\"original-archived\"}\n";
    tokio::fs::write(&active, active_bytes).await.unwrap();
    tokio::fs::write(&archived, archived_bytes).await.unwrap();

    let err = unarchive_file(&archived, &active)
        .await
        .expect_err("unarchive_file must refuse to overwrite an existing active transcript");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "unexpected error: {err}");
    assert_eq!(tokio::fs::read(&active).await.unwrap(), active_bytes);
    assert_eq!(tokio::fs::read(&archived).await.unwrap(), archived_bytes);
}

#[tokio::test]
async fn archive_and_unarchive_complete_when_destination_is_same_hard_linked_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let active = dir.path().join("sess.jsonl");
    let archived = dir.path().join("archived").join("sess.jsonl");
    tokio::fs::create_dir_all(archived.parent().unwrap()).await.unwrap();
    let bytes = b"{\"type\":\"session\",\"text\":\"shared-inode\"}\n";
    tokio::fs::write(&active, bytes).await.unwrap();

    // Archive direction: active and archived are hard links to the same file.
    std::fs::hard_link(&active, &archived).unwrap();
    archive_file(&active, &archived)
        .await
        .expect("archive_file must finish moving when destination is same hard-linked file");
    assert!(!active.exists(), "source link must be removed");
    assert_eq!(tokio::fs::read(&archived).await.unwrap(), bytes);

    // Unarchive direction: archived and active are hard links to the same file.
    std::fs::hard_link(&archived, &active).unwrap();
    unarchive_file(&archived, &active)
        .await
        .expect("unarchive_file must finish moving when destination is same hard-linked file");
    assert!(!archived.exists(), "archived link must be removed");
    assert_eq!(tokio::fs::read(&active).await.unwrap(), bytes);
}

#[cfg(unix)]
#[test]
fn same_hard_linked_identity_requires_nonzero_inode_links_size_and_mtime() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let base = FileIdentity {
        dev: 7,
        ino: 42,
        nlink: 2,
        size: 128,
        modified: now,
    };
    assert!(base.same_hard_linked(base));
    assert!(!FileIdentity { ino: 0, ..base }.same_hard_linked(FileIdentity { ino: 0, ..base }));
    assert!(!base.same_hard_linked(FileIdentity { dev: 8, ..base }));
    assert!(!base.same_hard_linked(FileIdentity { ino: 43, ..base }));
    assert!(!FileIdentity { nlink: 1, ..base }.same_hard_linked(base));
    assert!(!base.same_hard_linked(FileIdentity { nlink: 1, ..base }));
    assert!(!base.same_hard_linked(FileIdentity { size: 129, ..base }));
    assert!(!base.same_hard_linked(FileIdentity {
        modified: now + Duration::from_secs(1),
        ..base
    }));
    let dir = tempfile::tempdir().expect("tempdir");
    let existing = dir.path().join("exists.jsonl");
    std::fs::write(&existing, b"ok\n").unwrap();
    assert!(!same_hard_linked_file(&existing, &dir.path().join("missing.jsonl")));
}

#[test]
fn fallback_move_refuses_different_existing_destination_in_both_directions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let active = dir.path().join("sess.jsonl");
    let archived = dir.path().join("archived").join("sess.jsonl");
    std::fs::create_dir_all(archived.parent().unwrap()).unwrap();
    let active_bytes = b"{\"type\":\"session\",\"text\":\"active\"}\n";
    let archived_bytes = b"{\"type\":\"session\",\"text\":\"archived\"}\n";
    std::fs::write(&active, active_bytes).unwrap();
    std::fs::write(&archived, archived_bytes).unwrap();

    let arch_err = link_and_unlink_no_replace(&active, &archived, ARCHIVE_EXISTS_MSG)
        .expect_err("fallback archive must refuse overwriting distinct file");
    assert_eq!(arch_err.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(arch_err.to_string().contains("archived"), "unexpected error: {arch_err}");
    assert_eq!(std::fs::read(&active).unwrap(), active_bytes);
    assert_eq!(std::fs::read(&archived).unwrap(), archived_bytes);

    let unarch_err = link_and_unlink_no_replace(&archived, &active, UNARCHIVE_EXISTS_MSG)
        .expect_err("fallback unarchive must refuse overwriting distinct file");
    assert_eq!(unarch_err.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(unarch_err.to_string().contains("active"), "unexpected error: {unarch_err}");
    assert_eq!(std::fs::read(&active).unwrap(), active_bytes);
    assert_eq!(std::fs::read(&archived).unwrap(), archived_bytes);
}

#[test]
fn fallback_move_completes_when_destination_is_same_hard_linked_file_in_both_directions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let active = dir.path().join("sess.jsonl");
    let archived = dir.path().join("archived").join("sess.jsonl");
    std::fs::create_dir_all(archived.parent().unwrap()).unwrap();
    let bytes = b"{\"type\":\"session\",\"text\":\"half-moved\"}\n";
    std::fs::write(&active, bytes).unwrap();

    // Single link (same path) must be refused and kept intact.
    let same_path_err = link_and_unlink_no_replace(&active, &active, ARCHIVE_EXISTS_MSG)
        .expect_err("fallback move must refuse same path with nlink == 1");
    assert_eq!(same_path_err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&active).unwrap(), bytes);

    // Archive direction.
    std::fs::hard_link(&active, &archived).unwrap();
    link_and_unlink_no_replace(&active, &archived, ARCHIVE_EXISTS_MSG).expect("fallback archive completes");
    assert!(!active.exists());
    assert_eq!(std::fs::read(&archived).unwrap(), bytes);

    // Unarchive direction.
    std::fs::hard_link(&archived, &active).unwrap();
    link_and_unlink_no_replace(&archived, &active, UNARCHIVE_EXISTS_MSG).expect("fallback unarchive completes");
    assert!(!archived.exists());
    assert_eq!(std::fs::read(&active).unwrap(), bytes);
}

#[test]
fn fallback_move_keeps_both_files_when_source_unlink_fails_and_source_remains() {
    for (msg, direction) in [(ARCHIVE_EXISTS_MSG, "archive"), (UNARCHIVE_EXISTS_MSG, "unarchive")] {
        let dir = tempfile::tempdir().expect("tempdir");
        let from = dir.path().join("from.jsonl");
        let to = dir.path().join("to.jsonl");
        let bytes = format!("{{\"direction\":\"{direction}\"}}\n").into_bytes();
        std::fs::write(&from, &bytes).unwrap();

        let err = link_and_unlink_no_replace_with(&from, &to, msg, |_| {
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        })
        .expect_err("non-NotFound unlink error must propagate");
        assert_eq!(err.raw_os_error(), Some(libc::EIO), "{direction}: unexpected error {err}");
        assert_eq!(std::fs::read(&from).unwrap(), bytes, "{direction}: source must remain intact");
        assert_eq!(std::fs::read(&to).unwrap(), bytes, "{direction}: destination must never be deleted");

        // A subsequent retry finishes cleanly because both links share the same inode.
        link_and_unlink_no_replace(&from, &to, msg).expect("retry after unlink failure must recover");
        assert!(!from.exists(), "{direction}: retry must unlink source");
        assert_eq!(std::fs::read(&to).unwrap(), bytes, "{direction}: destination intact after retry");
    }
}

#[test]
fn fallback_move_handles_unlink_not_found_and_unlink_error_after_removal() {
    for (msg, direction) in [(ARCHIVE_EXISTS_MSG, "archive"), (UNARCHIVE_EXISTS_MSG, "unarchive")] {
        // Case 1: source was already removed and unlink reports ENOENT -> treat as success.
        let dir = tempfile::tempdir().expect("tempdir");
        let from = dir.path().join("from.jsonl");
        let to = dir.path().join("to.jsonl");
        let bytes = format!("{{\"case\":\"not-found\",\"direction\":\"{direction}\"}}\n").into_bytes();
        std::fs::write(&from, &bytes).unwrap();

        link_and_unlink_no_replace_with(&from, &to, msg, |path| {
            std::fs::remove_file(path)?;
            Err(std::io::Error::from_raw_os_error(libc::ENOENT))
        })
        .expect("NotFound after hard_link means source is already gone and move succeeded");
        assert!(!from.exists(), "{direction}: source is gone");
        assert_eq!(std::fs::read(&to).unwrap(), bytes, "{direction}: destination must remain intact");

        // Case 2: source was removed on disk but unlink reports EIO (e.g. lost NFS reply)
        // -> propagate error, NEVER delete destination!
        let dir2 = tempfile::tempdir().expect("tempdir");
        let from2 = dir2.path().join("from.jsonl");
        let to2 = dir2.path().join("to.jsonl");
        let bytes2 = format!("{{\"case\":\"eio-after-unlink\",\"direction\":\"{direction}\"}}\n").into_bytes();
        std::fs::write(&from2, &bytes2).unwrap();

        let err = link_and_unlink_no_replace_with(&from2, &to2, msg, |path| {
            std::fs::remove_file(path)?;
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        })
        .expect_err("EIO must propagate");
        assert_eq!(err.raw_os_error(), Some(libc::EIO), "{direction}: unexpected error {err}");
        assert!(!from2.exists(), "{direction}: source was already removed");
        assert_eq!(
            std::fs::read(&to2).unwrap(),
            bytes2,
            "{direction}: destination must survive unlink error even after source disappeared"
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn noreplace_unsupported_classifies_all_four_os_errors() {
    for code in [libc::ENOSYS, libc::EOPNOTSUPP, libc::ENOTSUP, libc::EINVAL] {
        let err = std::io::Error::from_raw_os_error(code);
        assert!(is_noreplace_unsupported(&err), "errno {code} must trigger fallback");
    }
    for code in [libc::EEXIST, libc::ENOENT, libc::EACCES, libc::EIO] {
        let err = std::io::Error::from_raw_os_error(code);
        assert!(!is_noreplace_unsupported(&err), "errno {code} must not trigger fallback");
    }
}

#[tokio::test]
async fn store_purge_skips_archived_copy_when_active_exists_in_both_layouts() {
    for (subdir, layout) in [("agy-transcripts", Layout::Flat), ("acp-transcripts", Layout::PerAgent)] {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        let store = TranscriptStore::of(&paths, subdir, layout);
        let id = "22222222-3333-4444-5555-666666666666";
        let (active, archived) = match layout {
            Layout::Flat => (
                store.flat_file(id).expect("flat active"),
                store.flat_archived_file(id).expect("flat archived"),
            ),
            Layout::PerAgent => {
                let agent_dir = store.agent_dir("alpha").expect("agent dir");
                (
                    agent_dir.join(format!("{id}.jsonl")),
                    agent_dir.join("archived").join(format!("{id}.jsonl")),
                )
            }
        };
        std::fs::create_dir_all(archived.parent().unwrap()).expect("archived dir");
        std::fs::write(&active, b"active-transcript\n").expect("active");
        std::fs::write(&archived, b"original-archived\n").expect("archived");
        backdate(&archived);

        let purged = store.purge_archived(now_ms() - 60_000, &|_| false).await;
        assert_eq!(purged.sessions, 0, "{layout:?}: active sibling must protect archived copy");
        assert_eq!(
            std::fs::read(&archived).expect("archived kept"),
            b"original-archived\n"
        );
    }
}

#[tokio::test]
async fn archive_file_updates_mtime_before_file_appears_in_archived_dir() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = TranscriptStore::of(&paths, "agy-transcripts", Layout::Flat);
    let id = "33333333-4444-5555-6666-777777777777";
    let active = store.flat_file(id).expect("active");
    let archived = store.flat_archived_file(id).expect("archived");
    std::fs::create_dir_all(archived.parent().unwrap()).expect("archived dir");
    std::fs::write(&active, sample_transcript(id, "agy")).expect("active");
    backdate(&active);

    let before_ms = now_ms();
    let mut observed_fresh_before_move = false;
    let mut observed_fresh_right_after_rename = false;

    archive_file_sync_with(
        &active,
        &archived,
        |file, time| file.set_modified(time),
        |src, dst| {
            assert!(!dst.exists(), "destination must not exist before move");
            let src_mtime = mtime_ms(&std::fs::metadata(src).expect("stat src")) as i64;
            assert!(
                src_mtime >= before_ms - 2_000,
                "source mtime must already be fresh before moving into archived/ (got {src_mtime}, before {before_ms})"
            );
            observed_fresh_before_move = true;

            rename_no_replace_outcome(src, dst, ARCHIVE_EXISTS_MSG)?;

            // Immediately after rename (simulating a concurrent purge or a crash
            // right after rename), the archived file already carries the new mtime.
            let dst_mtime = mtime_ms(&std::fs::metadata(dst).expect("stat dst")) as i64;
            assert!(
                dst_mtime >= before_ms - 2_000,
                "archived mtime must already be fresh the instant rename finishes (got {dst_mtime}, before {before_ms})"
            );
            observed_fresh_right_after_rename = true;
            Ok(())
        },
    )
    .expect("archive succeeds");

    assert!(observed_fresh_before_move && observed_fresh_right_after_rename);
    let purged = store.purge_archived(before_ms - 60_000, &|_| false).await;
    assert_eq!(purged.sessions, 0, "freshly archived stale transcript must survive immediate purge");
    assert!(archived.exists());
}

#[test]
fn archive_file_refuses_to_move_when_set_modified_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let active = dir.path().join("sess.jsonl");
    let archived = dir.path().join("archived").join("sess.jsonl");
    std::fs::create_dir_all(archived.parent().unwrap()).expect("archived dir");
    let bytes = b"{\"type\":\"session\",\"text\":\"keep-active\"}\n";
    std::fs::write(&active, bytes).expect("active");
    let original_mtime = backdate(&active);

    let mut move_called = false;
    let err = archive_file_sync_with(
        &active,
        &archived,
        |_file, _time| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "cannot stamp mtime")),
        |_src, _dst| {
            move_called = true;
            Ok(())
        },
    )
    .expect_err("failed mtime stamp must fail archive");

    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(!move_called, "file must not be moved when mtime update fails");
    assert!(!archived.exists(), "archived destination must not be created");
    assert_eq!(std::fs::read(&active).expect("active bytes"), bytes);
    assert_eq!(
        std::fs::metadata(&active).expect("stat").modified().expect("mtime"),
        original_mtime
    );
}

#[test]
fn archive_file_restores_original_mtime_when_move_fails_before_linking() {
    let dir = tempfile::tempdir().expect("tempdir");
    let active = dir.path().join("sess.jsonl");
    let archived = dir.path().join("archived").join("sess.jsonl");
    std::fs::create_dir_all(archived.parent().unwrap()).expect("archived dir");
    let bytes = b"{\"type\":\"session\",\"text\":\"stay-in-order\"}\n";
    std::fs::write(&active, bytes).expect("active");
    let original_mtime = backdate(&active);

    let err = archive_file_sync_with(
        &active,
        &archived,
        |file, time| file.set_modified(time),
        |_src, _dst| Err(MoveFailure::Unmoved(std::io::Error::from_raw_os_error(libc::EIO))),
    )
    .expect_err("move failure must propagate");

    assert_eq!(err.raw_os_error(), Some(libc::EIO));
    assert!(!archived.exists());
    assert_eq!(std::fs::read(&active).expect("active intact"), bytes);
    assert_eq!(
        std::fs::metadata(&active).expect("stat").modified().expect("mtime"),
        original_mtime,
        "failed move before linking must restore original active mtime"
    );
}

#[tokio::test]
async fn archive_file_fallback_unlink_error_after_source_removed_keeps_fresh_mtime_against_purge() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = TranscriptStore::of(&paths, "agy-transcripts", Layout::Flat);
    let id = "44444444-5555-6666-7777-888888888888";
    let active = store.flat_file(id).expect("active");
    let archived = store.flat_archived_file(id).expect("archived");
    std::fs::create_dir_all(archived.parent().unwrap()).expect("archived dir");
    let bytes = sample_transcript(id, "agy").into_bytes();
    std::fs::write(&active, &bytes).expect("active");
    backdate(&active);

    let before_ms = now_ms();
    let err = archive_file_sync_with(
        &active,
        &archived,
        |file, time| file.set_modified(time),
        |src, dst| {
            link_and_unlink_no_replace_outcome(src, dst, ARCHIVE_EXISTS_MSG, |path| {
                std::fs::remove_file(path)?;
                Err(std::io::Error::from_raw_os_error(libc::EIO))
            })
        },
    )
    .expect_err("unlink EIO after source removal must propagate");

    assert_eq!(err.raw_os_error(), Some(libc::EIO));
    assert!(!active.exists(), "source was already removed before EIO");
    assert_eq!(std::fs::read(&archived).expect("archived intact"), bytes);
    let archived_mtime = mtime_ms(&std::fs::metadata(&archived).expect("stat archived")) as i64;
    assert!(
        archived_mtime >= before_ms - 2_000,
        "archived file must keep fresh mtime after unlink EIO (got {archived_mtime}, before {before_ms})"
    );

    let purged = store.purge_archived(before_ms - 60_000, &|_| false).await;
    assert_eq!(
        purged.sessions, 0,
        "archived copy left by fallback unlink error must not be deleted on next purge"
    );
    assert!(archived.exists());

    // Sibling case: source unlink fails with EIO while source STILL exists on disk.
    // Both links share the fresh inode mtime, purge keeps the archived copy even
    // past the cutoff (active sibling guard), and a retry finishes cleanly.
    let id2 = "44444444-5555-6666-7777-888888888889";
    let active2 = store.flat_file(id2).expect("active2");
    let archived2 = store.flat_archived_file(id2).expect("archived2");
    let bytes2 = sample_transcript(id2, "agy").into_bytes();
    std::fs::write(&active2, &bytes2).expect("active2");
    backdate(&active2);

    let err2 = archive_file_sync_with(
        &active2,
        &archived2,
        |file, time| file.set_modified(time),
        |src, dst| {
            link_and_unlink_no_replace_outcome(src, dst, ARCHIVE_EXISTS_MSG, |_| {
                Err(std::io::Error::from_raw_os_error(libc::EIO))
            })
        },
    )
    .expect_err("unlink EIO while source remains must propagate");
    assert_eq!(err2.raw_os_error(), Some(libc::EIO));
    assert!(active2.exists() && archived2.exists());
    let archived2_mtime = mtime_ms(&std::fs::metadata(&archived2).expect("stat archived2")) as i64;
    assert!(archived2_mtime >= before_ms - 2_000);
    let purged_both = store.purge_archived(i64::MAX / 2, &|_| false).await;
    assert_eq!(
        purged_both.ids,
        [id],
        "only the first archived copy without an active sibling may be purged; half-moved copy must survive"
    );
    assert!(archived2.exists(), "active sibling must protect half-moved archived copy");

    archive_file(&active2, &archived2).await.expect("retry archive finishes");
    assert!(!active2.exists() && archived2.exists());
    assert_eq!(std::fs::read(&archived2).expect("archived2 intact"), bytes2);
    let purged_after_retry = store.purge_archived(before_ms - 60_000, &|_| false).await;
    assert_eq!(purged_after_retry.sessions, 0, "retried archive must retain fresh mtime");
}

#[tokio::test]
async fn unarchive_and_rearchive_resets_retention_clock() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let store = TranscriptStore::of(&paths, "agy-transcripts", Layout::Flat);
    let id = "55555555-6666-7777-8888-999999999999";
    let active = store.flat_file(id).expect("active");
    let archived = store.flat_archived_file(id).expect("archived");
    std::fs::create_dir_all(active.parent().unwrap()).expect("active dir");
    std::fs::write(&active, sample_transcript(id, "agy")).expect("active");

    archive_file(&active, &archived).await.expect("first archive");
    backdate(&archived);

    unarchive_file(&archived, &active).await.expect("unarchive");
    assert!(active.exists() && !archived.exists());

    let before_rearchive_ms = now_ms();
    archive_file(&active, &archived).await.expect("re-archive");

    let kept = store.purge_archived(before_rearchive_ms - 60_000, &|_| false).await;
    assert_eq!(kept.sessions, 0, "re-archiving must reset the retention timer");
    assert!(archived.exists());

    let purged = store.purge_archived(i64::MAX / 2, &|_| false).await;
    assert_eq!(purged.sessions, 1);
    assert!(!archived.exists());
}
