use super::*;
use droppen_provider::McpLease;
use droppen_sessions::Source;

/// Retiring a temporary `codex/starting-*` lease after thread rebind (or
/// dropping it on startup/rebind failure) must stop its hosted stdio process
/// immediately without waiting for the 30-second background reaper, while
/// leaving other live leases untouched.
#[tokio::test]
async fn retiring_or_dropping_starting_lease_reclaims_hosted_stdio_immediately() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "default");
    std::fs::create_dir_all(paths.instance_dir()).expect("instance dir");
    // Default `STDIO_IDLE` (10 min -> 30s reaper interval) ensures the reaper
    // never fires during this test.
    let hosts = StdioHosts::new(dir.path().to_path_buf(), paths.instance_db());
    let srv = server(dir.path(), "syn-stdio");

    let other_lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, "thread-keep");
    let kept = start(&hosts, &srv, "codex/thread-keep", other_lease.nonce()).await;

    // 1. Rebind path (`retire().await`): hosted `starting-*` count is 0 as soon
    // as `retire().await` returns.
    let start_lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, "starting-shim-1");
    let starting_one = start(&hosts, &srv, "codex/starting-shim-1", start_lease.nonce()).await;
    let starting_pid = starting_one.pid.expect("pid") as i32;
    assert_eq!(hosts.len(), 2);

    let before = Instant::now();
    start_lease.retire().await;
    assert_eq!(
        hosts.len(),
        1,
        "starting-* hosted stdio process must already be removed when retire() returns"
    );
    assert!(hosts.get(starting_one.sid()).is_none());
    assert!(hosts.get(kept.sid()).is_some(), "unrelated live lease must stay running");
    assert!(before.elapsed() < Duration::from_secs(5), "retire must not wait for 30s reaper");
    assert!(gone(starting_pid).await, "retired starting-* process must exit");

    // 2. Drop-only path (mid-startup exit / rebind error): dropping the lease
    // synchronously marks the hosted stdio process stopping and reaps it quickly.
    let doomed_lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, "starting-shim-2");
    let doomed_one = start(&hosts, &srv, "codex/starting-shim-2", doomed_lease.nonce()).await;
    let doomed_pid = doomed_one.pid.expect("pid") as i32;
    assert_eq!(hosts.len(), 2);

    let drop_at = Instant::now();
    drop(doomed_lease);
    assert!(
        hosts.get(doomed_one.sid()).is_none(),
        "dropping a lease must mark its hosted stdio process stopping immediately"
    );
    until("dropped starting-* process to be forgotten", || hosts.len() == 1).await;
    assert!(drop_at.elapsed() < Duration::from_secs(5), "drop must not wait for 30s reaper");
    assert!(gone(doomed_pid).await);
    assert!(hosts.get(kept.sid()).is_some());

    hosts.stop_all();
}

/// Opening 10 Codex sessions back-to-back well within the 30-second reaper
/// window (each starting a `starting-*` hosted stdio process, rebinding to its
/// formal thread id, and keeping all 10 formal processes alive) must never hit
/// `MAX_STDIO_PER_SERVER` (16), leaving 0 `starting-*` processes behind.
#[tokio::test]
async fn ten_rapid_codex_rebinds_under_default_idle_never_hit_server_cap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "default");
    std::fs::create_dir_all(paths.instance_dir()).expect("instance dir");
    let hosts = StdioHosts::new(dir.path().to_path_buf(), paths.instance_db());
    let srv = server(dir.path(), "syn-stdio");

    let mut formal_leases = Vec::new();
    let mut formal_hosted = Vec::new();
    let started_at = Instant::now();

    for i in 0..10 {
        let starting_id = format!("starting-shim-{i}");
        let starting_key = format!("codex/{starting_id}");
        let start_lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, &starting_id);
        let _start_proc = start(&hosts, &srv, &starting_key, start_lease.nonce()).await;

        // Rebind: mint formal thread lease and retire the temporary starting lease.
        let thread_id = format!("thread-{i}");
        let thread_key = format!("codex/{thread_id}");
        let formal_lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, &thread_id);
        start_lease.retire().await;

        // Immediately after rebind, zero `starting-*` processes remain.
        let starting_left = hosts
            .running()
            .into_iter()
            .filter(|one| one.session_key.starts_with("codex/starting-"))
            .count();
        assert_eq!(starting_left, 0, "session {i}: starting-* process leaked after rebind");
        assert_eq!(hosts.len(), i, "session {i}: only prior formal processes should remain");

        let formal_proc = hosts
            .start(&srv, || Some(srv.clone()), &thread_key, formal_lease.nonce())
            .await
            .unwrap_or_else(|err| panic!("session {i} formal stdio start refused: {err:?}"));
        formal_leases.push(formal_lease);
        formal_hosted.push(formal_proc);
    }

    assert!(
        started_at.elapsed() < Duration::from_secs(20),
        "all 10 sessions must complete well inside the 30s reaper window"
    );
    assert_eq!(hosts.len(), 10, "expected exactly 10 formal hosted stdio processes");
    assert!(
        hosts.running().iter().all(|one| !one.session_key.starts_with("codex/starting-")),
        "no starting-* hosted stdio process may survive rebind"
    );
    drop(formal_hosted);
    drop(formal_leases);
    hosts.stop_all();
}
