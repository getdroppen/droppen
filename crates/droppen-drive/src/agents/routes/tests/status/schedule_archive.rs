//! A schedule's session with `afterRun: archive` that started sessions of its
//! own: it stays until they are finished and its own receipt has gone out.
//! The schedule is fired, its session's helpers are started through
//! `start_session`, and the runner's look is taken by hand, at a time given.

use super::*;

use crate::schedule::model::{ScheduleAction, ScheduleAfterRun, ScheduleRunArchive, ScheduleStatus, ScheduleTrigger, StartSessionAction};
use crate::schedule::store::{ms, Run};
use crate::schedule::{after_run, runner, store as schedules, testing, ScheduleState};

/// The runner's state on the harness.
fn schedule_state(state: &DriveState) -> ScheduleState {
    ScheduleState {
        paths: state.paths.clone(),
        drive: state.drive.clone(),
        global: state.global.clone(),
        cancel: tokio_util::sync::CancellationToken::new(),
    }
}

/// Fire a schedule that archives its session and reports to `inbox`; its
/// session's id.
async fn scheduled(state: &DriveState, dir: &Path) -> String {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let mut action = StartSessionAction::new(Source::Claude, repo.to_string_lossy().into_owned(), "hand it out".to_string());
    action.report_to = Optional(Some("claude/inbox".to_string()));
    action.after_run = Optional(Some(ScheduleAfterRun::Archive));
    let due = std::time::SystemTime::now() - Duration::from_secs(1);
    let mut stored = testing::schedule(
        "nightly",
        ScheduleTrigger::At(droppen_base::time::iso8601(due)),
        ScheduleAction::StartSession(action),
        ScheduleStatus::Active,
    );
    stored.row.next_run_ms = Some(ms(due));
    let db = schedules::db(&state.paths);
    testing::put(&db, stored);
    let claim = runner::claim_due(&db, std::time::SystemTime::now()).expect("claim").remove(0);
    let run = runner::fire(&schedule_state(state), claim).await.expect("a run");
    let session = run.session_ref.0.expect("a session");
    session.strip_prefix("claude/").expect("a Claude session").to_string()
}

/// The run that started `session`, as stored.
fn run_of(state: &DriveState, session: &str) -> Run {
    let row = schedules::db(&state.paths)
        .schedules_read(|s| s.newest_run_of_session(&format!("claude/{session}")))
        .expect("read")
        .expect("the run");
    Run::from_row(row)
}

/// `session`'s turn ends, for its receipts and for its run.
async fn turn_over(state: &DriveState, cfg: &Arc<Mutex<HarnessConfig>>, session: &str, says: &str) {
    say(cfg, session, says);
    ended(state, session, InjectionRunState::Ok, None).await;
    let db = schedules::db(&state.paths);
    after_run::turn_ended(&db, &format!("claude/{session}"), now_ms()).expect("note the turn");
}

/// A turn that ended just now ended a while ago: its end has been told.
fn a_while_after(state: &DriveState, session: &str) {
    state.drive.agent_status.age_turn(&format!("claude/{session}"), Duration::from_secs(30));
}

/// The runner's look, once what is due now or within the next minute is: the
/// run of `session` after it.
async fn look(state: &DriveState, session: &str) -> Run {
    let at = std::time::SystemTime::now() + Duration::from_secs(61);
    for run in after_run::take_due(&schedules::db(&state.paths), at).expect("take") {
        after_run::archive(&schedule_state(state), run).await;
    }
    run_of(state, session)
}

/// `run` still waits, says it is for `helper`, and is looked at again in a
/// minute, without another turn of its session.
fn waits_for(run: &Run, helper: &str) {
    assert_eq!(run.body().archive, Some(ScheduleRunArchive::Pending));
    assert_eq!(
        run.body().archive_error.as_deref(),
        Some(format!("sessions that report to it have not finished: claude/{helper}").as_str())
    );
    let again = run.body().archive_due_ms.expect("due again") - now_ms();
    assert!((50_000..=60_000).contains(&again), "in a minute: {again}ms");
}

fn archived(cfg: &Arc<Mutex<HarnessConfig>>, session: &str) -> bool {
    cfg.lock().unwrap().archived.contains(&(Source::Claude, session.to_string()))
}

/// A helper of `session`'s, whose opening prompt it has taken, a while ago.
async fn helper(state: &DriveState, dir: &Path, cfg: &Arc<Mutex<HarnessConfig>>, session: &str, extra: Value) -> String {
    let helper = start_worker(state, dir, session, extra).await;
    say(cfg, &helper, "on it");
    ended(state, &helper, InjectionRunState::Ok, None).await;
    a_while_after(state, &helper);
    helper
}

