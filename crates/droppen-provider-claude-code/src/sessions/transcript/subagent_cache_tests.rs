use super::*;

fn settle_mtime(path: &Path, secs_ago: u64) {
    let at = SystemTime::now() - Duration::from_secs(secs_ago);
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(at)
        .expect("set mtime");
}

fn sample_stamp(len: u64, secs: u64) -> FileStamp {
    FileStamp {
        len,
        modified: SystemTime::UNIX_EPOCH + Duration::from_secs(secs),
        #[cfg(unix)]
        ino: secs + 1,
        #[cfg(unix)]
        ctime: secs as i64,
        #[cfg(unix)]
        ctime_nsec: 0,
    }
}

#[test]
fn bounded_cache_evicts_least_recently_used_directories() {
    let mut cache = SubagentMetaCache::new(3, 2);
    let d1 = PathBuf::from("/tmp/s1");
    let d2 = PathBuf::from("/tmp/s2");
    let d3 = PathBuf::from("/tmp/s3");

    cache.insert(&d1, &d1.join("agent-a.meta.json"), sample_stamp(10, 1), None);
    cache.insert(&d2, &d2.join("agent-b.meta.json"), sample_stamp(10, 2), None);
    // Touch d1 so d2 becomes the least recently used directory.
    assert!(cache.get(&d1, &d1.join("agent-a.meta.json"), sample_stamp(10, 1)).is_some());

    cache.insert(&d3, &d3.join("agent-c.meta.json"), sample_stamp(10, 3), None);
    assert!(cache.dirs.contains_key(&d1), "recently used d1 retained");
    assert!(cache.dirs.contains_key(&d3), "newly inserted d3 retained");
    assert!(!cache.dirs.contains_key(&d2), "least recently used d2 evicted");
    assert!(cache.total_files <= 3);
    assert!(cache.dirs.len() <= 2);
}

#[tokio::test]
async fn malformed_meta_is_cached_until_repaired_and_deleted_entries_are_pruned() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("agent-bad.meta.json");
    std::fs::write(&path, "{half-written").expect("write malformed");
    settle_mtime(&path, 10);

    assert!(list_dir_metas(dir.path()).await.is_empty());
    assert_eq!(meta_reads(&path), 1);
    assert!(list_dir_metas(dir.path()).await.is_empty());
    assert_eq!(meta_reads(&path), 1, "malformed file not re-read while unchanged");

    std::fs::write(&path, r#"{"toolUseId":"t-fixed","description":"ok"}"#).expect("repair");
    settle_mtime(&path, 5);
    let metas = list_dir_metas(dir.path()).await;
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].tool_use_id.as_deref(), Some("t-fixed"));
    assert_eq!(meta_reads(&path), 2);

    std::fs::remove_file(&path).expect("remove");
    assert!(list_dir_metas(dir.path()).await.is_empty());
    assert!(!lock_cache().dirs.contains_key(dir.path()), "deleted file pruned bucket");
}

#[tokio::test]
async fn racy_window_same_length_inplace_rewrite_is_never_served_stale() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("agent-racy.meta.json");
    let first_body = r#"{"toolUseId":"t1","description":"v1"}"#;
    let second_body = r#"{"toolUseId":"t2","description":"v2"}"#;
    assert_eq!(first_body.len(), second_body.len());

    // Freshly written file (mtime within RACY_CLEAN_WINDOW): never served stale.
    std::fs::write(&path, first_body).expect("write v1");
    let orig_mtime = std::fs::metadata(&path).expect("stat").modified().expect("mtime");
    let first = read_meta(&path, "racy".to_string()).await.expect("v1");
    assert_eq!(first.tool_use_id.as_deref(), Some("t1"));
    assert_eq!(meta_reads(&path), 1);

    // Same-length in-place rewrite preserving exact coarse mtime: must re-read.
    std::fs::write(&path, second_body).expect("write v2");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .expect("open")
        .set_modified(orig_mtime)
        .expect("preserve mtime");
    let second = read_meta(&path, "racy".to_string()).await.expect("v2");
    assert_eq!(second.tool_use_id.as_deref(), Some("t2"), "racy-window rewrite must not return stale v1");
    assert_eq!(meta_reads(&path), 2);

    // Future mtime (clock skew) also bypasses cache.
    let future = SystemTime::now() + Duration::from_secs(10);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .expect("open")
        .set_modified(future)
        .expect("future mtime");
    let _ = read_meta(&path, "racy".to_string()).await.expect("future 1");
    let _ = read_meta(&path, "racy".to_string()).await.expect("future 2");
    assert_eq!(meta_reads(&path), 4, "future mtime never hits cache");

    // Once mtime is settled past RACY_CLEAN_WINDOW, cache hits 100%.
    settle_mtime(&path, 10);
    let settled_first = read_meta(&path, "racy".to_string()).await.expect("settled 1");
    let settled_second = read_meta(&path, "racy".to_string()).await.expect("settled 2");
    assert_eq!(settled_first.tool_use_id.as_deref(), Some("t2"));
    assert_eq!(settled_second.tool_use_id.as_deref(), Some("t2"));
    assert_eq!(meta_reads(&path), 5, "settled file cached after first read");
}

#[cfg(unix)]
#[tokio::test]
async fn settled_same_length_rewrite_with_restored_mtime_invalidates_via_ctime() {
    use std::io::Write;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("agent-ctime.meta.json");
    let first_body = r#"{"toolUseId":"t1","description":"v1"}"#;
    let second_body = r#"{"toolUseId":"t2","description":"v2"}"#;
    assert_eq!(first_body.len(), second_body.len());

    std::fs::write(&path, first_body).expect("write v1");
    settle_mtime(&path, 10);
    let orig_mtime = std::fs::metadata(&path).expect("stat").modified().expect("mtime");

    let first = read_meta(&path, "ctime".to_string()).await.expect("v1");
    let cached = read_meta(&path, "ctime".to_string()).await.expect("v1 cached");
    assert_eq!(first.tool_use_id.as_deref(), Some("t1"));
    assert_eq!(cached.tool_use_id.as_deref(), Some("t1"));
    assert_eq!(meta_reads(&path), 1, "settled file cached on second read");

    // Advance past coarse filesystem clock ticks so the kernel updates ctime.
    tokio::time::sleep(Duration::from_millis(20)).await;

    // In-place overwrite keeping inode, length, and restored mtime identical.
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).expect("open inplace");
    file.write_all(second_body.as_bytes()).expect("write v2");
    file.set_modified(orig_mtime).expect("restore mtime");
    drop(file);

    let after = read_meta(&path, "ctime".to_string()).await.expect("v2");
    assert_eq!(
        after.tool_use_id.as_deref(),
        Some("t2"),
        "same-length rewrite with restored mtime must invalidate via ctime"
    );
    assert_eq!(meta_reads(&path), 2, "ctime change forced a re-read");
}
