//! A spent quota agy reports as a turn's answer — its banner, then
//! `end_turn` — is a limit: the session moves to an account with room and
//! carries its queue there, or holds the queue and says so. An answer that
//! only mentions the banner is an answer, and so is the banner on an account
//! whose own reading has room. And a window about to run out with
//! nowhere to move ahead to is said in the session, once.

use std::path::{Path, PathBuf};
use std::time::Duration;

use droppen_accounts::quota::{QuotaWindow, UsageLogin};
use droppen_accounts::store::{AccountProvider, AccountsStore, Credential};
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_instance::paths::Paths;
use droppen_provider::{AccountChoice, Phase, Provider, ProviderRegistry, SendOptions, SendTo, StartAt};
use droppen_sessions::account::LimitClass;
use droppen_sessions::delivery::ReceiptStatus;
use droppen_sessions::InjectionRunState;

use super::{claim_receipt, install_driver_fake_agy, receipt_status, setup_providers, wait_for};
use crate::sessions::store as agy_store;
use crate::Agy;

/// Every prompt the fake agy was given, in order, with the account directory it ran under.
fn prompts(log: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry["cmd"] == "prompt")
        .map(|entry| {
            (
                entry["gemini_dir"].as_str().unwrap_or_default().to_string(),
                entry["text"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn prompts_on(log: &Path, account_id: &str) -> Vec<String> {
    prompts(log)
        .into_iter()
        .filter(|(dir, _)| dir.contains(account_id))
        .map(|(_, text)| text)
        .collect()
}

async fn transcript(paths: &Paths, session_id: &str) -> PathBuf {
    agy_store(paths).locate_flat(session_id).await.expect("transcript")
}

fn records(transcript: &Path, kind: &str) -> Vec<serde_json::Value> {
    std::fs::read_to_string(transcript)
        .expect("read transcript")
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| record["type"] == kind)
        .collect()
}

fn notices(transcript: &Path) -> Vec<String> {
    records(transcript, "notice")
        .iter()
        .filter_map(|record| record["message"].as_str().map(str::to_owned))
        .collect()
}

/// A fresh reading of one window of `account_id`'s, `used` percent gone.
fn read_window(providers: &ProviderRegistry, account_id: &str, label: &str, used: f64, resets_in: Duration) {
    read_windows(providers, account_id, &[(label, used, resets_in)]);
}

/// A fresh reading of `account_id`'s windows: label, percent gone, and how
/// soon each resets.
fn read_windows(providers: &ProviderRegistry, account_id: &str, windows: &[(&str, f64, Duration)]) {
    let now = std::time::SystemTime::now();
    let iso = |at: std::time::SystemTime| droppen_base::time::iso8601(at);
    let windows = windows
        .iter()
        .map(|&(label, used, resets_in)| QuotaWindow {
            label: label.to_string(),
            used_percent: used,
            remaining_percent: 100.0 - used,
            window_minutes: 0,
            resets_at: Nullable(Some(iso(now + resets_in))),
            updated_at: Optional(Some(iso(now))),
        })
        .collect();
    providers
        .injections()
        .host
        .quota
        .ingest_session(UsageLogin::Account(account_id.to_string()), windows);
}

async fn pool(accounts: &AccountsStore) -> (String, String) {
    let a = accounts
        .create("Pool A", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create A");
    let b = accounts
        .create("Pool B", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create B");
    (a.id, b.id)
}

fn on(account_id: &str) -> SendOptions {
    SendOptions {
        account: AccountChoice::Account(account_id.to_string()),
        ..SendOptions::default()
    }
}

async fn send(agy: &Agy, providers: &ProviderRegistry, session_id: &str, client_id: &str, text: &str) {
    let qid = claim_receipt(providers, client_id, Some(session_id));
    agy.run()
        .send(
            providers.gate(),
            SendTo {
                id: session_id,
                text,
                cwd: None,
                options: &SendOptions {
                    message_id: Some(qid),
                    ..SendOptions::default()
                },
            },
        )
        .await
        .expect("send");
}

/// The banner arrives mid-task, after a tool call, as the in-flight turn's
/// last words, with two more messages queued behind it. The session moves to
/// B: the failed request first, then both queued messages in order, none of
/// them spent on A, and A rests until the banner's reset.
#[tokio::test]
async fn a_quota_banner_moves_the_session_and_replays_the_turn_and_its_queue() {
    let home = tempfile::tempdir().expect("tempdir");
    let (bin, work, log) = (home.path().join("bin"), home.path().join("work"), home.path().join("agy-log.jsonl"));
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let (paths, accounts, providers, alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let (a, b) = pool(&accounts).await;
    let agy_bin = install_driver_fake_agy(&bin, &log, Some(&a));
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "HOLD_TURN refactor the parser",
                options: &on(&a),
            },
        )
        .await
        .expect("start on A");
    wait_for("turn on A working", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;
    send(agy, &providers, &session_id, "client-second", "second request").await;
    send(agy, &providers, &session_id, "client-third", "third request").await;

    std::fs::write(work.join("quota_out"), "1").expect("spend A");
    std::fs::write(work.join("quota_out_after_tool"), "1").expect("after a tool call");
    std::fs::write(work.join("release_turn"), "1").expect("release");

    wait_for("both queued messages ran on B", || {
        receipt_status(&providers, &session_id, "client-third") == Some(ReceiptStatus::Sent)
            && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle && s.queued == 0)
    })
    .await;

    assert_eq!(
        prompts_on(&log, &a),
        ["HOLD_TURN refactor the parser"],
        "A answered one prompt, with its banner"
    );
    let on_b = prompts_on(&log, &b);
    assert_eq!(on_b.len(), 3, "the failed request, then the queue: {on_b:#?}");
    assert!(
        on_b[0].contains("HOLD_TURN refactor the parser"),
        "the continuation names it: {}",
        on_b[0]
    );
    assert_eq!(&on_b[1..], ["second request", "third request"], "in order");
    assert_eq!(receipt_status(&providers, &session_id, "client-second"), Some(ReceiptStatus::Sent));
    assert_eq!(
        accounts.session_account_id_for(&session_id, AccountProvider::Agy).await.as_deref(),
        Some(b.as_str())
    );

    let events = accounts.limit_log().events(Some(&a), 10);
    let event = events.first().expect("a limit recorded against A");
    assert_eq!((event.source.as_str(), event.class), ("agy:reply", LimitClass::Weekly));
    let rests = accounts.limit_log().active_for(&a, droppen_accounts::rest::now_ms());
    assert!(!rests.is_empty(), "A rests");
    let file = transcript(&paths, &session_id).await;
    assert!(
        notices(&file).iter().any(|notice| notice.contains("Pool A") && notice.contains("Pool B")),
        "the switch is in the session: {:?}",
        notices(&file)
    );
    assert!(records(&file, "error").is_empty(), "the banner is not repeated as an error");
    assert!(
        alerts.ends().iter().all(|(state, ..)| *state == InjectionRunState::Ok),
        "no turn ended failed: {:?}",
        alerts.ends()
    );
    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}

/// The quota ran out between two replies of one turn, as it did once for
/// real: the model's own words, agy's usage reading, then the banner, with no
/// tool call between. The banner is still all the turn said last, and the
/// session moves to B.
#[tokio::test]
async fn a_banner_after_the_models_own_reply_moves_the_session() {
    let home = tempfile::tempdir().expect("tempdir");
    let (bin, work, log) = (home.path().join("bin"), home.path().join("work"), home.path().join("agy-log.jsonl"));
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let (_paths, accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let (a, b) = pool(&accounts).await;
    let agy_bin = install_driver_fake_agy(&bin, &log, Some(&a));
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    std::fs::write(work.join("quota_out"), "1").expect("spend A");
    std::fs::write(work.join("quota_out_after_reply"), "1").expect("after a reply");
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "refactor the parser",
                options: &on(&a),
            },
        )
        .await
        .expect("start on A");
    wait_for("moved to B", || {
        prompts_on(&log, &b).len() == 1 && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;

    assert_eq!(prompts_on(&log, &a), ["refactor the parser"]);
    assert!(prompts_on(&log, &b)[0].contains("refactor the parser"), "{:?}", prompts_on(&log, &b));
    assert_eq!(
        accounts.session_account_id_for(&session_id, AccountProvider::Agy).await.as_deref(),
        Some(b.as_str())
    );
    let events = accounts.limit_log().events(Some(&a), 10);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!((events[0].source.as_str(), events[0].class), ("agy:reply", LimitClass::Weekly));
    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}

/// With nowhere to go, the queue waits: nothing behind the banner is sent to
/// the spent account, the session says why, and once the account has room
/// again the turn and the queue carry on there.
#[tokio::test]
async fn a_quota_banner_with_nowhere_to_go_holds_the_queue_and_says_so() {
    let home = tempfile::tempdir().expect("tempdir");
    let (bin, work, log) = (home.path().join("bin"), home.path().join("work"), home.path().join("agy-log.jsonl"));
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let (paths, accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let solo = accounts
        .create("Solo", AccountProvider::Agy, Credential::NativeLogin)
        .await
        .expect("create")
        .id;
    let agy_bin = install_driver_fake_agy(&bin, &log, Some(&solo));
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "HOLD_TURN first request",
                options: &on(&solo),
            },
        )
        .await
        .expect("start");
    wait_for("turn working", || {
        agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Working)
    })
    .await;
    send(agy, &providers, &session_id, "client-second", "second request").await;
    send(agy, &providers, &session_id, "client-third", "third request").await;
    std::fs::write(work.join("quota_out"), "1").expect("spend the account");
    std::fs::write(work.join("release_turn"), "1").expect("release");

    let file = transcript(&paths, &session_id).await;
    wait_for("the hold is said in the session", || {
        notices(&file).iter().any(|notice| notice.contains("没有可切换的账号"))
    })
    .await;
    // Long enough for a burning queue to have burnt.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        prompts(&log).len(),
        1,
        "nothing behind the banner went to the spent account: {:#?}",
        prompts(&log)
    );
    let held = agy.run().resident(&session_id).expect("still there");
    assert_eq!(held.queued, 2, "both messages still queued");
    assert_ne!(receipt_status(&providers, &session_id, "client-second"), Some(ReceiptStatus::Failed));
    assert_ne!(receipt_status(&providers, &session_id, "client-third"), Some(ReceiptStatus::Failed));
    assert!(
        notices(&file)
            .iter()
            .any(|notice| notice.contains("Solo") && notice.contains("没有可切换的账号")),
        "{:?}",
        notices(&file)
    );

    // The quota is back: the held turn goes on, then the queue.
    std::fs::remove_file(work.join("quota_out")).expect("quota back");
    accounts.limit_log().clear(&solo, None).expect("end the rest");
    agy.agy_runs().handle_for_test(&session_id).expect("handle").recheck_hold();
    wait_for("the queue ran", || {
        receipt_status(&providers, &session_id, "client-third") == Some(ReceiptStatus::Sent)
            && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle && s.queued == 0)
    })
    .await;
    let texts: Vec<String> = prompts(&log).into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts.len(), 4, "{texts:#?}");
    assert!(texts[1].contains("Solo"), "the held turn carries on first: {}", texts[1]);
    assert_eq!(&texts[2..], ["second request", "third request"]);
    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}

