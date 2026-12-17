//! Unit and driver-lifecycle tests for the Antigravity (`agy`) session driver:
//! queue preview truncation, receipt transitions, queue continuation after
//! `finish_failed`, `Event::Closed` cleanup, `SteerQueued` refusal, and
//! `interrupt_deadline` escalation.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_accounts::login::Logins;
use droppen_accounts::quota::QuotaCache;
use droppen_accounts::store::AccountsStore;
use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use droppen_provider::receipts::{now_ms, Claim, Kind};
use droppen_provider::{Phase, Provider, ProviderRegistry, QueueOutcome, SendOptions, SendTo, StartAt};
use droppen_sessions::delivery::ReceiptStatus;
use droppen_sessions::Source;
use tokio::sync::mpsc;

use super::{Handle, Message, State};
use crate::login::AgyLogin;
use crate::sessions::store as agy_store;
use crate::Agy;

/// Write a fake `agy` ACP binary supporting synthetic test triggers:
/// - `HOLD_TURN`: stays in `session/prompt` until `release_turn` file appears
/// - `IGNORE_CANCEL`: stays in `session/prompt` and ignores `session/cancel`
/// - `CRASH_ON_MARKER`: polls for `crash_now` file and exits immediately with code 9
/// - `model == "broken-model"`: fails `session/set_config_option` with JSON-RPC error
/// - `model == "exit-after-config"`: answers `session/set_config_option` and exits so
///   the subsequent `session/prompt` write fails or hits EOF
fn install_driver_fake_agy(bin_dir: &Path, log_file: &Path) -> PathBuf {
    let log_json = serde_json::to_string(&log_file.display().to_string()).expect("log path json");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys, time

LOG_FILE = {log_json}

def log(entry):
    with open(LOG_FILE, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry) + "\n")

args = sys.argv[1:]
if not args or args[0] != "acp":
    sys.exit(2)

session_counter = 0
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1, "agentCapabilities": {{"loadSession": True}}}}}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "session/new":
        session_counter += 1
        sid = f"agy-drv-{{os.getpid()}}-{{session_counter}}"
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": sid,
                "configOptions": [
                    {{
                        "id": "model",
                        "name": "Model",
                        "category": "model",
                        "type": "select",
                        "currentValue": "synth-model-a",
                        "options": [
                            {{"value": "synth-model-a", "name": "Synth Model A"}},
                            {{"value": "broken-model", "name": "Broken Model"}},
                            {{"value": "exit-after-config", "name": "Exit After Config"}}
                        ]
                    }}
                ]
            }}
        }}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "session/set_config_option":
        params = msg.get("params", {{}})
        value = params.get("value", "")
        log({{"cmd": "set_config_option", "value": value}})
        if value == "broken-model":
            err = {{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32000, "message": "model switch rejected"}}}}
            sys.stdout.write(json.dumps(err) + "\n")
            sys.stdout.flush()
            continue
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "configOptions": [
                    {{
                        "id": "model",
                        "name": "Model",
                        "category": "model",
                        "type": "select",
                        "currentValue": value,
                        "options": [
                            {{"value": "synth-model-a", "name": "Synth Model A"}},
                            {{"value": "broken-model", "name": "Broken Model"}},
                            {{"value": "exit-after-config", "name": "Exit After Config"}}
                        ]
                    }}
                ]
            }}
        }}
        if value == "exit-after-config":
            # Close stdin before answering so the subsequent `session/prompt`
            # write deterministically hits EPIPE on the parent side.
            os.close(0)
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
            sys.stderr.write("agent died right after config\n")
            sys.stderr.flush()
            sys.exit(7)
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "session/prompt":
        params = msg.get("params", {{}})
        sid = params.get("sessionId", "")
        prompt_text = ""
        for block in params.get("prompt", []):
            if isinstance(block, dict) and block.get("type") == "text":
                prompt_text += block.get("text", "")
        log({{"cmd": "prompt", "sid": sid, "text": prompt_text}})
        if "IGNORE_CANCEL" in prompt_text:
            # Stay busy and ignore any session/cancel until killed by interrupt_deadline.
            time.sleep(30.0)
            sys.exit(0)
        if "CRASH_ON_MARKER" in prompt_text:
            deadline = time.monotonic() + 15.0
            while time.monotonic() < deadline:
                if os.path.exists(os.path.join(os.getcwd(), "crash_now")):
                    sys.stderr.write("synthetic mid-turn crash\n")
                    sys.stderr.flush()
                    sys.exit(9)
                time.sleep(0.02)
        if "HOLD_TURN" in prompt_text:
            deadline = time.monotonic() + 15.0
            while time.monotonic() < deadline and not os.path.exists(os.path.join(os.getcwd(), "release_turn")):
                time.sleep(0.02)
        notif = {{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": "synthetic reply"}}
                }}
            }}
        }}
        sys.stdout.write(json.dumps(notif) + "\n")
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "session/cancel":
        log({{"cmd": "cancel"}})
    elif method == "session/close":
        if req_id is not None:
            sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}) + "\n")
            sys.stdout.flush()
