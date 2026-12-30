//! Per-subscription `waitingAfterSeconds` tests driven by `status::tick(&drive, t)`.
//!
//! Covers precedence (per-session > `*` > server default), independent delivery
//! and debounce per receiver, server default `0`, persistence across restart,
//! legacy KV rows / debounce markers / in-flight deliveries, validation,
//! `turn_end` hold-cap isolation, and `loop_limit` settlement.

use super::*;

use droppen_instance::db::scope::{AGENT_STATUS, AGENT_STATUS_ALL, AGENT_STATUS_LAST, AGENT_STATUS_PENDING};

const SEC: i64 = 1_000;

/// Poll until `AGENT_STATUS_PENDING` has no rows left (up to 5s).
async fn wait_pending_empty(paths: &Paths) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if store::db(paths).kv_scope(AGENT_STATUS_PENDING).is_empty() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "pending deliveries did not drain in time: {:?}",
            store::db(paths).kv_scope(AGENT_STATUS_PENDING)
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn count_request(cfg: &Arc<Mutex<HarnessConfig>>, who: &str, req: &str) -> usize {
    sent_to(cfg, who).iter().filter(|m| m.contains(&format!("request-id=\"{req}\""))).count()
}

/// 1. Three subscribers on the same session with 15s, 60s, and default (2m):
/// each receives the same pending prompt once at its own threshold.
#[tokio::test]
async fn three_subscribers_each_receive_waiting_once_at_their_own_threshold() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice", "bob", "charlie"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(120)));

    let res_a = subscribe_with_wait(&state, "alice", "claude/worker", &["waiting"], Some(15))
        .await
        .expect("alice sub");
    let res_b = subscribe_with_wait(&state, "bob", "claude/worker", &["waiting"], Some(60))
        .await
        .expect("bob sub");
    let res_c = subscribe_with_wait(&state, "charlie", "claude/worker", &["waiting"], None)
        .await
        .expect("charlie sub");
    assert_eq!(res_a.waiting_after_seconds, Some(15));
    assert_eq!(res_b.waiting_after_seconds, Some(60));
    assert_eq!(res_c.waiting_after_seconds, Some(120));

    // Audit records include explicit waitingAfterSeconds.
    let audit = store::list_audit(&state.paths, Some("claude/worker"), 10);
    assert!(
        audit
            .iter()
            .any(|entry| entry.caller_ref == "claude/alice" && entry.summary.contains("waitingAfterSeconds=15")),
        "{audit:#?}"
    );
    assert!(
        audit
            .iter()
            .any(|entry| entry.caller_ref == "claude/bob" && entry.summary.contains("waitingAfterSeconds=60")),
        "{audit:#?}"
    );

    let t0 = now_ms();
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-1", "worker", "Bash: cargo test"), t0));

    // Before 15s: nobody notified.
    status::tick(&state.drive, t0 + 14 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len(), sent_to(&cfg, "charlie").len()),
        (0, 0, 0)
    );

    // At 15s (within 15-25s): only alice receives once.
    status::tick(&state.drive, t0 + 15 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len(), sent_to(&cfg, "charlie").len()),
        (1, 0, 0)
    );
    assert!(sent_to(&cfg, "alice")[0].contains("request-id=\"perm-1\""));

    // At 59s: still only alice.
    status::tick(&state.drive, t0 + 59 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len(), sent_to(&cfg, "charlie").len()),
        (1, 0, 0)
    );

    // At 60s (within 60-70s): bob receives once; alice not repeated, charlie not yet.
    status::tick(&state.drive, t0 + 60 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len(), sent_to(&cfg, "charlie").len()),
        (1, 1, 0)
    );
    assert!(sent_to(&cfg, "bob")[0].contains("request-id=\"perm-1\""));

    // At 119s: still alice and bob only.
    status::tick(&state.drive, t0 + 119 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len(), sent_to(&cfg, "charlie").len()),
        (1, 1, 0)
    );

    // At 120s (within 120-130s): charlie receives once; alice and bob not repeated.
    status::tick(&state.drive, t0 + 120 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len(), sent_to(&cfg, "charlie").len()),
        (1, 1, 1)
    );
    assert!(sent_to(&cfg, "charlie")[0].contains("request-id=\"perm-1\""));

    // Subsequent ticks do not re-deliver to anyone.
    status::tick(&state.drive, t0 + 200 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len(), sent_to(&cfg, "charlie").len()),
        (1, 1, 1)
    );
}