/// Whatever a helper still has to do, it is not finished: working, with a
/// message queued or on its way, minding background work, or waiting on a person. Its
/// receipts are off, as those of one that answers with a message are. The
/// session it reports to stays, says why, and is archived once it is done.
#[tokio::test]
async fn a_session_stays_while_a_helper_of_its_is_not_finished() {
    type Change = fn(&DriveState, &Arc<Mutex<HarnessConfig>>, &str);
    let cases: [(&str, Change, Change); 6] = [
        (
            "working",
            |_, cfg, id| assert!(cfg.lock().unwrap().busy_sessions.insert((Source::Claude, id.to_string()))),
            |_, cfg, id| assert!(cfg.lock().unwrap().busy_sessions.remove(&(Source::Claude, id.to_string()))),
        ),
        (
            "a message queued",
            |_, cfg, id| {
                let message = droppen_sessions::QueuedMessage {
                    id: "q-next".to_string(),
                    text: "next".to_string(),
                    steered: false,
                };
                cfg.lock().unwrap().queues.insert((Source::Claude, id.to_string()), vec![message]);
            },
            |_, cfg, id| assert!(cfg.lock().unwrap().queues.remove(&(Source::Claude, id.to_string())).is_some()),
        ),
        (
            "a message on its way",
            |state, _, id| {
                state.drive.agent_status.note_user_input(Source::Claude, id, Some("q-sent"));
            },
            |state, _, id| state.drive.agent_status.forget_input(&format!("claude/{id}"), "q-sent"),
        ),
        (
            "background work",
            |_, cfg, id| assert!(cfg.lock().unwrap().background.insert((Source::Claude, id.to_string()))),
            |_, cfg, id| assert!(cfg.lock().unwrap().background.remove(&(Source::Claude, id.to_string()))),
        ),
        (
            "a permission prompt",
            |state, _, id| {
                let prompt = make_perm_spec("perm-1", id, "Bash: ./deploy.sh");
                assert!(state.drive.injections.host.permissions().open(&prompt, now_ms()));
            },
            |state, _, _| {
                assert!(state
                    .drive
                    .injections
                    .host
                    .permissions()
                    .close("perm-1", PermissionState::Cancelled, now_ms()))
            },
        ),
        (
            "a question",
            |state, _, id| {
                assert!(state
                    .drive
                    .injections
                    .host
                    .questions()
                    .open("ask-1", id, None, &make_question("Ship it?"), now_ms()))
            },
            |state, _, _| assert!(state.drive.injections.host.questions().close("ask-1", QuestionState::Cancelled, now_ms())),
        ),
    ];
    for (case, start, finish) in cases {
        let (dir, state, cfg) = harness_with_inbox();
        let session = scheduled(&state, dir.path()).await;
        let helper = helper(&state, dir.path(), &cfg, &session, serde_json::json!({ "statusReceipts": false })).await;
        start(&state, &cfg, &helper);
        turn_over(&state, &cfg, &session, "handed it out").await;
        assert_eq!(
            sent_to(&cfg, "inbox").len(),
            1,
            "{case}: its own receipt is not held for a helper without receipts"
        );

        waits_for(&look(&state, &session).await, &helper);
        waits_for(&look(&state, &session).await, &helper);
        assert!(!archived(&cfg, &session), "{case}");

        finish(&state, &cfg, &helper);
        let run = look(&state, &session).await;
        assert_eq!(
            (run.body().archive, run.body().archive_error.clone()),
            (Some(ScheduleRunArchive::Archived), None),
            "{case}"
        );
        assert!(archived(&cfg, &session), "{case}");
    }
}

/// A helper at work for longer than the receipts remember who waits for whom
/// is still one: its session stays, though its own `turn_end` went.
#[tokio::test]
async fn a_session_stays_for_a_helper_it_has_not_touched_for_long() {
    let (dir, state, cfg) = harness_with_inbox();
    let session = scheduled(&state, dir.path()).await;
    let helper = helper(&state, dir.path(), &cfg, &session, Value::Null).await;
    let working = (Source::Claude, helper.clone());
    cfg.lock().unwrap().busy_sessions.insert(working.clone());
    state.drive.agent_status.age_link(
        &format!("claude/{session}"),
        &format!("claude/{helper}"),
        status::DEPTH_FADES_AFTER + Duration::from_secs(60),
    );
    turn_over(&state, &cfg, &session, "handed it out").await;
    assert_eq!(sent_to(&cfg, "inbox").len(), 1, "nothing holds its receipt");

    waits_for(&look(&state, &session).await, &helper);
    cfg.lock().unwrap().busy_sessions.remove(&working);
    assert_eq!(look(&state, &session).await.body().archive, Some(ScheduleRunArchive::Archived));
}