sys.exit(0)
"#,
    );
    let agy_bin = bin_dir.join("agy");
    std::fs::write(&agy_bin, script).expect("write fake agy");
    std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755)).expect("chmod agy");
    agy_bin
}

fn setup_providers(home: &Path, interrupt_step: Duration) -> (Arc<Paths>, Arc<ProviderRegistry>) {
    let paths = Arc::new(Paths::new(home.to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), "agy-drv-test").expect("valid instance");
    dirs.create().expect("dirs");
    let logins = Logins {
        agy: Arc::new(AgyLogin),
        ..Logins::stand_ins()
    };
    let accounts = Arc::new(AccountsStore::new(paths.clone(), logins.clone()));
    let quota = Arc::new(QuotaCache::new(paths.clone(), logins));
    let host = droppen_provider::testing::host(
        paths.clone(),
        &dirs,
        accounts,
        quota,
        Duration::from_secs(60),
        interrupt_step,
        Duration::from_secs(60),
    );
    let injections = droppen_provider::testing::injection_registry_on(host, dirs, droppen_provider::testing::no_decoration());
    let providers = ProviderRegistry::new(injections, |reg, inj| {
        reg.register(Arc::new(Agy::new(inj.clone())));
    });
    (paths, providers)
}

fn claim_receipt(providers: &ProviderRegistry, client_id: &str, session_id: Option<&str>) -> String {
    let receipts = providers.injections().host.receipts().clone();
    let Claim::Owned { qid } = receipts
        .claim(client_id, Kind::Message, Source::Agy, session_id, now_ms())
        .expect("claim receipt")
    else {
        panic!("expected new claim for {client_id}");
    };
    receipts.complete(client_id, "{}", session_id, now_ms());
    qid
}

fn receipt_status(providers: &ProviderRegistry, session_id: &str, client_id: &str) -> Option<ReceiptStatus> {
    providers
        .injections()
        .host
        .receipts()
        .for_session(Source::Agy, session_id, now_ms())
        .into_iter()
        .find(|r| r.client_message_id == client_id)
        .map(|r| r.status)
}

async fn wait_for<F: Fn() -> bool>(label: &str, cond: F) {
    for _ in 0..300 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {label}");
}

#[test]
fn queued_preview_truncates_without_ellipsis_and_excludes_continuations() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = State::default();
    let long_unicode = "🚀".repeat(215);
    state.queue.push_back(Message {
        id: "q-long".into(),
        text: long_unicode,
        images: Vec::new(),
        files: Vec::new(),
        model: None,
        effort: None,
        permission: None,
        account: None,
        switches: 0,
        is_continuation: false,
    });
    state.queue.push_back(Message {
        id: "q-cont".into(),
        text: "internal continuation".into(),
        images: Vec::new(),
        files: Vec::new(),
        model: None,
        effort: None,
        permission: None,
        account: None,
        switches: 1,
        is_continuation: true,
    });
    state.queue.push_back(Message {
        id: "q-short".into(),
        text: "follow up".into(),
        images: Vec::new(),
        files: Vec::new(),
        model: None,
        effort: None,
        permission: None,
        account: None,
        switches: 0,
        is_continuation: false,
    });

    let handle = Handle::new(tx, Arc::new(Mutex::new(state)));
    let snap = handle.state();
    assert_eq!(snap.queued, 2, "queued must match visible queued_messages.len() without continuations");
    assert_eq!(snap.queued_messages.len(), 2);
    assert_eq!(snap.queued_messages[0].id, "q-long");
    assert_eq!(snap.queued_messages[0].text.chars().count(), 200);
    assert_eq!(snap.queued_messages[0].text, "🚀".repeat(200));
    assert!(!snap.queued_messages[0].text.ends_with('…'), "preview must not embed ellipsis");
    assert_eq!(snap.queued_messages[1].id, "q-short");
    assert_eq!(snap.queued_messages[1].text, "follow up");
}