/// 2. Wildcard (`*` = 60s) combined with per-session overrides (20s and 1800s),
/// plus `reportTo` default kept intact when subscribing `*` with a wait time,
/// plus debounce marker preserved across `prune_rows` cycles.
#[tokio::test]
async fn wildcard_and_per_session_precedence_and_report_to_with_wildcard_wait() {
    let (dir, state, cfg) = harness_with_inbox();
    for id in ["watcher", "s_fast", "s_slow", "s_other"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(300)));

    let wc = subscribe_with_wait(&state, "watcher", "*", &["waiting"], Some(60))
        .await
        .expect("wildcard 60s");
    assert_eq!(wc.waiting_after_seconds, Some(60));
    let fast = subscribe_with_wait(&state, "watcher", "claude/s_fast", &["waiting"], Some(20))
        .await
        .expect("fast 20s");
    assert_eq!(fast.waiting_after_seconds, Some(20));
    let slow = subscribe_with_wait(&state, "watcher", "claude/s_slow", &["waiting"], Some(1800))
        .await
        .expect("slow 1800s");
    assert_eq!(slow.waiting_after_seconds, Some(1800));

    let t0 = now_ms();
    let perms = state.drive.injections.host.permissions();
    assert!(perms.open(&make_perm_spec("perm-fast", "s_fast", "Bash: fast"), t0));
    assert!(perms.open(&make_perm_spec("perm-slow", "s_slow", "Bash: slow"), t0));
    assert!(perms.open(&make_perm_spec("perm-other", "s_other", "Bash: other"), t0));

    let count_for = |receiver: &str, subject: &str| {
        sent_to(&cfg, receiver)
            .into_iter()
            .filter(|m| m.contains(&format!("subject=\"claude/{subject}\"")) && m.contains(" event=\"waiting\" "))
            .count()
    };

    // At 20s: only s_fast fires.
    status::tick(&state.drive, t0 + 20 * SEC).await;
    assert_eq!(count_for("watcher", "s_fast"), 1);
    assert_eq!(count_for("watcher", "s_other"), 0);
    assert_eq!(count_for("watcher", "s_slow"), 0);

    // At 60s: s_other fires via '*'; s_fast is NOT repeated; s_slow still waits for 1800s.
    status::tick(&state.drive, t0 + 60 * SEC).await;
    assert_eq!(count_for("watcher", "s_fast"), 1);
    assert_eq!(count_for("watcher", "s_other"), 1);
    assert_eq!(count_for("watcher", "s_slow"), 0);

    // Run past PRUNE_EVERY_TICKS (30 ticks) while s_other is only watched by '*':
    // debounce marker must survive prune_rows so s_other is never re-delivered.
    for i in 1..=35 {
        status::tick(&state.drive, t0 + (60 + i * 10) * SEC).await;
    }
    assert_eq!(count_for("watcher", "s_fast"), 1);
    assert_eq!(count_for("watcher", "s_other"), 1);
    assert_eq!(count_for("watcher", "s_slow"), 0);

    // At 1800s: s_slow fires once; others stay at 1.
    status::tick(&state.drive, t0 + 1800 * SEC).await;
    assert_eq!(count_for("watcher", "s_fast"), 1);
    assert_eq!(count_for("watcher", "s_other"), 1);
    assert_eq!(count_for("watcher", "s_slow"), 1);

    // WatchIndex detects wildcard time changes: shortening '*' to 15s takes effect immediately on a new prompt.
    let shorter = subscribe_with_wait(&state, "watcher", "*", &["waiting"], Some(15))
        .await
        .expect("shorten wildcard");
    assert_eq!(shorter.waiting_after_seconds, Some(15));
    add_session(dir.path(), &cfg, "s_new", SessionScope::Owned, "/repo");
    let t1 = t0 + 2000 * SEC;
    assert!(perms.open(&make_perm_spec("perm-new", "s_new", "Bash: quick"), t1));
    status::tick(&state.drive, t1 + 15 * SEC).await;
    assert_eq!(count_for("watcher", "s_new"), 1);

    // reportTo + '*' waiting time keeps settled turn_end hold behavior intact.
    subscribe_with_wait(&state, "inbox", "*", &["waiting"], Some(20))
        .await
        .expect("inbox wildcard 20s");
    let (leader, _child) = leader_waiting_on_a_busy_worker(&state, dir.path(), &cfg).await;
    let t2 = now_ms();
    assert!(perms.open(&make_perm_spec("perm-leader", &leader, "Bash: leader"), t2));
    status::tick(&state.drive, t2 + 20 * SEC).await;
    assert_eq!(count_for("inbox", &leader), 1, "reportTo gets waiting at '*''s 20s");
    assert_eq!(
        sent_to(&cfg, "inbox")
            .iter()
            .filter(|m| m.contains(&format!("subject=\"claude/{leader}\"")) && m.contains(" event=\"turn_end\" "))
            .count(),
        0,
        "reportTo turn_end is still held while child is busy"
    );
}

/// 3. Delivery retries for one subscriber do not block another subscriber whose threshold arrives.
#[tokio::test]
async fn retrying_subscriber_does_not_block_another_subscriber_on_same_prompt() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice", "bob"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_timings(
        Duration::from_secs(5),
        vec![Duration::from_millis(300), Duration::from_millis(300), Duration::from_millis(500)],
    );

    subscribe_with_wait(&state, "alice", "claude/worker", &["waiting"], Some(15))
        .await
        .expect("alice 15s");
    subscribe_with_wait(&state, "bob", "claude/worker", &["waiting"], Some(60))
        .await
        .expect("bob 60s");

    let t0 = now_ms();
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-retry", "worker", "Bash: build"), t0));

    // Alice hits 15s while delivery is failing -> enters retry background task.
    cfg.lock().unwrap().fail_send = true;
    status::tick(&state.drive, t0 + 15 * SEC).await;
    assert_eq!((sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len()), (0, 0));

    // Delivery recovers; BEFORE Alice's 300ms retry fires, Bob hits 60s and receives immediately.
    cfg.lock().unwrap().fail_send = false;
    status::tick(&state.drive, t0 + 60 * SEC).await;
    assert_eq!(sent_to(&cfg, "bob").len(), 1, "bob receives immediately while alice is retrying");
    assert_eq!(sent_to(&cfg, "alice").len(), 0, "alice is still waiting for her retry timer");

    // Alice's retry completes and settles cleanly without re-sending to Bob.
    let alice_sent = until_sent(&cfg, "alice", 1).await;
    assert_eq!(alice_sent.len(), 1, "alice gets 1 receipt after retry");
    assert_eq!(sent_to(&cfg, "bob").len(), 1, "bob stays at 1 receipt");

    // Once pending rows drain, further ticks do not duplicate either subscriber.
    wait_pending_empty(&state.paths).await;
    status::tick(&state.drive, t0 + 120 * SEC).await;
    assert_eq!((sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len()), (1, 1));
}

