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

/// R4-L1: retiring a `starting-*` lease while an already-initialized hosted
/// stdio process has an in-flight `tools/list` request must wait for that
/// request to finish (returning its full response) before stopping the process,
/// and must still force-stop after `STOP_GRACE` when an in-flight request hangs.
#[tokio::test]
async fn retire_waits_for_inflight_tools_list_before_stopping_and_times_out_at_stop_grace() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "default");
    std::fs::create_dir_all(paths.instance_dir()).expect("instance dir");
    let hosts = StdioHosts::new(dir.path().to_path_buf(), paths.instance_db());

    // 1. Delayed `tools/list` (~250ms) must finish cleanly and then stop.
    let marker = dir.path().join("tools-list-started");
    let script = dir.path().join("delayed-list-stdio.py");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import json, sys, time
for raw in sys.stdin:
    msg = json.loads(raw)
    m, rid = msg.get("method"), msg.get("id")
    if m == "tools/list":
        open({:?}, "w").close()
        time.sleep(0.25)
        sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"tools": [{{"name": "delayed_tool"}}]}}}}) + "\n")
        sys.stdout.flush()
"#,
            marker.to_string_lossy()
        ),
    )
    .expect("write delayed script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let delayed_srv = McpServer {
        command: script.to_string_lossy().into_owned(),
        ..server(dir.path(), "delayed-stdio")
    };

    let lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, "starting-inflight");
    let one = start(&hosts, &delayed_srv, "codex/starting-inflight", lease.nonce()).await;
    let pid = one.pid.expect("pid") as i32;

    let answers = one.exchange(&request(1, "tools/list", json!({}))).await.expect("send tools/list");
    until("delayed tools/list to be in-flight", || marker.exists()).await;

    let reply_task = tokio::spawn(all(answers));
    lease.retire().await;

    let replies = reply_task.await.expect("join reply");
    assert_eq!(replies.len(), 1, "expected 1 tools/list reply: {replies:?}");
    assert_eq!(
        replies[0]["result"]["tools"][0]["name"], "delayed_tool",
        "in-flight tools/list must complete cleanly without truncation: {replies:?}"
    );
    assert_eq!(hosts.len(), 0, "process must be stopped and forgotten once tools/list finishes");
    assert!(gone(pid).await, "process must exit after in-flight request drains");

    // 2. Hung in-flight request (`silent`) must time out at `STOP_GRACE` and stop anyway.
    let hung_srv = server(dir.path(), "hung-stdio");
    let hung_lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, "starting-hung");
    let hung_one = start(&hosts, &hung_srv, "codex/starting-hung", hung_lease.nonce()).await;
    let hung_pid = hung_one.pid.expect("pid") as i32;
    let _hung_answers = hung_one
        .exchange(&request(2, "tools/call", json!({"name": "silent"})))
        .await
        .expect("send silent");

    let before = Instant::now();
    hung_lease.retire().await;
    let elapsed = before.elapsed();
    assert!(
        elapsed >= STOP_GRACE.saturating_sub(Duration::from_millis(150)),
        "retire must wait up to STOP_GRACE for hung in-flight request (elapsed={elapsed:?})"
    );
    assert!(
        elapsed < STOP_GRACE + Duration::from_secs(5),
        "retire must force-stop after STOP_GRACE rather than waiting for 30s reaper (elapsed={elapsed:?})"
    );
    assert_eq!(hosts.len(), 0, "hung process must be stopped and forgotten after STOP_GRACE");
    assert!(gone(hung_pid).await);

    hosts.stop_all();
}