/// The session's own `turn_end` is held while its helper works: neither is it
/// archived then, nor before that receipt went out.
#[tokio::test]
async fn the_receipt_reaches_its_report_to_before_the_session_is_archived() {
    let (dir, state, cfg) = harness_with_inbox();
    let session = scheduled(&state, dir.path()).await;
    let helper = helper(&state, dir.path(), &cfg, &session, Value::Null).await;
    let working = (Source::Claude, helper.clone());
    cfg.lock().unwrap().busy_sessions.insert(working.clone());
    turn_over(&state, &cfg, &session, "handed it out").await;
    assert!(sent_to(&cfg, "inbox").is_empty(), "held while the helper works");

    let run = look(&state, &session).await;
    assert_eq!(run.body().archive, Some(ScheduleRunArchive::Pending));
    assert_eq!(
        run.body().archive_error.as_deref(),
        Some("how its turn ended has not reached its reportTo yet")
    );
    assert!(run.body().archive_due_ms.is_some(), "looked at again without another turn");

    // The helper finishes, the session takes that in, and so its own end goes.
    cfg.lock().unwrap().busy_sessions.remove(&working);
    say(&cfg, &helper, "found nothing");
    ended(&state, &helper, InjectionRunState::Ok, None).await;
    assert!(receipts_in(&sent_to(&cfg, &session)).last().expect("a receipt").contains("found nothing"));
    turn_over(&state, &cfg, &session, "ALL DONE").await;
    let heard = sent_to(&cfg, "inbox");
    assert!(heard.len() == 1 && heard[0].contains("ALL DONE"), "{heard:#?}");
    assert!(!archived(&cfg, &session), "the receipt first");

    // So lately ended, the helper's end might not have been told yet.
    waits_for(&look(&state, &session).await, &helper);
    a_while_after(&state, &helper);
    assert_eq!(look(&state, &session).await.body().archive, Some(ScheduleRunArchive::Archived));
}