/// 4. Server default `0` (`None`): subscriptions with explicit `waitingAfterSeconds` still fire;
/// subscriptions without explicit times (single-session, wildcard, or `reportTo`) do not.
#[tokio::test]
async fn server_default_zero_fires_only_explicit_waiting_subscriptions() {
    let (dir, state, cfg) = harness_with_boss();
    for id in ["alice", "bob", "wc_explicit", "wc_default"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    let worker = start_worker(&state, dir.path(), "boss", Value::Null).await;
    state.drive.agent_status.set_waiting_after(None);

    let a = subscribe_with_wait(&state, "alice", &format!("claude/{worker}"), &["waiting"], Some(20))
        .await
        .expect("alice 20s");
    let b = subscribe_with_wait(&state, "bob", &format!("claude/{worker}"), &["waiting"], None)
        .await
        .expect("bob default");
    let wce = subscribe_with_wait(&state, "wc_explicit", "*", &["waiting"], Some(30))
        .await
        .expect("wc 30s");
    let wcd = subscribe_with_wait(&state, "wc_default", "*", &["waiting"], None)
        .await
        .expect("wc default");
    assert_eq!(a.waiting_after_seconds, Some(20));
    assert_eq!(b.waiting_after_seconds, None);
    assert_eq!(wce.waiting_after_seconds, Some(30));
    assert_eq!(wcd.waiting_after_seconds, None);

    let t0 = now_ms();
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-zero", &worker, "Bash: check"), t0));

    status::tick(&state.drive, t0 + 20 * SEC).await;
    assert_eq!(sent_to(&cfg, "alice").len(), 1, "alice explicit 20s fires");
    assert_eq!(sent_to(&cfg, "wc_explicit").len(), 0);
    assert_eq!(sent_to(&cfg, "bob").len(), 0);
    assert_eq!(sent_to(&cfg, "wc_default").len(), 0);
    assert_eq!(sent_to(&cfg, "boss").len(), 0);

    status::tick(&state.drive, t0 + 30 * SEC).await;
    assert_eq!(sent_to(&cfg, "alice").len(), 1);
    assert_eq!(sent_to(&cfg, "wc_explicit").len(), 1, "wildcard explicit 30s fires");
    assert_eq!(sent_to(&cfg, "bob").len(), 0);
    assert_eq!(sent_to(&cfg, "wc_default").len(), 0);
    assert_eq!(sent_to(&cfg, "boss").len(), 0);

    // Even an hour later, default-only subscribers never receive waiting.
    status::tick(&state.drive, t0 + 60 * MINUTE).await;
    assert_eq!(sent_to(&cfg, "alice").len(), 1);
    assert_eq!(sent_to(&cfg, "wc_explicit").len(), 1);
    assert_eq!(sent_to(&cfg, "bob").len(), 0, "bob omitted time with default 0");
    assert_eq!(sent_to(&cfg, "wc_default").len(), 0, "wc_default omitted time with default 0");
    assert_eq!(sent_to(&cfg, "boss").len(), 0, "reportTo uses server default 0");
}

/// 5. Thresholds and per-receiver markers persist across restart; late subscribers
/// and re-subscriptions (including shortening an open prompt's wait time) behave per rules.
#[tokio::test]
async fn thresholds_and_markers_persist_across_restart_and_resubscribe_rules_hold() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice", "bob", "wc", "late", "dave"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(300)));

    subscribe_with_wait(&state, "alice", "claude/worker", &["waiting"], Some(20))
        .await
        .expect("alice 20s");
    subscribe_with_wait(&state, "bob", "claude/worker", &["waiting"], Some(90))
        .await
        .expect("bob 90s");
    subscribe_with_wait(&state, "wc", "*", &["waiting"], Some(40)).await.expect("wc 40s");

    let t0 = now_ms();
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-restart", "worker", "Bash: deploy"), t0));
    status::tick(&state.drive, t0 + 20 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "wc").len(), sent_to(&cfg, "bob").len()),
        (1, 0, 0)
    );

    // Restart over the same SQLite DB.
    drop(state);
    let state = restart(dir.path(), &cfg);
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(300)));
    status::restore(&state.drive).await;

    // Alice is not re-sent after restart.
    status::tick(&state.drive, t0 + 25 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "wc").len(), sent_to(&cfg, "bob").len()),
        (1, 0, 0)
    );

    // Wildcard's 40s threshold survived restart.
    status::tick(&state.drive, t0 + 40 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "wc").len(), sent_to(&cfg, "bob").len()),
        (1, 1, 0)
    );

    // Bob's 90s threshold survived restart.
    status::tick(&state.drive, t0 + 90 * SEC).await;
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "wc").len(), sent_to(&cfg, "bob").len()),
        (1, 1, 1)
    );

    // Late subscriber joining while the prompt is still open receives on the next tick.
    subscribe_with_wait(&state, "late", "claude/worker", &["waiting"], Some(30))
        .await
        .expect("late 30s");
    status::tick(&state.drive, t0 + 100 * SEC).await;
    assert_eq!(sent_to(&cfg, "late").len(), 1, "late subscriber receives still-open prompt");
    assert_eq!(
        (sent_to(&cfg, "alice").len(), sent_to(&cfg, "wc").len(), sent_to(&cfg, "bob").len()),
        (1, 1, 1)
    );

    // Re-subscribe rules: shortening takes effect on an open prompt; already-notified never repeats;
    // omitting waitingAfterSeconds reverts to default and restores byte-identical storage.
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .close("perm-restart", PermissionState::Cancelled, t0 + 110 * SEC));
    let t1 = t0 + 120 * SEC;
    subscribe_with_wait(&state, "dave", "claude/worker", &["waiting"], Some(120))
        .await
        .expect("dave 120s");
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-resub", "worker", "Bash: test"), t1));
    status::tick(&state.drive, t1 + 30 * SEC).await;
    assert_eq!(sent_to(&cfg, "dave").len(), 0, "120s not reached yet");

    // Shorten to 15s while prompt is open -> fires on next tick.
    let shortened = subscribe_with_wait(&state, "dave", "claude/worker", &["waiting"], Some(15))
        .await
        .expect("dave 15s");
    assert_eq!(shortened.waiting_after_seconds, Some(15));
    status::tick(&state.drive, t1 + 30 * SEC).await;
    assert_eq!(sent_to(&cfg, "dave").len(), 1, "shortened threshold applies to open prompt");

    // Re-subscribing without waitingAfterSeconds reverts to default 300s and does not re-send perm-resub.
    let reverted = subscribe_with_wait(&state, "dave", "claude/worker", &["waiting"], None)
        .await
        .expect("dave revert");
    assert_eq!(reverted.waiting_after_seconds, Some(300));
    status::tick(&state.drive, t1 + 400 * SEC).await;
    assert_eq!(sent_to(&cfg, "dave").len(), 1, "already received perm-resub");

    // Reverting wildcard without waitingAfterSeconds serializes back to the legacy array format.
    subscribe_with_wait(&state, "wc", "*", &["waiting"], None).await.expect("wc revert");
    let raw_wc = store::db(&state.paths).kv_get(AGENT_STATUS_ALL, "claude/wc").expect("wc row");
    assert_eq!(raw_wc, r#"["waiting"]"#, "byte-for-byte legacy wildcard format");
}