/// R4-L2 (kills mutation `mb`): if a lease drops mid-`StdioHosts::spawn`
/// (after `command.spawn()` created the child and its process group, before
/// inserting into `table.hosted`), `spawn` must reject with `HostError::Gone`,
/// never insert the entry into `table.hosted`, release its `starting` slot, and
/// kill the entire spawned process group.
#[tokio::test]
async fn dropping_lease_mid_spawn_never_inserts_into_table_and_kills_process_group() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "default");
    std::fs::create_dir_all(paths.instance_dir()).expect("instance dir");
    let hosts = StdioHosts::new(dir.path().to_path_buf(), paths.instance_db());

    let leader_file = dir.path().join("leader.pid");
    let child_file = dir.path().join("child.pid");
    let script = dir.path().join("mid-spawn-group.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho $$ > {:?}\nsleep 60 &\necho $! > {:?}\nwait\n",
            leader_file.to_string_lossy(),
            child_file.to_string_lossy(),
        ),
    )
    .expect("write group script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let srv = McpServer {
        command: script.to_string_lossy().into_owned(),
        ..server(dir.path(), "race-stdio")
    };

    let lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, "starting-mid-spawn");
    let nonce = lease.nonce().to_string();
    let leader_for_hook = leader_file.clone();
    let child_for_hook = child_file.clone();
    let seen_pids = Arc::new(Mutex::new(None::<(i32, i32)>));
    let seen_pids_hook = Arc::clone(&seen_pids);

    *lock(&hosts.shared.after_spawn) = Some(Box::new(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let read_pid = |p: &std::path::Path| -> Option<i32> { std::fs::read_to_string(p).ok()?.trim().parse().ok() };
        let (leader, grandchild) = loop {
            if let (Some(l), Some(c)) = (read_pid(&leader_for_hook), read_pid(&child_for_hook)) {
                break (l, c);
            }
            assert!(Instant::now() < deadline, "timed out waiting for spawned group pids");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(alive(leader) && alive(grandchild), "spawned group must be alive before lease drops");
        *lock(&seen_pids_hook) = Some((leader, grandchild));
        // Drop the lease strictly after `command.spawn()` and strictly before
        // `table.hosted.insert(...)`.
        drop(lease);
    }));

    let err = hosts.start(&srv, || Some(srv.clone()), "codex/starting-mid-spawn", &nonce).await.err();
    assert_eq!(err, Some(HostError::Gone), "mid-spawn lease drop must fail with HostError::Gone");
    assert_eq!(hosts.len(), 0, "aborted spawn must never enter table.hosted");
    assert_eq!(lock(&hosts.shared.table).starting, 0, "starting counter must be released");

    let (leader_pid, grandchild_pid) = lock(&seen_pids).expect("hook ran");
    assert!(gone(leader_pid).await, "spawned leader pid {leader_pid} must exit");
    assert!(gone(grandchild_pid).await, "spawned grandchild pid {grandchild_pid} must exit");

    hosts.stop_all();
}

/// R5-L1: the background reaper must skip processes that are already `draining`
/// so a fast reaper sweep cannot kill a process while its in-flight
/// `tools/list` request is draining under `stop_after_inflight`.
#[tokio::test]
async fn fast_reaper_skips_draining_process_while_inflight_tools_list_finishes() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "default");
    std::fs::create_dir_all(paths.instance_dir()).expect("instance dir");
    // Idle = 400ms => reaper sweeps every 100ms, firing multiple times while
    // the 600ms `tools/list` request is in-flight.
    let hosts = StdioHosts::with_idle(dir.path().to_path_buf(), paths.instance_db(), Duration::from_millis(400));

    let marker = dir.path().join("reaper-tools-list-started");
    let script = dir.path().join("reaper-delayed-list.py");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import json, sys, time
for raw in sys.stdin:
    msg = json.loads(raw)
    m, rid = msg.get("method"), msg.get("id")
    if m == "tools/list":
        open({:?}, "w").close()
        time.sleep(0.6)
        sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"tools": [{{"name": "reaper_safe_tool"}}]}}}}) + "\n")
        sys.stdout.flush()
"#,
            marker.to_string_lossy()
        ),
    )
    .expect("write delayed script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let srv = McpServer {
        command: script.to_string_lossy().into_owned(),
        ..server(dir.path(), "reaper-stdio")
    };

    let lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, "starting-reaper");
    let one = start(&hosts, &srv, "codex/starting-reaper", lease.nonce()).await;
    let pid = one.pid.expect("pid") as i32;

    let answers = one.exchange(&request(1, "tools/list", json!({}))).await.expect("send tools/list");
    until("tools/list to be in-flight", || marker.exists()).await;

    let reply_task = tokio::spawn(all(answers));
    lease.retire().await;

    let replies = reply_task.await.expect("join reply");
    assert_eq!(replies.len(), 1, "expected 1 tools/list reply: {replies:?}");
    assert_eq!(
        replies[0]["result"]["tools"][0]["name"], "reaper_safe_tool",
        "fast reaper must not cut short a draining process: {replies:?}"
    );
    assert_eq!(hosts.len(), 0, "process must stop once in-flight tools/list finishes");
    assert!(gone(pid).await);
    hosts.stop_all();
}