/// A receipt that could not be handed over yet is as good as a held one.
#[tokio::test]
async fn a_session_stays_while_its_receipt_is_tried_again() {
    let (dir, state, cfg) = harness_with_inbox();
    state
        .drive
        .agent_status
        .set_timings(Duration::from_secs(5), vec![Duration::from_millis(200); 25]);
    let session = scheduled(&state, dir.path()).await;
    cfg.lock().unwrap().fail_send = true;
    turn_over(&state, &cfg, &session, "done").await;
    let run = look(&state, &session).await;
    assert_eq!(
        run.body().archive_error.as_deref(),
        Some("how its turn ended has not reached its reportTo yet")
    );
    assert!(!archived(&cfg, &session));

    cfg.lock().unwrap().fail_send = false;
    assert_eq!(until_sent(&cfg, "inbox", 1).await.len(), 1);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while look(&state, &session).await.body().archive != Some(ScheduleRunArchive::Archived) {
        assert!(std::time::Instant::now() < deadline, "archived once the receipt went");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The receipts still to be handed over, on disk.
fn pending_rows(state: &DriveState) -> usize {
    schedules::db(&state.paths)
        .kv_scope(droppen_instance::db::scope::AGENT_STATUS_PENDING)
        .len()
}

/// A receipt given up on keeps nothing waiting: its session is archived.
#[tokio::test]
async fn a_receipt_given_up_on_does_not_keep_the_session() {
    let (dir, state, cfg) = harness_with_inbox();
    state
        .drive
        .agent_status
        .set_timings(Duration::from_secs(5), vec![Duration::from_millis(10); 2]);
    let session = scheduled(&state, dir.path()).await;
    cfg.lock().unwrap().fail_send = true;
    turn_over(&state, &cfg, &session, "done").await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while pending_rows(&state) > 0 {
        assert!(std::time::Instant::now() < deadline, "given up after its retries");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(sent_to(&cfg, "inbox").is_empty());
    assert_eq!(look(&state, &session).await.body().archive, Some(ScheduleRunArchive::Archived));
}

/// Right after a restart a receipt the last run left is on disk only, until
/// it is taken up: the session it is about stays, and so does the one it is
/// for. Handed over, it keeps neither.
#[tokio::test]
async fn a_receipt_left_on_disk_by_a_restart_keeps_its_session_and_its_receiver() {
    for about_the_helper in [false, true] {
        let (dir, state, cfg) = harness_with_inbox();
        state
            .drive
            .agent_status
            .set_timings(Duration::from_secs(5), vec![Duration::from_secs(30)]);
        let shutdown = tokio_util::sync::CancellationToken::new();
        status::watch(&state.drive, shutdown.clone());
        let session = scheduled(&state, dir.path()).await;
        let helper = helper(&state, dir.path(), &cfg, &session, Value::Null).await;
        assert_eq!(pending_rows(&state), 0, "nothing is left to tell");
        let receiver = if about_the_helper {
            turn_over(&state, &cfg, &session, "handed it out").await;
            cfg.lock().unwrap().fail_send = true;
            say(&cfg, &helper, "THE RESULT");
            ended(&state, &helper, InjectionRunState::Ok, None).await;
            session.clone()
        } else {
            cfg.lock().unwrap().fail_send = true;
            turn_over(&state, &cfg, &session, "THE RESULT").await;
            "inbox".to_string()
        };
        assert_eq!(pending_rows(&state), 1, "one receipt could not be handed over");
        shutdown.cancel();
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(state);
        cfg.lock().unwrap().fail_send = false;

        let state = restart(dir.path(), &cfg);
        let run = look(&state, &session).await;
        if about_the_helper {
            waits_for(&run, &helper);
        } else {
            assert_eq!(
                run.body().archive_error.as_deref(),
                Some("how its turn ended has not reached its reportTo yet")
            );
        }
        assert!(!archived(&cfg, &session));

        status::restore(&state.drive).await;
        assert!(sent_to(&cfg, &receiver).last().expect("a receipt").contains("THE RESULT"));
        assert_eq!(pending_rows(&state), 0);
        assert_eq!(look(&state, &session).await.body().archive, Some(ScheduleRunArchive::Archived));
    }
}

/// What a helper started comes back through the helper, which is idle
/// meanwhile, so it counts; past an archived helper nothing does. A session
/// that reports elsewhere is no concern of this one.
#[tokio::test]
async fn a_helpers_own_helper_counts_until_the_helper_is_archived() {
    let (dir, state, cfg) = harness_with_inbox();
    let session = scheduled(&state, dir.path()).await;
    let quiet = serde_json::json!({ "statusReceipts": false });
    let between = helper(&state, dir.path(), &cfg, &session, quiet.clone()).await;
    let deep = helper(&state, dir.path(), &cfg, &between, quiet.clone()).await;
    let elsewhere = helper(&state, dir.path(), &cfg, "inbox", quiet).await;
    for busy in [&deep, &elsewhere] {
        cfg.lock().unwrap().busy_sessions.insert((Source::Claude, busy.clone()));
    }
    turn_over(&state, &cfg, &session, "handed it out").await;
    waits_for(&look(&state, &session).await, &deep);

    cfg.lock().unwrap().archived.insert((Source::Claude, between));
    assert_eq!(look(&state, &session).await.body().archive, Some(ScheduleRunArchive::Archived));
}

/// A restart forgets who waits for whom and lets the held receipt go; the
/// helper that still works keeps its session all the same.
#[tokio::test]
async fn a_restart_does_not_archive_a_session_whose_helper_still_works() {
    let (dir, state, cfg) = harness_with_inbox();
    let session = scheduled(&state, dir.path()).await;
    let helper = helper(&state, dir.path(), &cfg, &session, Value::Null).await;
    let working = (Source::Claude, helper.clone());
    cfg.lock().unwrap().busy_sessions.insert(working.clone());
    turn_over(&state, &cfg, &session, "handed it out").await;
    drop(state);

    // Held on disk before it is taken up, and in the tracker after.
    let state = restart(dir.path(), &cfg);
    for taken_up in [false, true] {
        if taken_up {
            status::restore(&state.drive).await;
        }
        let run = look(&state, &session).await;
        assert_eq!(
            run.body().archive_error.as_deref(),
            Some("how its turn ended has not reached its reportTo yet")
        );
    }
    status::tick(&state.drive, now_ms()).await;
    assert_eq!(sent_to(&cfg, "inbox").len(), 1, "the held receipt went after the restart");
    waits_for(&look(&state, &session).await, &helper);
    assert!(!archived(&cfg, &session));

    cfg.lock().unwrap().busy_sessions.remove(&working);
    assert_eq!(look(&state, &session).await.body().archive, Some(ScheduleRunArchive::Archived));
}

/// A session that is itself at work is refused as `archive_session` refuses
/// it, in the same words, and waits for its next turn to end: it is not one of
/// those that report to it.
#[tokio::test]
async fn a_session_at_work_itself_waits_for_its_next_turn() {
    let (dir, state, cfg) = harness_with_inbox();
    let session = scheduled(&state, dir.path()).await;
    turn_over(&state, &cfg, &session, "done").await;
    cfg.lock().unwrap().busy_sessions.insert((Source::Claude, session.clone()));
    let run = look(&state, &session).await;
    assert_eq!((run.body().archive, run.body().archive_due_ms), (Some(ScheduleRunArchive::Pending), None));
    let why = run.body().archive_error.clone().expect("why");
    assert!(why.contains("busy") && !why.contains("report to it"), "{why}");
}