/// 6. Legacy KV rows (WatchRow, AGENT_STATUS_ALL, LastReceipt without waitingReceivers,
/// and unsent AGENT_STATUS_PENDING with 2-element Slot::Waiting) are read and handled cleanly.
#[tokio::test]
async fn legacy_kv_rows_markers_and_pending_deliveries_work_on_upgrade() {
    let (dir, state, cfg) = build_harness();
    for id in ["w_legacy", "w_pending", "sub_a", "wc_old"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(120)));
    let t0 = now_ms();
    let db = store::db(&state.paths);

    // Seed legacy WatchRow, legacy wildcard array, legacy LastReceipt (no waitingReceivers),
    // and legacy unsent Slot::Waiting delivery directly into SQLite.
    db.kv_set(AGENT_STATUS, "claude/w_legacy", r#"{"subscribers":{"claude/sub_a":["waiting"]}}"#);
    db.kv_set(AGENT_STATUS_ALL, "claude/wc_old", r#"["waiting"]"#);
    db.kv_set(
        AGENT_STATUS_LAST,
        "claude/w_legacy",
        &format!(r#"{{"waiting":"perm-legacy","waitingAt":{t0}}}"#),
    );
    let legacy_pending = serde_json::json!({
        "slot": { "waiting": ["perm-pending", t0] },
        "notice": {
            "event": "waiting",
            "subject": "claude/w_pending",
            "name": null,
            "status": "waiting_permission",
            "error_kind": null,
            "detail": "Bash: legacy retry",
            "last": null,
            "last_truncated": false,
            "background": 0,
            "rotation": null,
            "request_id": "perm-pending",
            "loop_limit": null,
            "since_ms": t0,
            "now": t0 + 120 * SEC,
            "depth": 1,
            "input": "receipt",
            "held": null
        },
        "receivers": ["claude/sub_a"]
    });
    let pending_key = "send/claude/w_pending|waiting|perm-pending";
    db.kv_set(AGENT_STATUS_PENDING, pending_key, &legacy_pending.to_string());
    state.drive.agent_status.invalidate();

    // restore() delivers the legacy pending receipt and cleans up the pending row.
    status::restore(&state.drive).await;
    assert_eq!(sent_to(&cfg, "sub_a").len(), 1, "legacy pending waiting receipt delivered on restore");
    assert!(sent_to(&cfg, "sub_a")[0].contains("request-id=\"perm-pending\""));
    assert!(db.kv_get(AGENT_STATUS_PENDING, pending_key).is_none(), "pending row removed");

    // Re-ticking with perm-pending still open does not duplicate to sub_a or wc_old.
    let perms = state.drive.injections.host.permissions();
    assert!(perms.open(&make_perm_spec("perm-pending", "w_pending", "Bash: legacy retry"), t0));
    status::tick(&state.drive, t0 + 5 * MINUTE).await;
    assert_eq!(sent_to(&cfg, "sub_a").len(), 1, "settled legacy pending is not re-sent");
    assert_eq!(sent_to(&cfg, "wc_old").len(), 0, "legacy Slot::Waiting settles as all-notified");

    // Legacy LastReceipt on w_legacy (no waitingReceivers) counts as all receivers notified.
    assert!(perms.open(&make_perm_spec("perm-legacy", "w_legacy", "Bash: already told"), t0));
    status::tick(&state.drive, t0 + 5 * MINUTE).await;
    assert_eq!(sent_to(&cfg, "sub_a").len(), 1, "legacy marker suppresses sub_a");
    assert_eq!(sent_to(&cfg, "wc_old").len(), 0, "legacy marker suppresses wc_old");

    // Closing perm-legacy and opening a new prompt notifies both legacy subscribers at server default (120s).
    assert!(perms.close("perm-legacy", PermissionState::Cancelled, t0 + 6 * MINUTE));
    let t1 = t0 + 7 * MINUTE;
    assert!(perms.open(&make_perm_spec("perm-fresh", "w_legacy", "Bash: new"), t1));
    status::tick(&state.drive, t1 + 119 * SEC).await;
    assert_eq!((sent_to(&cfg, "sub_a").len(), sent_to(&cfg, "wc_old").len()), (1, 0));
    status::tick(&state.drive, t1 + 120 * SEC).await;
    assert_eq!((sent_to(&cfg, "sub_a").len(), sent_to(&cfg, "wc_old").len()), (2, 1));
    assert!(sent_to(&cfg, "sub_a")[1].contains("request-id=\"perm-fresh\""));
    assert!(sent_to(&cfg, "wc_old")[0].contains("request-id=\"perm-fresh\""));

    // Writing a subscription without waitingAfterSeconds keeps WatchRow byte-for-byte identical.
    add_session(dir.path(), &cfg, "w_plain", SessionScope::Owned, "/repo");
    subscribe_with_wait(&state, "sub_a", "claude/w_plain", &["waiting"], None)
        .await
        .expect("plain sub");
    let raw_row = db.kv_get(AGENT_STATUS, "claude/w_plain").expect("plain row");
    assert_eq!(raw_row, r#"{"subscribers":{"claude/sub_a":["waiting"]}}"#);
}

/// 7. Range, type, and event validation: 9, 86401, decimals, and missing `waiting`
/// all fail with 400 and leave existing subscriptions untouched; 10 and 86400 succeed.
#[tokio::test]
async fn invalid_waiting_after_seconds_rejected_without_mutating_existing_subscription() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }

    // Establish baseline single-session (45s) and wildcard (60s) subscriptions.
    subscribe_with_wait(&state, "alice", "claude/worker", &["waiting"], Some(45))
        .await
        .expect("baseline 45s");
    subscribe_with_wait(&state, "alice", "*", &["waiting"], Some(60))
        .await
        .expect("baseline wildcard 60s");

    // Out-of-range and missing-`waiting` requests fail with 400 for both single-session and `*`.
    for target in ["claude/worker", "*"] {
        for (events, wait) in [
            (&["waiting"][..], Some(0)),
            (&["waiting"][..], Some(9)),
            (&["waiting"][..], Some(86_401)),
            (&["error"][..], Some(30)),
            (&[][..], Some(30)),
        ] {
            let err = subscribe_with_wait(&state, "alice", target, events, wait)
                .await
                .expect_err(&format!("target={target} events={events:?} wait={wait:?} must fail"));
            assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{err:?}");
        }
    }

    // Decimals and negative numbers fail JSON deserialization (which ApiJson turns into 400).
    for raw in [
        r#"{"target":"claude/worker","events":["waiting"],"waitingAfterSeconds":12.5}"#,
        r#"{"target":"claude/worker","events":["waiting"],"waitingAfterSeconds":30.0}"#,
        r#"{"target":"claude/worker","events":["waiting"],"waitingAfterSeconds":-10}"#,
    ] {
        assert!(
            droppen_http::extract::deserialize_json::<SubscribeStatusBody>(raw.as_bytes()).is_err(),
            "must reject {raw}"
        );
    }

    // Existing 45s subscription is untouched.
    let t0 = now_ms();
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-intact", "worker", "Bash: echo ok"), t0));
    status::tick(&state.drive, t0 + 44 * SEC).await;
    assert_eq!(sent_to(&cfg, "alice").len(), 0, "45s threshold still intact");
    status::tick(&state.drive, t0 + 45 * SEC).await;
    assert_eq!(sent_to(&cfg, "alice").len(), 1, "fires at original 45s");

    // Exact boundaries 10 and 86400 are accepted.
    let min_ok = subscribe_with_wait(&state, "alice", "claude/worker", &["waiting"], Some(10))
        .await
        .expect("10s valid");
    assert_eq!(min_ok.waiting_after_seconds, Some(10));
    let max_ok = subscribe_with_wait(&state, "alice", "claude/worker", &["waiting"], Some(86_400))
        .await
        .expect("86400s valid");
    assert_eq!(max_ok.waiting_after_seconds, Some(86_400));
}

/// 8. `turn_end` hold cap is unaffected by per-subscription waiting times, and
/// receivers stopped by `loop_limit` are settled so they do not re-trigger on later ticks.
#[tokio::test]
async fn turn_end_hold_cap_unaffected_and_loop_limit_settles_waiting_receiver() {
    let (dir, state, cfg) = harness_with_inbox();
    add_session(dir.path(), &cfg, "bob", SessionScope::Owned, "/repo");
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(300)));

    subscribe_with_wait(&state, "inbox", "*", &["waiting"], Some(15))
        .await
        .expect("inbox wildcard 15s");

    let (leader, _busy_child) = leader_waiting_on_a_busy_worker(&state, dir.path(), &cfg).await;
    // Keep a second busy child so leader's turn_end stays held even though leader has a prompt.
    let busy_child2 = start_worker(&state, dir.path(), &leader, Value::Null).await;
    send(&state, &leader, &format!("claude/{busy_child2}"), "still running").await;
    cfg.lock().unwrap().busy_sessions.insert((Source::Claude, busy_child2));

    let t0 = now_ms();
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-hold", &leader, "Bash: hold"), t0));

    // At 15s: waiting fires, turn_end stays held (hold cap is still 5m).
    status::tick(&state.drive, t0 + 15 * SEC).await;
    let inbox_msgs = sent_to(&cfg, "inbox");
    assert_eq!(inbox_msgs.iter().filter(|m| m.contains(" event=\"waiting\" ")).count(), 1);
    assert_eq!(inbox_msgs.iter().filter(|m| m.contains(" event=\"turn_end\" ")).count(), 0);

    status::tick(&state.drive, t0 + 4 * MINUTE).await;
    assert_eq!(
        sent_to(&cfg, "inbox").iter().filter(|m| m.contains(" event=\"turn_end\" ")).count(),
        0,
        "hold cap is 5m, unaffected by 15s waitingAfterSeconds"
    );

    status::tick(&state.drive, t0 + 5 * MINUTE + SEC).await;
    let turn_ends: Vec<_> = sent_to(&cfg, "inbox")
        .into_iter()
        .filter(|m| m.contains(" event=\"turn_end\" "))
        .collect();
    assert_eq!(turn_ends.len(), 1, "hold cap released at 5m");
    assert!(turn_ends[0].contains(" held=\"5m\" "), "{}", turn_ends[0]);

    // Loop-limit settlement: a subscriber hitting max_depth gets loop_limit once and is settled
    // in LastReceipt.waiting_receivers so later ticks do not re-trigger it, while another subscriber
    // after depth resets still receives the waiting receipt.
    let (dir2, state2, cfg2) = build_harness();
    for id in ["w", "alice", "bob"] {
        add_session(dir2.path(), &cfg2, id, SessionScope::Owned, "/repo");
    }
    state2.drive.agent_status.set_max_depth(Some(2));
    state2.drive.agent_status.turn_was("claude/w", 2);
    subscribe_with_wait(&state2, "alice", "claude/w", &["waiting"], Some(15))
        .await
        .expect("alice 15s");
    subscribe_with_wait(&state2, "bob", "claude/w", &["waiting"], Some(60))
        .await
        .expect("bob 60s");

    let t2 = now_ms();
    assert!(state2
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-loop", "w", "Bash: loop"), t2));

    status::tick(&state2.drive, t2 + 15 * SEC).await;
    assert_eq!(sent_to(&cfg2, "alice").len(), 1);
    assert!(sent_to(&cfg2, "alice")[0].contains(" event=\"loop_limit\" "));
    assert_eq!(sent_to(&cfg2, "bob").len(), 0);

    // User input resets depth; alice is already settled so she does not receive waiting,
    // while bob reaches 60s and receives his waiting receipt.
    state2.drive.agent_status.note_user_input(Source::Claude, "w", None);
    state2.drive.agent_status.turn_was("claude/w", 0);
    status::tick(&state2.drive, t2 + 60 * SEC).await;
    assert_eq!(sent_to(&cfg2, "alice").len(), 1, "alice was settled when loop_limit ran");
    assert_eq!(sent_to(&cfg2, "bob").len(), 1, "bob receives waiting at 60s");
    assert!(sent_to(&cfg2, "bob")[0].contains(" event=\"waiting\" "));
}

