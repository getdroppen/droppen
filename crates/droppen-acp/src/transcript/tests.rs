use droppen_instance::paths::Paths;
use droppen_sessions::resume::{Resumable, ResumableLines, Resumed};
use droppen_sessions::util::TranscriptItem;

use super::{parse_transcript, read_acp_context, read_cli_choice, read_latest_header, valid_id, AcpResumable};

#[tokio::test]
async fn resumable_parse_matches_whole_parse_across_deltas_and_refines() {
    let dir = std::env::temp_dir().join(format!("droppen-acp-resume-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tempdir");
    let path = dir.join("sess.jsonl");
    let paths = Paths::new(dir.clone());

    let chunks = [
        "{\"type\":\"session\",\"id\":\"s1\",\"agent\":\"agy\",\"agentSessionId\":\"a1\",\"cwd\":\"/tmp\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n\
             {\"type\":\"user\",\"text\":\"hi\",\"images\":[],\"files\":[],\"timestamp\":\"2026-01-01T00:00:01Z\"}\n\
             {\"type\":\"delta\",\"kind\":\"text\",\"text\":\"Hel\",\"timestamp\":\"2026-01-01T00:00:02Z\"}\n",
        "{\"type\":\"delta\",\"kind\":\"text\",\"text\":\"lo!\",\"timestamp\":\"2026-01-01T00:00:03Z\"}\n",
        "{\"type\":\"assistant\",\"text\":\"Hello!\",\"timestamp\":\"2026-01-01T00:00:04Z\"}\n\
             {\"type\":\"tool_call\",\"id\":\"c1\",\"title\":\"Read\",\"kind\":\"read\",\"timestamp\":\"2026-01-01T00:00:05Z\"}\n",
        "{\"type\":\"tool_call\",\"id\":\"c1\",\"title\":\"Read main.rs\",\"kind\":\"read\",\"input\":{\"toolSummary\":\"Read main.rs\"},\"refine\":true,\"timestamp\":\"2026-01-01T00:00:06Z\"}\n\
             {\"type\":\"tool_result\",\"id\":\"c1\",\"status\":\"completed\",\"output\":\"fn main() {}\",\"timestamp\":\"2026-01-01T00:00:07Z\"}\n\
             {\"type\":\"turn_end\",\"stopReason\":\"end_turn\",\"timestamp\":\"2026-01-01T00:00:08Z\"}\n",
    ];

    let mut content = String::new();
    let mut prev: Option<Resumed> = None;
    for chunk in chunks {
        content.push_str(chunk);
        tokio::fs::write(&path, &content).await.expect("write");

        let resumed = match prev.take() {
            None => {
                let lines = ResumableLines::open(&path).await.expect("open");
                AcpResumable.read(&paths, &path, lines).await.expect("read")
            }
            Some(last) => {
                let lines = ResumableLines::reopen(&path, &last.point, droppen_sessions::resume::READ_ON_MAX)
                    .await
                    .expect("reopen io")
                    .expect("reopen match");
                AcpResumable
                    .resume(&paths, &path, lines, last.items, last.state)
                    .await
                    .expect("resume io")
                    .expect("resume some")
            }
        };
        let whole = parse_transcript(&path).await.expect("whole parse");
        let resumed_items: Vec<TranscriptItem> = resumed.items.iter().map(|i| (**i).clone()).collect();
        assert_eq!(serde_json::to_value(&resumed_items).unwrap(), serde_json::to_value(&whole).unwrap());
        prev = Some(resumed);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn valid_id_rejects_traversal_and_accepts_uuids() {
    assert!(valid_id("11111111-2222-3333-4444-555555555555"));
    assert!(!valid_id(""));
    assert!(!valid_id("../etc/passwd"));
    assert!(!valid_id("has/slash"));
    assert!(!valid_id("has space"));
}

#[tokio::test]
async fn latest_header_tracks_session_switch_and_reads_choice_and_context() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("sess.jsonl");
    let content = "\
{\"type\":\"session\",\"id\":\"s1\",\"agent\":\"agy\",\"agentSessionId\":\"a1\",\"cwd\":\"/work\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n\
not valid json line that must be skipped\n\
{\"type\":\"config\",\"model\":\"gemini-2.5-pro\",\"effort\":\"high\",\"permission\":\"auto\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n\
{\"type\":\"usage\",\"used\":12000,\"size\":200000,\"timestamp\":\"2026-01-01T00:00:01Z\"}\n\
{\"type\":\"session_switch\",\"agentSessionId\":\"a2\",\"timestamp\":\"2026-01-01T00:00:02Z\"}\n\
{\"type\":\"config\",\"model\":\"claude-sonnet-4-6\",\"effort\":\"medium\",\"permission\":\"plan\",\"timestamp\":\"2026-01-01T00:00:02Z\"}\n";
    tokio::fs::write(&path, content).await.expect("write");

    let header = read_latest_header(&path).await.expect("header");
    assert_eq!(header.agent_session_id.as_deref(), Some("a2"));
    assert_eq!(header.cwd.as_deref(), Some("/work"));

    let choice = read_cli_choice(&path).await.expect("cli choice");
    assert_eq!(choice.model.0.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(choice.effort.0.as_deref(), Some("medium"));
    assert_eq!(choice.permission.0.as_deref(), Some("plan"));

    let ctx = read_acp_context(&path).await.expect("context usage");
    assert_eq!(ctx.tokens, 12000);
    assert_eq!(ctx.window, Some(200000));
}

fn backdate(path: &std::path::Path) {
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(old)
        .expect("set_modified");
}

#[tokio::test]
async fn purge_archived_dir_keeps_archived_file_when_active_sibling_exists() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = tokio::sync::Mutex::new(());
    let archived_dir = dir.path().join("archived");
    std::fs::create_dir_all(&archived_dir).expect("archived dir");

    // 1. Distinct active file and expired archived file sharing the same session id.
    let active_distinct = dir.path().join("dup.jsonl");
    let archived_distinct = archived_dir.join("dup.jsonl");
    std::fs::write(&active_distinct, b"active-copy\n").expect("active distinct");
    std::fs::write(&archived_distinct, b"original-archived\n").expect("archived distinct");
    backdate(&archived_distinct);

    // 2. Hard-linked active and archived files (left behind by a failed fallback unlink).
    let active_linked = dir.path().join("linked.jsonl");
    let archived_linked = archived_dir.join("linked.jsonl");
    std::fs::write(&active_linked, b"shared-inode\n").expect("active linked");
    std::fs::hard_link(&active_linked, &archived_linked).expect("hard link");
    backdate(&archived_linked);

    // 3. Broken symlink at the active path still counts as present (fail closed).
    #[cfg(unix)]
    let archived_symlink = {
        let active_symlink = dir.path().join("broken-link.jsonl");
        let archived_symlink = archived_dir.join("broken-link.jsonl");
        std::os::unix::fs::symlink(dir.path().join("does-not-exist.jsonl"), &active_symlink).expect("symlink");
        std::fs::write(&archived_symlink, b"preserved-by-symlink\n").expect("archived symlink");
        backdate(&archived_symlink);
        archived_symlink
    };

    // 4. Control: expired archived file with no active sibling is deleted.
    let archived_only = archived_dir.join("only-archived.jsonl");
    std::fs::write(&archived_only, b"expired\n").expect("archived only");
    backdate(&archived_only);

    let cutoff = droppen_base::time::now_ms() - 60_000;
    let mut purged = droppen_sessions::Purged::default();
    super::purge_archived_dir(&archived_dir, cutoff, &|_| false, || gate.lock(), &mut purged).await;

    assert_eq!(purged.sessions, 1);
    assert_eq!(purged.ids, ["only-archived"]);
    assert!(!archived_only.exists(), "expired archive with no active sibling must be deleted");
    assert_eq!(std::fs::read(&archived_distinct).expect("archived distinct kept"), b"original-archived\n");
    assert_eq!(std::fs::read(&active_distinct).expect("active distinct kept"), b"active-copy\n");
    assert_eq!(std::fs::read(&archived_linked).expect("archived linked kept"), b"shared-inode\n");
    #[cfg(unix)]
    assert_eq!(
        std::fs::read(&archived_symlink).expect("archived kept when active is broken symlink"),
        b"preserved-by-symlink\n"
    );
}

#[tokio::test]
async fn purge_archived_dir_keeps_archived_file_when_active_probe_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = tokio::sync::Mutex::new(());
    let archived_dir = dir.path().join("archived");
    std::fs::create_dir_all(&archived_dir).expect("archived dir");
    let archived = archived_dir.join("unreadable-active.jsonl");
    std::fs::write(&archived, b"must-survive\n").expect("archived");
    backdate(&archived);

    struct FailProbe(std::io::ErrorKind);
    impl super::PurgeFs for FailProbe {
        fn probe_active<'a>(&'a self, _path: &'a std::path::Path) -> futures_util::future::BoxFuture<'a, std::io::Result<()>> {
            let kind = self.0;
            Box::pin(async move { Err(std::io::Error::new(kind, "simulated active stat error")) })
        }
    }

    let cutoff = droppen_base::time::now_ms() - 60_000;
    for kind in [std::io::ErrorKind::PermissionDenied, std::io::ErrorKind::Other] {
        let mut purged = droppen_sessions::Purged::default();
        super::purge_archived_dir_with(&archived_dir, cutoff, &|_| false, || gate.lock(), &mut purged, &FailProbe(kind)).await;
        assert_eq!(purged.sessions, 0, "probe error {kind:?} must prevent deletion");
        assert!(archived.exists(), "archived transcript must survive probe error {kind:?}");
    }
}

#[tokio::test]
async fn purge_archived_dir_respects_cutoff_and_skip_predicate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = tokio::sync::Mutex::new(());
    let archived_dir = dir.path().join("archived");
    std::fs::create_dir_all(&archived_dir).expect("archived dir");

    let expired = archived_dir.join("expired.jsonl");
    let fresh = archived_dir.join("fresh.jsonl");
    let live = archived_dir.join("live.jsonl");
    std::fs::write(&expired, b"old\n").expect("expired");
    std::fs::write(&fresh, b"new\n").expect("fresh");
    std::fs::write(&live, b"running\n").expect("live");
    backdate(&expired);
    backdate(&live);

    let cutoff = droppen_base::time::now_ms() - 60_000;
    let mut purged = droppen_sessions::Purged::default();
    super::purge_archived_dir(&archived_dir, cutoff, &|id| id == "live", || gate.lock(), &mut purged).await;

    assert_eq!(purged.sessions, 1);
    assert_eq!(purged.ids, ["expired"]);
    assert!(!expired.exists(), "expired archived transcript must be deleted");
    assert!(fresh.exists(), "fresh archived transcript must be kept");
    assert!(live.exists(), "skipped live session transcript must be kept");
}