/// Answers that quote the banner, at length, after other words, or in a tool's
/// output, are answers; so is the banner's bare sentence while the account's
/// own reading has room. Once the reading says the window is spent, that same
/// sentence is the refusal it is.
#[tokio::test]
async fn an_answer_that_only_mentions_the_banner_is_an_answer() {
    let home = tempfile::tempdir().expect("tempdir");
    let (bin, work, log) = (home.path().join("bin"), home.path().join("work"), home.path().join("agy-log.jsonl"));
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let (_paths, accounts, providers, alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let (a, b) = pool(&accounts).await;
    let agy_bin = install_driver_fake_agy(&bin, &log, Some(&a));
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();

    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "QUOTE_BANNER_LONG why did it stop",
                options: &on(&a),
            },
        )
        .await
        .expect("start on A");
    for (turns, (client, text)) in (1..).zip([
        ("client-short", "QUOTE_BANNER_SHORT what did it say"),
        ("client-tool", "BANNER_IN_TOOL read the log"),
        ("client-bare", "BARE_BANNER say the sentence"),
    ]) {
        wait_for("the turn before ended", || {
            prompts(&log).len() == turns && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
        })
        .await;
        send(agy, &providers, &session_id, client, text).await;
    }
    wait_for("the last answer", || {
        prompts(&log).len() == 4 && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;
    assert_eq!(prompts_on(&log, &a).len(), 4, "every one answered on A");
    assert!(accounts.limit_log().events(Some(&a), 10).is_empty(), "no limit recorded");
    assert_eq!(
        accounts.session_account_id_for(&session_id, AccountProvider::Agy).await.as_deref(),
        Some(a.as_str()),
        "nothing moved"
    );
    assert!(
        alerts.ends().iter().all(|(state, ..)| *state == InjectionRunState::Ok),
        "{:?}",
        alerts.ends()
    );

    // The account's own reading says its weekly window is gone, its
    // five-hour one not: the sentence names neither, so either can be it.
    read_windows(
        &providers,
        &a,
        &[("5h", 28.0, Duration::from_secs(3600)), ("weekly", 99.0, Duration::from_secs(3600))],
    );
    send(agy, &providers, &session_id, "client-bare-spent", "BARE_BANNER again").await;
    wait_for("moved to B", || {
        prompts_on(&log, &b).len() == 1 && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;
    assert_eq!(
        accounts.session_account_id_for(&session_id, AccountProvider::Agy).await.as_deref(),
        Some(b.as_str())
    );
    let events = accounts.limit_log().events(Some(&a), 10);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].source, "agy:reply");
    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}

/// The window the banner names decides it, read fresh. Both windows with
/// room: the CLI's banner is an answer, however it is marked. A banner whose
/// reset is the five-hour window's names that one, with room, however full
/// the weekly one. The weekly one spent and the five-hour one not, as when an
/// account last ran out: the banner, whose reset is days out, can only be the
/// weekly one, and it moves the session.
#[tokio::test]
async fn the_window_a_banner_names_decides_it() {
    let home = tempfile::tempdir().expect("tempdir");
    let (bin, work, log) = (home.path().join("bin"), home.path().join("work"), home.path().join("agy-log.jsonl"));
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let (_paths, accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let (a, b) = pool(&accounts).await;
    let agy_bin = install_driver_fake_agy(&bin, &log, Some(&a));
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();
    let (hours, days) = (Duration::from_secs(2 * 3600), Duration::from_secs(4 * 24 * 3600));

    std::fs::write(work.join("quota_out"), "1").expect("A answers with the banner");
    read_windows(&providers, &a, &[("5h", 10.0, hours), ("weekly", 10.0, days)]);
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "first request",
                options: &on(&a),
            },
        )
        .await
        .expect("start on A");
    wait_for("the banner answered on A", || {
        prompts(&log).len() == 1 && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;
    assert!(
        accounts.limit_log().events(Some(&a), 10).is_empty(),
        "no limit while the reading has room"
    );
    assert!(prompts_on(&log, &b).is_empty());

    std::fs::remove_file(work.join("quota_out")).expect("A answers as asked");
    read_windows(&providers, &a, &[("5h", 10.0, hours), ("weekly", 99.0, days)]);
    send(agy, &providers, &session_id, "client-soon", "BANNER_SOON what does it say").await;
    wait_for("the five-hour banner answered on A", || {
        prompts(&log).len() == 2 && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;
    assert!(accounts.limit_log().events(Some(&a), 10).is_empty(), "its window has room");
    assert!(prompts_on(&log, &b).is_empty());

    std::fs::write(work.join("quota_out"), "1").expect("A answers with the banner");
    read_windows(&providers, &a, &[("5h", 28.0, hours), ("weekly", 100.0, days)]);
    send(agy, &providers, &session_id, "client-second", "second request").await;
    wait_for("moved to B", || {
        prompts_on(&log, &b).len() == 1 && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;
    assert_eq!(prompts_on(&log, &a), ["first request", "BANNER_SOON what does it say", "second request"]);
    assert!(prompts_on(&log, &b)[0].contains("second request"), "{:?}", prompts_on(&log, &b));
    let events = accounts.limit_log().events(Some(&a), 10);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!((events[0].source.as_str(), events[0].class), ("agy:reply", LimitClass::Weekly));
    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}

/// The banner whole after a tool call, the way a model pasting it from a log
/// says it, is an answer while the account's fresh reading of the window it
/// names has room. The banner said and then explained is an answer whatever
/// the reading says.
#[tokio::test]
async fn the_banner_pasted_on_a_healthy_account_or_explained_is_an_answer() {
    let home = tempfile::tempdir().expect("tempdir");
    let (bin, work, log) = (home.path().join("bin"), home.path().join("work"), home.path().join("agy-log.jsonl"));
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let (_paths, accounts, providers, alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let (a, b) = pool(&accounts).await;
    let agy_bin = install_driver_fake_agy(&bin, &log, Some(&a));
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();
    let week = Duration::from_secs(3 * 24 * 3600);

    read_window(&providers, &a, "weekly", 5.0, week);
    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "BANNER_PASTED what does the log end on",
                options: &on(&a),
            },
        )
        .await
        .expect("start on A");
    wait_for("the pasted banner answered", || {
        prompts(&log).len() == 1 && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;

    // Its window spent now: the banner and a line about it is still an answer.
    read_window(&providers, &a, "weekly", 99.0, week);
    send(agy, &providers, &session_id, "client-explained", "BANNER_EXPLAINED what did it mean").await;
    wait_for("the explanation answered", || {
        prompts(&log).len() == 2 && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;

    assert_eq!(prompts_on(&log, &a).len(), 2, "both answered on A");
    assert!(prompts_on(&log, &b).is_empty(), "nothing went to B");
    assert!(accounts.limit_log().events(Some(&a), 10).is_empty(), "no limit recorded");
    assert_eq!(
        accounts.session_account_id_for(&session_id, AccountProvider::Agy).await.as_deref(),
        Some(a.as_str()),
        "nothing moved"
    );
    assert!(
        alerts.ends().iter().all(|(state, ..)| *state == InjectionRunState::Ok),
        "{:?}",
        alerts.ends()
    );
    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}

/// A window about to run out with no account known to have room is said in
/// the session, once: not again at the next quiet point, nor when the session
/// is started again after going idle; again for the next window that fills.
#[tokio::test]
async fn nowhere_to_move_ahead_is_said_once_per_window() {
    let home = tempfile::tempdir().expect("tempdir");
    let (bin, work, log) = (home.path().join("bin"), home.path().join("work"), home.path().join("agy-log.jsonl"));
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let (paths, accounts, providers, _alerts) = setup_providers(home.path(), Duration::from_secs(1));
    let (a, b) = pool(&accounts).await;
    let agy_bin = install_driver_fake_agy(&bin, &log, None);
    let _bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
    let agy = providers.provider::<Agy>().expect("agy");
    let work_str = work.to_string_lossy().into_owned();
    let resets_in = Duration::from_secs(2 * 3600);
    // A is past the line; B has room, but not the room a move ahead needs.
    read_window(&providers, &a, "weekly", 96.0, resets_in);
    read_window(&providers, &b, "weekly", 90.0, resets_in);

    let session_id = agy
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "first",
                options: &on(&a),
            },
        )
        .await
        .expect("start on A");
    let file = transcript(&paths, &session_id).await;
    let stuck = || notices(&file).iter().filter(|notice| notice.contains("没有余量足够的账号")).count();
    wait_for("said once", || stuck() == 1).await;
    let said = notices(&file);
    assert!(said.iter().any(|notice| notice.contains("Pool A") && notice.contains("96%")), "{said:?}");

    let mut turns = 1;
    send(agy, &providers, &session_id, "client-again", "again").await;
    turns += 1;
    wait_for("the next turn ended", || {
        prompts(&log).len() == turns && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;
    // The driver goes, as an idle one does, and the next message starts another.
    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
    send(agy, &providers, &session_id, "client-cold", "after a cold start").await;
    turns += 1;
    wait_for("the cold turn ended", || {
        prompts(&log).len() == turns && agy.run().resident(&session_id).is_some_and(|s| s.phase == Phase::Idle)
    })
    .await;
    assert_eq!(stuck(), 1, "not again for the same window");
    assert_eq!(
        accounts.session_account_id_for(&session_id, AccountProvider::Agy).await.as_deref(),
        Some(a.as_str()),
        "it stayed"
    );

    // Another window fills up: that one is said too.
    read_window(&providers, &a, "5h", 97.0, Duration::from_secs(1800));
    send(agy, &providers, &session_id, "client-five", "five hours").await;
    wait_for("said for the next window", || stuck() == 2).await;
    agy.agy_runs().handle_for_test(&session_id).expect("handle").shutdown().await;
}
