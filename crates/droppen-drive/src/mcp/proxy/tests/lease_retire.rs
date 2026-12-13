//! Proxy-level tests for lease retirement racing with `initialize` (R4-L2 /
//! mutation `mc`) and with an already-established in-flight `tools/list` SSE
//! stream (R4-L1).

use super::*;
use droppen_provider::McpLease;
use std::os::unix::fs::PermissionsExt;

/// R4-L2 (kills mutation `mc`): retiring a lease while `initialize` is
/// in-flight on a slow hosted stdio server must immediately stop the
/// initializing process and return `401 mcp_proxy_token_revoked` (so
/// `mcp-bridge` reloads the rebound config file and retries once).
#[cfg(unix)]
#[tokio::test]
async fn retiring_lease_during_inflight_initialize_returns_401_token_revoked() {
    let hosting = Hosting::new("EXAMPLE_INIT_DELAY=5", 10);
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": "2025-03-26"}
    });

    let caller = hosting.caller(0);
    let state = hosting.state.clone();
    let init_task = tokio::spawn(async move {
        proxy_post(
            State(state),
            caller,
            ApiPath("example-local".to_string()),
            HeaderMap::new(),
            Bytes::from(init_req.to_string()),
        )
        .await
    });

    // Wait until the hosted stdio process is spawned and running `initialize`.
    hosting.until("initializing stdio process to start", |h| h.hosts().len() == 1).await;

    let before = Instant::now();
    hosting.leases[0].retire().await;
    assert!(
        before.elapsed() < Duration::from_secs(3),
        "retiring an initializing process must stop immediately without waiting for EXAMPLE_INIT_DELAY"
    );

    let outcome = init_task.await.expect("join init task");
    let (status, code) = refusal(outcome);
    assert_eq!(status, StatusCode::UNAUTHORIZED, "expected 401 on mid-initialize retire");
    assert_eq!(code, "mcp_proxy_token_revoked", "expected mcp_proxy_token_revoked so bridge reloads");
    assert_eq!(hosting.hosts().len(), 0, "retired initializing process must be forgotten");
}

/// R4-L1 (end-to-end through `proxy_post` SSE): retiring a lease while a
/// post-initialize `tools/list` SSE request is in-flight must let the SSE
/// stream deliver the full JSON-RPC answer cleanly and then immediately stop
/// the hosted stdio process.
#[cfg(unix)]
#[tokio::test]
async fn retiring_lease_during_inflight_tools_list_sse_completes_then_stops_process() {
    let hosting = Hosting::new("", 10);
    let marker = hosting.dir.path().join("proxy-tools-list-started");
    let script = hosting.dir.path().join("delayed-proxy-list.py");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import json, sys, time
for raw in sys.stdin:
    msg = json.loads(raw)
    m, rid = msg.get("method"), msg.get("id")
    if m == "initialize":
        sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"protocolVersion": "2025-03-26", "capabilities": {{"tools": {{}}}}, "serverInfo": {{"name": "delayed", "version": "1"}}}}}}) + "\n")
        sys.stdout.flush()
    elif m == "tools/list":
        open({:?}, "w").close()
        time.sleep(0.25)
        sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"tools": [{{"name": "delayed_sse_tool"}}]}}}}) + "\n")
        sys.stdout.flush()
"#,
            marker.to_string_lossy()
        ),
    )
    .expect("write delayed proxy script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    // Reconfigure `example-local` to run our delayed `tools/list` script.
    let update = McpServerUpdate {
        command: Some(script.to_string_lossy().into_owned()).into(),
        ..Default::default()
    };
    let primary = crate::mcp::routes::McpCaller::primary();
    let updated = crate::mcp::routes::put_mcp_server(
        State(hosting.state.clone()),
        primary,
        ApiPath("example-local".into()),
        droppen_http::extract::ApiJson(update),
    )
    .await
    .expect("update server");
    assert_eq!(updated.0.id, "example-local");

    let (sid, _) = hosting.initialize(0).await;
    assert_eq!(hosting.hosts().len(), 1);

    let list_req = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
    let sse_resp = hosting.post(0, Some(&sid), list_req).await.expect("SSE 200");
    assert_eq!(sse_resp.status(), StatusCode::OK);

    let read_sse = tokio::spawn(body_text(sse_resp));
    hosting.until("tools/list to be in-flight", |_| marker.exists()).await;

    // Retire the lease while `tools/list` SSE is in-flight!
    hosting.leases[0].retire().await;

    let body = read_sse.await.expect("join sse");
    assert!(
        body.contains("delayed_sse_tool"),
        "in-flight tools/list SSE stream must finish cleanly without truncation: {body}"
    );
    assert_eq!(
        hosting.hosts().len(),
        0,
        "hosted stdio process must stop right after tools/list completes"
    );
}