/// Failed per-receiver `WaitingFor` deliveries persist across restart
/// and `restore()` delivers each receiver exactly once with no leftover pending rows.
#[tokio::test]
async fn waiting_for_retries_persist_across_restart_and_restore_delivers_once_each() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice", "bob"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    // Long retry delay ensures both WaitingFor rows remain on disk across restart.
    state
        .drive
        .agent_status
        .set_timings(Duration::from_secs(5), vec![Duration::from_secs(60)]);
    subscribe_with_wait(&state, "alice", "claude/worker", &["waiting"], Some(15))
        .await
        .expect("alice 15s");
    subscribe_with_wait(&state, "bob", "claude/worker", &["waiting"], Some(15))
        .await
        .expect("bob 15s");

    let t0 = now_ms();
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-crash", "worker", "Bash: restart"), t0));

    cfg.lock().unwrap().fail_send = true;
    status::tick(&state.drive, t0 + 15 * SEC).await;
    assert_eq!((sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len()), (0, 0));
    let pending_before = store::db(&state.paths).kv_scope(AGENT_STATUS_PENDING);
    assert_eq!(pending_before.len(), 2, "two per-receiver WaitingFor rows persisted: {pending_before:#?}");

    // Restart with delivery recovered; restore() reads both WaitingFor rows and delivers once each.
    drop(state);
    cfg.lock().unwrap().fail_send = false;
    let state = restart(dir.path(), &cfg);
    status::restore(&state.drive).await;

    assert_eq!(sent_to(&cfg, "alice").len(), 1, "alice gets 1 restored receipt");
    assert_eq!(sent_to(&cfg, "bob").len(), 1, "bob gets 1 restored receipt");
    assert!(sent_to(&cfg, "alice")[0].contains("request-id=\"perm-crash\""));
    assert!(sent_to(&cfg, "bob")[0].contains("request-id=\"perm-crash\""));
    assert!(
        store::db(&state.paths).kv_scope(AGENT_STATUS_PENDING).is_empty(),
        "pending rows cleaned after restore"
    );

    // Subsequent ticks do not duplicate either subscriber.
    status::tick(&state.drive, t0 + 60 * SEC).await;
    assert_eq!((sent_to(&cfg, "alice").len(), sent_to(&cfg, "bob").len()), (1, 1));
}