#[tokio::test]
async fn purge_archived_dir_does_not_record_purge_when_remove_returns_not_found() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = tokio::sync::Mutex::new(());
    let archived_dir = dir.path().join("archived");
    std::fs::create_dir_all(&archived_dir).expect("archived dir");

    let archived = archived_dir.join("vanished.jsonl");
    let active = dir.path().join("vanished.jsonl");
    std::fs::write(&archived, b"restored-mid-purge\n").expect("archived");
    backdate(&archived);

    struct MoveAwayOnRemove(std::path::PathBuf);
    impl super::PurgeFs for MoveAwayOnRemove {
        fn remove_file<'a>(&'a self, path: &'a std::path::Path) -> futures_util::future::BoxFuture<'a, std::io::Result<()>> {
            let active = self.0.clone();
            Box::pin(async move {
                tokio::fs::rename(path, &active).await?;
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            })
        }
    }

    let cutoff = droppen_base::time::now_ms() - 60_000;
    let mut purged = droppen_sessions::Purged::default();
    let fs = MoveAwayOnRemove(active.clone());
    super::purge_archived_dir_with(&archived_dir, cutoff, &|_| false, || gate.lock(), &mut purged, &fs).await;

    assert_eq!(purged.sessions, 0, "NotFound during remove_file must not mark session as purged");
    assert!(purged.ids.is_empty());
    assert_eq!(purged.bytes, 0);
    assert_eq!(std::fs::read(&active).expect("restored active intact"), b"restored-mid-purge\n");
}

