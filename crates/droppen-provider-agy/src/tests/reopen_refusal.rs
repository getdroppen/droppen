//! Reopening an idle session's conversation: the newest native id however far
//! back it was recorded, a new conversation only when Antigravity says it has
//! no such one, and the old one kept when it could not be reached this time
//! or Antigravity answered with any other error.

use std::io::Write;
use std::path::Path;

use droppen_acp::transcript::read_latest_header;
use droppen_provider::{Provider, ProviderRegistry, SendOptions, SendTo, StartAt};

use super::{install_fake_agy, read_open_events, setup_agy_providers, wait_turn_done};
use crate::sessions::store as agy_store;
use crate::Agy;

struct Started {
    _home: tempfile::TempDir,
    _bin_guard: crate::testing::AgyBinGuard,
    work: std::path::PathBuf,
    log: std::path::PathBuf,
    paths: std::sync::Arc<droppen_instance::paths::Paths>,
    providers: std::sync::Arc<ProviderRegistry>,
    session_id: String,
}

impl Started {
    fn agy(&self) -> &Agy {
        self.providers.provider::<Agy>().expect("agy provider")
    }

    async fn send(&self, text: &str) -> Result<(), droppen_provider::InjectError> {
        self.agy()
            .run()
            .send(
                self.providers.gate(),
                SendTo {
                    id: &self.session_id,
                    text,
                    cwd: None,
                    options: &SendOptions::default(),
                },
            )
            .await
            .map(drop)
    }

    async fn transcript(&self) -> std::path::PathBuf {
        agy_store(&self.paths).locate_flat(&self.session_id).await.expect("transcript")
    }

    fn records(&self, transcript: &Path, kind: &str) -> Vec<serde_json::Value> {
        std::fs::read_to_string(transcript)
            .expect("read transcript")
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|record| record["type"] == kind)
            .collect()
    }
}

/// A session that ran one turn, its process gone as an idle one's goes.
async fn idle_session() -> Started {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home.path().join("bin");
    let work = home.path().join("work");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(&work).expect("work");
    let log = home.path().join("agy-log.jsonl");
    let (paths, _accounts, providers) = setup_agy_providers(home.path());
    let agy_bin = install_fake_agy(&bin, &log, None);
    let bin_guard = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
    let work_str = work.to_string_lossy().into_owned();
    let session_id = providers
        .provider::<Agy>()
        .expect("agy provider")
        .run()
        .start(
            providers.gate(),
            StartAt {
                cwd: &work_str,
                text: "first",
                options: &SendOptions::default(),
            },
        )
        .await
        .expect("start");
    wait_turn_done(&providers, &session_id, 1, &log).await;
    let started = Started {
        _home: home,
        _bin_guard: bin_guard,
        work,
        log,
        paths,
        providers,
        session_id,
    };
    started
        .agy()
        .agy_runs()
        .handle_for_test(&started.session_id)
        .expect("handle")
        .shutdown()
        .await;
    started
}

/// Antigravity exits while reopening the conversation: the send fails, no new
/// conversation takes the old one's place, and the next send reopens the old.
#[tokio::test]
async fn a_reopen_that_fails_short_of_an_answer_keeps_the_conversation_for_the_next_try() {
    let session = idle_session().await;
    let file = session.transcript().await;
    let native = read_latest_header(&file).await.expect("header").agent_session_id.expect("a native id");

    std::fs::write(session.work.join("fail_spawn"), "1").expect("fail_spawn");
    let failed = session.send("second").await;
    assert!(failed.is_err(), "the send fails rather than going to a new conversation");
    let opens = read_open_events(&session.log);
    let load = opens
        .iter()
        .position(|open| open["method"] == "session/load")
        .expect("a reopen was tried");
    assert_eq!(opens[load]["sid"], native.as_str());
    assert!(
        opens[load..].iter().all(|open| open["method"] != "session/new"),
        "no new conversation was opened: {opens:#?}"
    );
    assert!(session.records(&file, "session_switch").is_empty(), "nothing switched");
    assert_eq!(
        read_latest_header(&file).await.expect("header").agent_session_id.as_deref(),
        Some(native.as_str()),
        "the session still names its conversation"
    );

    std::fs::remove_file(session.work.join("fail_spawn")).expect("rm fail_spawn");
    session.send("third").await.expect("the next send");
    wait_turn_done(&session.providers, &session.session_id, 2, &session.log).await;
    let last = read_open_events(&session.log).last().cloned().expect("an open");
    assert_eq!(
        (last["method"].as_str(), last["sid"].as_str()),
        (Some("session/load"), Some(native.as_str()))
    );
    session
        .agy()
        .agy_runs()
        .handle_for_test(&session.session_id)
        .expect("handle")
        .shutdown()
        .await;
}