/// Concurrent ticks racing with a completing retry never deliver
/// a `waiting` receipt twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retrying_waiting_receipt_does_not_duplicate_under_concurrent_ticks() {
    let (dir, state, cfg) = build_harness();
    for n in 0..80 {
        let who = format!("race_r{n}");
        let worker = format!("race_w{n}");
        add_session(dir.path(), &cfg, &who, SessionScope::Owned, "/repo");
        add_session(dir.path(), &cfg, &worker, SessionScope::Owned, "/repo");
        state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(15)));
        state.drive.agent_status.set_timings(
            Duration::from_secs(5),
            vec![
                Duration::from_millis(2 + (n % 5) as u64),
                Duration::from_millis(5),
                Duration::from_millis(10),
                Duration::from_millis(20),
                Duration::from_millis(50),
                Duration::from_millis(100),
                Duration::from_millis(200),
                Duration::from_millis(500),
            ],
        );
        subscribe(&state, &who, &format!("claude/{worker}"), &["waiting"]).await.expect("sub");

        let t0 = now_ms();
        let req = format!("race-p{n}");
        let perms = state.drive.injections.host.permissions();
        assert!(perms.open(&make_perm_spec(&req, &worker, "Bash: race"), t0));

        cfg.lock().unwrap().fail_send = true;
        status::tick(&state.drive, t0 + 20 * SEC).await;
        cfg.lock().unwrap().fail_send = false;

        // Tick concurrently while the retry finishes until the first receipt lands
        // and the pending row drains, then run extra ticks to verify no duplicate.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while count_request(&cfg, &who, &req) == 0 || !store::db(&state.paths).kv_scope(AGENT_STATUS_PENDING).is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "round {n}: waiting receipt never settled (got={})",
                count_request(&cfg, &who, &req)
            );
            status::tick(&state.drive, t0 + 30 * SEC).await;
            tokio::task::yield_now().await;
        }
        for _ in 0..4 {
            status::tick(&state.drive, t0 + 30 * SEC).await;
        }
        let got = count_request(&cfg, &who, &req);
        assert_eq!(got, 1, "round {n}: expected exactly 1 waiting receipt, got {got}");
        assert!(perms.close(&req, PermissionState::Cancelled, t0 + 40 * SEC));
        subscribe(&state, &who, &format!("claude/{worker}"), &[]).await.expect("unsub");
    }
}

/// While a restored pre-upgrade `Slot::Waiting` record is still retrying,
/// `tick()` skips launching a parallel `WaitingFor` flight so the receiver gets 1 receipt.
#[tokio::test]
async fn legacy_in_flight_pending_retry_blocks_duplicate_waiting_delivery_on_tick() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(120)));
    state.drive.agent_status.set_timings(
        Duration::from_secs(5),
        vec![Duration::from_millis(300), Duration::from_millis(300), Duration::from_millis(500)],
    );
    subscribe_with_wait(&state, "alice", "claude/worker", &["waiting"], Some(15))
        .await
        .expect("alice 15s");

    let t0 = now_ms();
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-leg-retry", "worker", "Bash: legacy"), t0));

    let legacy_pending = serde_json::json!({
        "slot": { "waiting": ["perm-leg-retry", t0] },
        "notice": {
            "event": "waiting",
            "subject": "claude/worker",
            "name": null,
            "status": "waiting_permission",
            "error_kind": null,
            "detail": "Bash: legacy",
            "last": null,
            "last_truncated": false,
            "background": 0,
            "rotation": null,
            "request_id": "perm-leg-retry",
            "loop_limit": null,
            "since_ms": t0,
            "now": t0 + 120 * SEC,
            "depth": 1,
            "input": "receipt",
            "held": null
        },
        "receivers": ["claude/alice"]
    });
    store::db(&state.paths).kv_set(
        AGENT_STATUS_PENDING,
        "send/claude/worker|waiting|perm-leg-retry",
        &legacy_pending.to_string(),
    );

    // restore() tries once while failing, leaving the legacy Slot::Waiting flight in `in_flight`.
    cfg.lock().unwrap().fail_send = true;
    status::restore(&state.drive).await;
    assert_eq!(sent_to(&cfg, "alice").len(), 0);

    // Delivery recovers; tick() before the 300ms retry fires must NOT launch a parallel WaitingFor.
    cfg.lock().unwrap().fail_send = false;
    status::tick(&state.drive, t0 + 120 * SEC).await;
    assert_eq!(
        sent_to(&cfg, "alice").len(),
        0,
        "tick must wait for legacy in-flight retry instead of sending a duplicate"
    );

    let delivered = until_sent(&cfg, "alice", 1).await;
    wait_pending_empty(&state.paths).await;
    status::tick(&state.drive, t0 + 180 * SEC).await;
    assert_eq!(delivered.len(), 1);
    assert_eq!(sent_to(&cfg, "alice").len(), 1, "exactly 1 receipt after legacy retry completes");
}