#[tokio::test]
async fn purge_archived_dir_skips_unexpired_files_without_taking_gate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = tokio::sync::Mutex::new(());
    let archived_dir = dir.path().join("archived");
    std::fs::create_dir_all(&archived_dir).expect("archived dir");

    let fresh = archived_dir.join("fresh.jsonl");
    std::fs::write(&fresh, b"recent\n").expect("fresh");

    let _held = gate.lock().await;
    let cutoff = droppen_base::time::now_ms() - 60_000;
    let mut purged = droppen_sessions::Purged::default();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        super::purge_archived_dir(&archived_dir, cutoff, &|_| false, || gate.lock(), &mut purged),
    )
    .await
    .expect("unexpired files must skip without waiting for gate");

    assert_eq!(purged.sessions, 0);
    assert!(fresh.exists());
}

#[tokio::test]
async fn purge_archived_dir_does_not_delete_when_half_moved_archive_finishes_before_gate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    let archived_dir = dir.path().join("archived");
    std::fs::create_dir_all(&archived_dir).expect("archived dir");

    let active = dir.path().join("half.jsonl");
    let archived = archived_dir.join("half.jsonl");
    std::fs::write(&active, b"original-conversation\n").expect("active");
    std::fs::hard_link(&active, &archived).expect("hard link");
    backdate(&archived);

    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
    let seen_tx = std::sync::Mutex::new(Some(seen_tx));
    let cutoff = droppen_base::time::now_ms() - 60_000;

    // Hold gate so purge passes its pre-check (seeing the old mtime) and
    // blocks before entering the gate while archive finishes under the gate.
    let held = gate.lock().await;
    let purge_task = {
        let archived_dir = archived_dir.clone();
        let gate = gate.clone();
        tokio::spawn(async move {
            let mut purged = droppen_sessions::Purged::default();
            super::purge_archived_dir(
                &archived_dir,
                cutoff,
                &|_| false,
                || {
                    let tx = seen_tx.lock().unwrap().take();
                    if let Some(tx) = tx {
                        let _ = tx.send(());
                    }
                    gate.lock()
                },
                &mut purged,
            )
            .await;
            purged
        })
    };

    tokio::time::timeout(std::time::Duration::from_secs(2), seen_rx)
        .await
        .expect("purge reached gate")
        .expect("seen sender");

    crate::store::archive_file(&active, &archived).await.expect("archive completes");
    assert!(!active.exists());
    drop(held);

    let purged = tokio::time::timeout(std::time::Duration::from_secs(2), purge_task)
        .await
        .expect("purge finished")
        .expect("join purge");

    assert_eq!(purged.sessions, 0, "re-checking mtime under gate must keep freshly archived file");
    assert_eq!(std::fs::read(&archived).expect("archived survives"), b"original-conversation\n");
}