/// Antigravity answers the reopen with an error that is not "no such
/// conversation": the send fails, no new conversation takes the old one's
/// place, and the next send reopens the old.
#[tokio::test]
async fn a_reopen_answered_with_another_error_keeps_the_conversation_for_the_next_try() {
    let session = idle_session().await;
    let file = session.transcript().await;
    let native = read_latest_header(&file).await.expect("header").agent_session_id.expect("a native id");

    std::fs::write(session.work.join("fail_load_internal"), "1").expect("fail_load_internal");
    let failed = session.send("second").await.expect_err("the send fails rather than going to a new conversation");
    assert!(failed.to_string().contains("internal error"), "the agent's answer is the reason: {failed}");
    let opens = read_open_events(&session.log);
    let load = opens.iter().position(|open| open["method"] == "session/load").expect("a reopen was tried");
    assert!(
        opens[load..].iter().all(|open| open["method"] != "session/new"),
        "no new conversation was opened: {opens:#?}"
    );
    assert!(session.records(&file, "session_switch").is_empty(), "nothing switched");
    assert!(session.records(&file, "notice").is_empty(), "no new conversation to tell of");

    std::fs::remove_file(session.work.join("fail_load_internal")).expect("rm fail_load_internal");
    session.send("third").await.expect("the next send");
    wait_turn_done(&session.providers, &session.session_id, 2, &session.log).await;
    let last = read_open_events(&session.log).last().cloned().expect("an open");
    assert_eq!((last["method"].as_str(), last["sid"].as_str()), (Some("session/load"), Some(native.as_str())));
    session.agy().agy_runs().handle_for_test(&session.session_id).expect("handle").shutdown().await;
}

/// Antigravity answers that it has no such conversation: the session goes on
/// in a new one, and says so where its user reads it.
#[tokio::test]
async fn a_refused_reopen_goes_on_in_a_new_conversation_and_says_so() {
    let session = idle_session().await;
    let file = session.transcript().await;
    std::fs::write(session.work.join("fail_load"), "1").expect("fail_load");
    session.send("second").await.expect("send");
    wait_turn_done(&session.providers, &session.session_id, 2, &session.log).await;

    let last = read_open_events(&session.log).last().cloned().expect("an open");
    assert_eq!(last["method"], "session/new");
    let switches = session.records(&file, "session_switch");
    assert_eq!(switches.len(), 1);
    assert_eq!(switches[0]["agentSessionId"], last["sid"]);
    let notices: Vec<String> = session
        .records(&file, "notice")
        .iter()
        .filter_map(|record| record["message"].as_str().map(str::to_owned))
        .collect();
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("no record of") && notice.contains("earlier context")),
        "{notices:?}"
    );
    session
        .agy()
        .agy_runs()
        .handle_for_test(&session.session_id)
        .expect("handle")
        .shutdown()
        .await;
}

/// A switch recorded a megabyte before the end of the transcript is still the
/// conversation an idle session reopens.
#[tokio::test]
async fn a_switch_far_back_in_the_transcript_is_the_conversation_reopened() {
    let session = idle_session().await;
    let file = session.transcript().await;
    {
        let mut out = std::fs::OpenOptions::new().append(true).open(&file).expect("open transcript");
        writeln!(
            out,
            r#"{{"agentSessionId":"agy-switched-far","type":"session_switch","timestamp":"2026-01-01T00:00:01Z"}}"#
        )
        .expect("switch");
        let line = format!(
            r#"{{"type":"assistant","text":"{}","timestamp":"2026-01-01T00:00:02Z"}}"#,
            "x".repeat(500)
        );
        for _ in 0..2_200 {
            writeln!(out, "{line}").expect("filler");
        }
    }
    assert!(std::fs::metadata(&file).expect("size").len() > 1_000_000);

    session.send("second").await.expect("send");
    wait_turn_done(&session.providers, &session.session_id, 2, &session.log).await;
    let last = read_open_events(&session.log).last().cloned().expect("an open");
    assert_eq!(
        (last["method"].as_str(), last["sid"].as_str()),
        (Some("session/load"), Some("agy-switched-far"))
    );
    session
        .agy()
        .agy_runs()
        .handle_for_test(&session.session_id)
        .expect("handle")
        .shutdown()
        .await;
}

/// What a reopened conversation replays goes into a transcript with none of
/// the conversation left, and only there: one that has it stays as it is.
#[tokio::test]
async fn a_transcript_with_no_conversation_left_takes_the_reopened_replay() {
    let session = idle_session().await;
    let file = session.transcript().await;
    std::fs::write(session.work.join("replay_on_load"), "1").expect("replay_on_load");

    session.send("second").await.expect("send");
    wait_turn_done(&session.providers, &session.session_id, 2, &session.log).await;
    let text = std::fs::read_to_string(&file).expect("read transcript");
    assert!(!text.contains("replayed 0"), "the conversation was there already: {text}");
    session.agy().agy_runs().handle_for_test(&session.session_id).expect("handle").shutdown().await;

    let header = text.lines().next().expect("a header").to_string();
    std::fs::write(&file, format!("{header}\n")).expect("the conversation gone");
    session.send("third").await.expect("send");
    wait_turn_done(&session.providers, &session.session_id, 3, &session.log).await;
    let text = std::fs::read_to_string(&file).expect("read transcript");
    assert!(
        ["replayed 0", "replayed 1", "replayed 2"].iter().all(|said| text.contains(said)),
        "the replay is the transcript's now: {text}"
    );
    session.agy().agy_runs().handle_for_test(&session.session_id).expect("handle").shutdown().await;
}