/// Two wildcard subscribers with different thresholds on a session with no WatchRow
/// each receive `waiting` at their own threshold (shorter threshold is not delayed by longer).
#[tokio::test]
async fn two_wildcard_subscribers_with_different_thresholds_each_fire_at_own_time() {
    let (dir, state, cfg) = build_harness();
    for id in ["wc_fast", "wc_slow", "s_wc_only"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(300)));

    subscribe_with_wait(&state, "wc_fast", "*", &["waiting"], Some(20))
        .await
        .expect("wc_fast 20s");
    subscribe_with_wait(&state, "wc_slow", "*", &["waiting"], Some(120))
        .await
        .expect("wc_slow 120s");

    let t0 = now_ms();
    assert!(state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-two-wc", "s_wc_only", "Bash: wc"), t0));

    status::tick(&state.drive, t0 + 19 * SEC).await;
    assert_eq!((sent_to(&cfg, "wc_fast").len(), sent_to(&cfg, "wc_slow").len()), (0, 0));

    status::tick(&state.drive, t0 + 20 * SEC).await;
    assert_eq!((sent_to(&cfg, "wc_fast").len(), sent_to(&cfg, "wc_slow").len()), (1, 0));

    status::tick(&state.drive, t0 + 119 * SEC).await;
    assert_eq!((sent_to(&cfg, "wc_fast").len(), sent_to(&cfg, "wc_slow").len()), (1, 0));

    status::tick(&state.drive, t0 + 120 * SEC).await;
    assert_eq!((sent_to(&cfg, "wc_fast").len(), sent_to(&cfg, "wc_slow").len()), (1, 1));
}

/// Subscribing to a single session without `waiting` still echoes the effective
/// `waitingAfterSeconds` when the caller's `"*"` subscription includes `waiting`.
#[tokio::test]
async fn single_session_without_waiting_still_echoes_effective_wildcard_waiting_after_seconds() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice", "bob"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(300)));

    subscribe_with_wait(&state, "alice", "*", &["waiting"], Some(60))
        .await
        .expect("alice wildcard 60s");

    let err_only = subscribe_with_wait(&state, "alice", "claude/worker", &["error"], None)
        .await
        .expect("alice single-session error");
    assert_eq!(err_only.events, vec![StatusEvent::Error]);
    assert_eq!(err_only.waiting_after_seconds, Some(60));

    let cleared = subscribe_with_wait(&state, "alice", "claude/worker", &[], None)
        .await
        .expect("alice single-session empty");
    assert!(cleared.events.is_empty());
    assert_eq!(cleared.waiting_after_seconds, Some(60));

    // Without '*', a single-session subscription without `waiting` omits waitingAfterSeconds.
    let bob_err = subscribe_with_wait(&state, "bob", "claude/worker", &["error"], None)
        .await
        .expect("bob error");
    assert_eq!(bob_err.waiting_after_seconds, None);
}

/// Unsubscribing removes `waitingAfterSeconds` for that receiver so empty WatchRows
/// are deleted from SQLite and remaining rows revert to byte-identical legacy JSON.
#[tokio::test]
async fn unsubscribing_removes_waiting_after_seconds_and_prunes_empty_watch_row() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice", "bob"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    let db = store::db(&state.paths);

    subscribe_with_wait(&state, "alice", "claude/worker", &["waiting"], Some(25))
        .await
        .expect("alice 25s");
    subscribe_with_wait(&state, "bob", "claude/worker", &["waiting"], None)
        .await
        .expect("bob default");

    // Unsubscribing alice drops her custom time so bob's remaining row omits waitingAfterSeconds.
    subscribe_with_wait(&state, "alice", "claude/worker", &[], None)
        .await
        .expect("alice unsub");
    let raw = db.kv_get(AGENT_STATUS, "claude/worker").expect("bob row kept");
    assert_eq!(raw, r#"{"subscribers":{"claude/bob":["waiting"]}}"#);

    // Unsubscribing the last subscriber with a custom time deletes the WatchRow completely.
    subscribe_with_wait(&state, "bob", "claude/worker", &["waiting"], Some(40))
        .await
        .expect("bob 40s");
    subscribe_with_wait(&state, "bob", "claude/worker", &[], None).await.expect("bob unsub");
    assert!(db.kv_get(AGENT_STATUS, "claude/worker").is_none(), "empty WatchRow removed from SQLite");
}

/// Two prompts opened at the exact same millisecond: if the first (`p1`) is closed while
/// its retry is still in flight and the second (`p2`) settles, `p1`'s late retry must not
/// overwrite `p2`'s marker (`(created_ms, request_id)` order matches `all_pending`).
#[tokio::test]
async fn same_millisecond_two_prompts_late_retry_does_not_clobber_newer_marker() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice", "bob"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(15)));
    state.drive.agent_status.set_timings(
        Duration::from_secs(5),
        vec![
            Duration::from_millis(50),
            Duration::from_millis(100),
            Duration::from_millis(200),
            Duration::from_millis(500),
        ],
    );
    for who in ["alice", "bob"] {
        subscribe(&state, who, "claude/worker", &["waiting"]).await.expect("sub");
    }

    let t0 = now_ms();
    let perms = state.drive.injections.host.permissions();
    assert!(perms.open(&make_perm_spec("p1", "worker", "Bash: one"), t0));
    assert!(perms.open(&make_perm_spec("p2", "worker", "Bash: two"), t0));

    // p1 enters retry while delivery fails.
    cfg.lock().unwrap().fail_send = true;
    status::tick(&state.drive, t0 + 20 * SEC).await;

    // Delivery recovers; p1 is closed and p2 settles at the same created_ms `t0`.
    cfg.lock().unwrap().fail_send = false;
    assert!(perms.close("p1", PermissionState::Cancelled, t0 + 21 * SEC));
    status::tick(&state.drive, t0 + 30 * SEC).await;
    assert_eq!((count_request(&cfg, "alice", "p2"), count_request(&cfg, "bob", "p2")), (1, 1));

    // Wait for p1's late retries to finish; they must not overwrite p2's marker.
    wait_pending_empty(&state.paths).await;
    assert_eq!((count_request(&cfg, "alice", "p1"), count_request(&cfg, "bob", "p1")), (1, 1));
    for i in 0..4 {
        status::tick(&state.drive, t0 + (40 + i * 10) * SEC).await;
    }
    assert_eq!(
        (count_request(&cfg, "alice", "p2"), count_request(&cfg, "bob", "p2")),
        (1, 1),
        "p2 never sent twice"
    );
}