#[tokio::test]
async fn purge_archived_dir_does_not_delete_when_unarchive_and_rearchive_race_before_gate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    let archived_dir = dir.path().join("archived");
    std::fs::create_dir_all(&archived_dir).expect("archived dir");

    let active = dir.path().join("rearchived.jsonl");
    let archived = archived_dir.join("rearchived.jsonl");
    std::fs::write(&archived, b"rearchived-conversation\n").expect("archived");
    backdate(&archived);

    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
    let seen_tx = std::sync::Mutex::new(Some(seen_tx));
    let cutoff = droppen_base::time::now_ms() - 60_000;

    let held = gate.lock().await;
    let purge_task = {
        let archived_dir = archived_dir.clone();
        let gate = gate.clone();
        tokio::spawn(async move {
            let mut purged = droppen_sessions::Purged::default();
            super::purge_archived_dir(
                &archived_dir,
                cutoff,
                &|_| false,
                || {
                    let tx = seen_tx.lock().unwrap().take();
                    if let Some(tx) = tx {
                        let _ = tx.send(());
                    }
                    gate.lock()
                },
                &mut purged,
            )
            .await;
            purged
        })
    };

    tokio::time::timeout(std::time::Duration::from_secs(2), seen_rx)
        .await
        .expect("purge reached gate")
        .expect("seen sender");

    crate::store::unarchive_file(&archived, &active).await.expect("unarchive");
    crate::store::archive_file(&active, &archived).await.expect("re-archive");
    drop(held);

    let purged = tokio::time::timeout(std::time::Duration::from_secs(2), purge_task)
        .await
        .expect("purge finished")
        .expect("join purge");

    assert_eq!(purged.sessions, 0, "purge must re-stat under gate and keep re-archived file");
    assert_eq!(std::fs::read(&archived).expect("archived survives"), b"rearchived-conversation\n");
}