#[tokio::test]
async fn receipts_sent_drop_failed_steer_refused_and_turn_started_at_cleared() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = install_driver_fake_agy(&bin, &log);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let (_paths, providers) = setup_providers(home.path(), Duration::from_secs(1));
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "HOLD_TURN initial prompt",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");

    wait_for("initial turn working", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;
    assert!(
        agy.run().resident(&session_id).and_then(|s| s.turn_started_at).is_some(),
        "turn_started_at must be set while working"
    );

    // Queue two named messages behind the active turn: one to drop, one >200 chars to run.
    let qid_drop = claim_receipt(&providers, "client-drop", Some(&session_id));
    let qid_long = claim_receipt(&providers, "client-long", Some(&session_id));
    let long_prompt = format!("synthetic-long-{}", "a".repeat(220));

    let s1 = agy
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "message to withdraw",
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_drop.clone()),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue drop");
    let s2 = agy
        .run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: &long_prompt,
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_long.clone()),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue long");
    assert!(s1.queued && s2.queued);

    // Verify resident preview contract on live queued messages.
    let snap = agy.run().resident(&session_id).expect("resident");
    assert_eq!(snap.queued, 2);
    assert_eq!(snap.queued_messages.len(), 2);
    assert_eq!(snap.queued_messages[1].text.chars().count(), 200);
    assert!(!snap.queued_messages[1].text.ends_with('…'));

    // SteerQueued refuses existing entries without cancelling, and returns Unknown for missing ids.
    let refused = agy.run().steer_queued(&session_id, &qid_long).await;
    assert!(matches!(refused, QueueOutcome::Refused { .. }), "expected Refused, got {refused:?}");
    let unknown = agy.run().steer_queued(&session_id, "does-not-exist").await;
    assert_eq!(unknown, QueueOutcome::Unknown);
    let log_before_drop = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(!log_before_drop.contains("\"cmd\": \"cancel\""), "refused steer must not send cancel");

    // DropQueued removes the queued message and marks its receipt Failed.
    let dropped = agy.run().drop_queued(&session_id, &qid_drop).await;
    assert_eq!(dropped, QueueOutcome::Done);
    assert_eq!(receipt_status(&providers, &session_id, "client-drop"), Some(ReceiptStatus::Failed));
    assert_eq!(agy.run().resident(&session_id).expect("resident").queued, 1);

    // Release turn 1 so `client-long` pumps and runs to completion.
    std::fs::write(work.join("release_turn"), "1").expect("release");
    wait_for("long queued prompt delivered and settled", || {
        receipt_status(&providers, &session_id, "client-long") == Some(ReceiptStatus::Sent)
            && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;

    let idle_snap = agy.run().resident(&session_id).expect("idle resident");
    assert_eq!(idle_snap.queued, 0);
    assert_eq!(idle_snap.turn_started_at, None, "turn_started_at must clear on turn end");

    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}

#[tokio::test]
async fn configure_turn_failure_marks_failed_and_pumps_next_queued_message() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = install_driver_fake_agy(&bin, &log);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let (_paths, providers) = setup_providers(home.path(), Duration::from_secs(1));
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "HOLD_TURN turn one",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");
    wait_for("turn one active", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;

    let qid_bad = claim_receipt(&providers, "client-bad-cfg", Some(&session_id));
    let qid_next = claim_receipt(&providers, "client-next-ok", Some(&session_id));

    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "will fail configure_turn",
                cwd: None,
                options: &SendOptions {
                    model: Some("broken-model".into()),
                    message_id: Some(qid_bad),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue bad");
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "follow-up after config failure",
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_next),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue next");

    std::fs::write(work.join("release_turn"), "1").expect("release");

    // `finish_failed` must mark `client-bad-cfg` Failed AND automatically pump `client-next-ok`.
    wait_for("next queued message pumped after finish_failed", || {
        receipt_status(&providers, &session_id, "client-bad-cfg") == Some(ReceiptStatus::Failed)
            && receipt_status(&providers, &session_id, "client-next-ok") == Some(ReceiptStatus::Sent)
            && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;

    let log_raw = std::fs::read_to_string(&log).expect("log");
    assert!(log_raw.contains("follow-up after config failure"));
    assert_eq!(agy.run().resident(&session_id).and_then(|s| s.turn_started_at), None);

    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}

#[tokio::test]
async fn closed_event_and_prompt_failure_fail_remaining_queue_and_exit_cleanly() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = install_driver_fake_agy(&bin, &log);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    let (_paths, providers) = setup_providers(home.path(), Duration::from_secs(1));
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    // Case 1: agent crashes mid-turn while another message is queued behind it.
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "CRASH_ON_MARKER turn",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");
    wait_for("crash turn working", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;

    let qid_stranded = claim_receipt(&providers, "client-stranded", Some(&session_id));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "queued when agent exits",
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_stranded),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue stranded");

    std::fs::write(work.join("crash_now"), "1").expect("crash marker");

    wait_for("driver exits after Event::Closed", || agy.run().resident(&session_id).is_none()).await;
    assert_eq!(
        receipt_status(&providers, &session_id, "client-stranded"),
        Some(ReceiptStatus::Failed),
        "remaining queued message must be marked Failed on Event::Closed"
    );

    // Case 2: agent exits right after `session/set_config_option` so `conn.prompt()` fails.
    let _ = std::fs::remove_file(work.join("crash_now"));
    let session_id_2 = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "warm up session",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start 2");
    wait_for("session 2 idle", || {
        agy.run().resident(&session_id_2).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;

    let qid_prompt_fail = claim_receipt(&providers, "client-prompt-fail", Some(&session_id_2));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id_2,
                text: "prompt into exiting process",
                cwd: None,
                options: &SendOptions {
                    model: Some("exit-after-config".into()),
                    message_id: Some(qid_prompt_fail),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("send prompt fail");

    wait_for("prompt-fail driver exits and marks Failed", || {
        agy.run().resident(&session_id_2).is_none() && receipt_status(&providers, &session_id_2, "client-prompt-fail") == Some(ReceiptStatus::Failed)
    })
    .await;
}

#[tokio::test]
async fn interrupt_deadline_terminates_unresponsive_agent_and_fails_queue() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    let agy_bin = install_driver_fake_agy(&bin, &log);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);

    // Short interrupt escalation step so the test finishes quickly.
    let (paths, providers) = setup_providers(home.path(), Duration::from_millis(250));
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "IGNORE_CANCEL long turn",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");
    wait_for("unresponsive turn working", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;

    let qid_waiting = claim_receipt(&providers, "client-behind-stuck", Some(&session_id));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: &session_id,
                text: "waiting behind stuck turn",
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid_waiting),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("queue behind stuck turn");

    // Request interrupt; fake agent ignores `session/cancel` so `interrupt_deadline` must escalate.
    assert!(agy.run().interrupt(&session_id));

    wait_for("interrupt_deadline kills unresponsive agent", || {
        agy.run().resident(&session_id).is_none()
    })
    .await;
    assert_eq!(
        receipt_status(&providers, &session_id, "client-behind-stuck"),
        Some(ReceiptStatus::Failed)
    );

    let transcript_path = agy_store(&paths).locate_flat(&session_id).await.expect("transcript");
    let raw = std::fs::read_to_string(&transcript_path).expect("read transcript");
    assert!(
        raw.contains("did not stop after cancel; terminated"),
        "transcript should record interrupt timeout escalation: {raw}"
    );
}