/// Legacy marker without `waitingReceivers` on a permission prompt opened in the same
/// millisecond as a still-open question with a lexicographically smaller id must not loop
/// across ticks after upgrade.
#[tokio::test]
async fn legacy_marker_same_ms_permission_and_question_does_not_loop() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(15)));
    subscribe(&state, "alice", "claude/worker", &["waiting"]).await.expect("sub");

    let t0 = now_ms();
    let host = &state.drive.injections.host;
    store::db(&state.paths).kv_set(AGENT_STATUS_LAST, "claude/worker", &format!(r#"{{"waiting":"z","waitingAt":{t0}}}"#));
    assert!(host.permissions().open(&make_perm_spec("z", "worker", "Bash: z"), t0));
    assert!(host.questions().open("a", "worker", None, &make_question("a?"), t0));

    for i in 0..5 {
        status::tick(&state.drive, t0 + (20 + 10 * i) * SEC).await;
    }
    assert_eq!(count_request(&cfg, "alice", "a"), 1, "question `a` sent once, not looped");
    assert_eq!(count_request(&cfg, "alice", "z"), 0);

    assert!(host.questions().close("a", QuestionState::Cancelled, t0 + 65 * SEC));
    for i in 0..5 {
        status::tick(&state.drive, t0 + (70 + 10 * i) * SEC).await;
    }
    assert_eq!(count_request(&cfg, "alice", "a"), 1);
    assert_eq!(count_request(&cfg, "alice", "z"), 1);
}

/// When a permission prompt and a question open in the exact same millisecond,
/// `Prompts::oldest` breaks ties by `request_id` (matching `all_pending` and `LastReceipt`).
#[tokio::test]
async fn same_millisecond_permission_and_question_oldest_follows_request_id_order() {
    let (dir, state, cfg) = build_harness();
    for id in ["worker", "alice"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(15)));
    subscribe(&state, "alice", "claude/worker", &["waiting"]).await.expect("sub");

    let t0 = now_ms();
    let host = &state.drive.injections.host;
    assert!(host.permissions().open(&make_perm_spec("z", "worker", "Bash: z"), t0));
    assert!(host.questions().open("a", "worker", None, &make_question("a?"), t0));

    for i in 0..5 {
        status::tick(&state.drive, t0 + (20 + 10 * i) * SEC).await;
    }
    assert_eq!(count_request(&cfg, "alice", "a"), 1, "lexicographically earlier `a` picked first");
    assert_eq!(count_request(&cfg, "alice", "z"), 0, "`z` waits until `a` closes");

    assert!(host.questions().close("a", QuestionState::Cancelled, t0 + 65 * SEC));
    for i in 0..3 {
        status::tick(&state.drive, t0 + (70 + 10 * i) * SEC).await;
    }
    assert_eq!(count_request(&cfg, "alice", "a"), 1);
    assert_eq!(count_request(&cfg, "alice", "z"), 1);
}

/// Out-of-range `waitingAfterSeconds` persisted on disk (below 10s or above 86400s)
/// are ignored on read for both single-session rows and `"*"` rows, falling back to default.
#[tokio::test]
async fn out_of_range_disk_waiting_after_seconds_falls_back_to_default() {
    let (dir, state, cfg) = build_harness();
    for id in ["w_low", "w_high", "w_wc", "alice", "wc_low", "wc_high"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    state.drive.agent_status.set_waiting_after(Some(Duration::from_secs(120)));

    let db = store::db(&state.paths);
    db.kv_set(
        AGENT_STATUS,
        "claude/w_low",
        r#"{"subscribers":{"claude/alice":["waiting"]},"waitingAfterSeconds":{"claude/alice":5}}"#,
    );
    db.kv_set(
        AGENT_STATUS,
        "claude/w_high",
        r#"{"subscribers":{"claude/alice":["waiting"]},"waitingAfterSeconds":{"claude/alice":90000}}"#,
    );
    db.kv_set(AGENT_STATUS_ALL, "claude/wc_low", r#"{"events":["waiting"],"waitingAfterSeconds":5}"#);
    db.kv_set(
        AGENT_STATUS_ALL,
        "claude/wc_high",
        r#"{"events":["waiting"],"waitingAfterSeconds":90000}"#,
    );
    state.drive.agent_status.invalidate();

    let t0 = now_ms();
    let perms = state.drive.injections.host.permissions();
    assert!(perms.open(&make_perm_spec("p-low", "w_low", "Bash: low"), t0));
    assert!(perms.open(&make_perm_spec("p-high", "w_high", "Bash: high"), t0));
    assert!(perms.open(&make_perm_spec("p-wc", "w_wc", "Bash: wc"), t0));

    // At 10s and 119s: neither 5s override fires (fell back to 120s default).
    for s in [10, 119] {
        status::tick(&state.drive, t0 + s * SEC).await;
        assert_eq!(count_request(&cfg, "alice", "p-low"), 0, "row 5s ignored at {s}s");
        assert_eq!(count_request(&cfg, "alice", "p-high"), 0, "row 90000s ignored at {s}s");
        assert_eq!(count_request(&cfg, "wc_low", "p-wc"), 0, "wildcard 5s ignored at {s}s");
        assert_eq!(count_request(&cfg, "wc_high", "p-wc"), 0, "wildcard 90000s ignored at {s}s");
    }

    // At 120s: all four fire at the server default (proving 90000s was also ignored).
    status::tick(&state.drive, t0 + 120 * SEC).await;
    assert_eq!(count_request(&cfg, "alice", "p-low"), 1);
    assert_eq!(count_request(&cfg, "alice", "p-high"), 1);
    assert_eq!(count_request(&cfg, "wc_low", "p-wc"), 1);
    assert_eq!(count_request(&cfg, "wc_high", "p-wc"), 1);
}