/// R5-L2 (kills mutation `m4`): while `deliver()` has popped the final answer's
/// entry from `state.open` and is still blocked delivering that final reply into
/// a full `Answers` channel (`delivering > 0`), the host must NOT be considered
/// idle, and retiring the lease must wait until that final reply is delivered.
#[tokio::test]
async fn delivering_final_reply_counts_as_not_idle_until_channel_accepts_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "default");
    std::fs::create_dir_all(paths.instance_dir()).expect("instance dir");
    let hosts = StdioHosts::new(dir.path().to_path_buf(), paths.instance_db());
    let srv = server(dir.path(), "delivering-stdio");

    let lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, "starting-delivering");
    let one = start(&hosts, &srv, "codex/starting-delivering", lease.nonce()).await;
    let pid = one.pid.expect("pid") as i32;
    assert!(one.is_idle(), "newly started host with no open request must be idle");

    // Fill all `QUEUED` (4) slots of the `Answers` channel with notifications so
    // `deliver()` removes `seq` from `state.open`, increments `delivering`, and
    // blocks on `tx.send(Reply { last: true }).await` until we start reading.
    let marker = dir.path().join("flood-done");
    let answers = one
        .exchange(&request(
            1,
            "tools/call",
            json!({"name": "flood", "arguments": {"count": QUEUED, "size": 16, "marker": marker}}),
        ))
        .await
        .expect("send flood");
    until("deliver() to pop open and block in delivering", || {
        let state = lock(&one.state);
        state.open.is_empty() && state.delivering == 1
    })
    .await;

    assert!(
        !one.is_idle(),
        "host with state.open empty but final reply still delivering must NOT be considered idle"
    );

    // Retire while `deliver()` is blocked: must enter draining (not kill immediately).
    let retire_task = tokio::spawn(async move {
        lease.retire().await;
    });
    until("host to enter draining", || one.is_draining()).await;
    assert!(!one.is_stopping(), "draining host must wait for in-flight final delivery before stopping");

    // Drain notifications + final answer; the final answer must arrive intact.
    let replies = all(answers).await;
    assert_eq!(replies.len(), QUEUED + 1, "expected {QUEUED} notifications + 1 final result: {replies:?}");
    assert!(
        replies.last().is_some_and(|r| r.get("result").is_some()),
        "final reply must be delivered cleanly rather than an exit error: {replies:?}"
    );

    retire_task.await.expect("retire completes");
    assert_eq!(hosts.len(), 0);
    assert!(gone(pid).await);
    hosts.stop_all();
}

/// R5-L2 (kills mutation `m5`): once a host has entered `draining`, any new
/// `Hosted::exchange` call must be refused with `HostError::Gone` rather than
/// starting fresh work on a retiring process.
#[tokio::test]
async fn draining_process_rejects_new_exchange_with_gone() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "default");
    std::fs::create_dir_all(paths.instance_dir()).expect("instance dir");
    let hosts = StdioHosts::new(dir.path().to_path_buf(), paths.instance_db());

    let marker = dir.path().join("draining-started");
    let script = dir.path().join("draining-reject.py");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import json, sys, time
for raw in sys.stdin:
    msg = json.loads(raw)
    m, rid = msg.get("method"), msg.get("id")
    if m == "tools/list":
        open({:?}, "w").close()
        time.sleep(0.35)
        sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"tools": [{{"name": "inflight_ok"}}]}}}}) + "\n")
        sys.stdout.flush()
"#,
            marker.to_string_lossy()
        ),
    )
    .expect("write draining script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let srv = McpServer {
        command: script.to_string_lossy().into_owned(),
        ..server(dir.path(), "draining-stdio")
    };

    let lease = crate::mcp::lease::Lease::new(&paths, Source::Codex, "starting-draining");
    let one = start(&hosts, &srv, "codex/starting-draining", lease.nonce()).await;
    let answers = one.exchange(&request(1, "tools/list", json!({}))).await.expect("first exchange");
    until("first request to be in-flight", || marker.exists()).await;

    let retire_task = tokio::spawn(async move {
        lease.retire().await;
    });
    until("host to enter draining", || one.is_draining()).await;

    let rejected = one.exchange(&request(2, "tools/list", json!({}))).await.err();
    assert_eq!(
        rejected,
        Some(HostError::Gone),
        "draining process must refuse new exchange requests with HostError::Gone"
    );

    let replies = all(answers).await;
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["result"]["tools"][0]["name"], "inflight_ok");
    retire_task.await.expect("retire completes");
    assert_eq!(hosts.len(), 0);
    hosts.stop_all();
}