#[tokio::test]
async fn purge_archived_dir_holds_gate_until_after_file_is_removed() {
    struct AssertGateHeld {
        gate: std::sync::Arc<tokio::sync::Mutex<()>>,
        probed_while_held: std::sync::atomic::AtomicBool,
        removed_while_held: std::sync::atomic::AtomicBool,
    }
    impl super::PurgeFs for AssertGateHeld {
        fn probe_active<'a>(&'a self, path: &'a std::path::Path) -> futures_util::future::BoxFuture<'a, std::io::Result<()>> {
            assert!(self.gate.try_lock().is_err(), "gate must still be held while probing active sibling");
            self.probed_while_held.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move { tokio::fs::symlink_metadata(path).await.map(|_| ()) })
        }

        fn remove_file<'a>(&'a self, path: &'a std::path::Path) -> futures_util::future::BoxFuture<'a, std::io::Result<()>> {
            assert!(self.gate.try_lock().is_err(), "gate must still be held until file removal finishes");
            self.removed_while_held.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(tokio::fs::remove_file(path))
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let gate = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    let archived_dir = dir.path().join("archived");
    std::fs::create_dir_all(&archived_dir).expect("archived dir");
    let expired = archived_dir.join("expired.jsonl");
    std::fs::write(&expired, b"to-delete\n").expect("expired");
    backdate(&expired);

    let fs = AssertGateHeld {
        gate: gate.clone(),
        probed_while_held: std::sync::atomic::AtomicBool::new(false),
        removed_while_held: std::sync::atomic::AtomicBool::new(false),
    };
    let cutoff = droppen_base::time::now_ms() - 60_000;
    let mut purged = droppen_sessions::Purged::default();
    super::purge_archived_dir_with(&archived_dir, cutoff, &|_| false, || gate.lock(), &mut purged, &fs).await;

    assert!(fs.probed_while_held.load(std::sync::atomic::Ordering::SeqCst));
    assert!(fs.removed_while_held.load(std::sync::atomic::Ordering::SeqCst));
    assert!(gate.try_lock().is_ok(), "gate must be released after purge finishes");
    assert_eq!(purged.sessions, 1);
    assert!(!expired.exists());
}
