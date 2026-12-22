use std::path::Path;
use std::time::{Duration, SystemTime};

use droppen_base::time::iso8601;
use droppen_http::error::ApiError;
use droppen_http::openapi_ext::Optional;
use droppen_instance::db::scope::AGENT_STATUS;
use droppen_provider::models::ModelRule;
use droppen_sessions::Source;
use gotcha::axum::http::StatusCode;

use super::*;
use crate::agents::store::{get_meta, list_audit, LOCAL_ACCOUNT};
use crate::composer_prefs::ComposerChoice;
use crate::fake::{gate_archive, was_archived, ArchiveOutcome};
use crate::schedule::after_run;
use crate::schedule::model::{ScheduleAction, ScheduleStatus, ScheduleTrigger};
use crate::schedule::runner::{claim_due, fire};
use crate::schedule::store::{ms, ms_of, time_of, Run};
use crate::schedule::testing;

/// A one-shot `id`, due a second ago, that starts fake session `session` in
/// a directory of its own under `dir`, with what `change` sets; fired.
async fn fired(state: &ScheduleState, dir: &Path, id: &str, session: &str, change: impl FnOnce(&mut StartSessionAction)) -> ScheduleRun {
    let cwd = dir.join(id);
    std::fs::create_dir_all(&cwd).expect("workspace");
    std::fs::write(cwd.join("fake-start-ok"), session).expect("start marker");
    let mut action = StartSessionAction::new(Source::Claude, cwd.to_string_lossy().into_owned(), "go".to_string());
    change(&mut action);
    let due = SystemTime::now() - Duration::from_secs(1);
    let mut stored = testing::schedule(
        id,
        ScheduleTrigger::At(iso8601(due)),
        ScheduleAction::StartSession(action),
        ScheduleStatus::Active,
    );
    stored.row.next_run_ms = Some(ms(due));
    let db = store::db(&state.paths);
    testing::put(&db, stored);
    let claim = claim_due(&db, SystemTime::now())
        .expect("claim")
        .into_iter()
        .find(|claim| claim.schedule_id == id)
        .expect("it is due");
    fire(state, claim).await.expect("a run")
}

/// What `id`'s session was handed as its first message.
fn prompt_of(dir: &Path, id: &str) -> String {
    std::fs::read_to_string(dir.join(id).join("fake-start-text")).expect("the prompt")
}

/// The run that started `session`, as stored.
fn stored_run(state: &ScheduleState, session: &str) -> Run {
    let row = store::db(&state.paths)
        .schedules_read(|s| s.newest_run_of_session(session))
        .expect("read")
        .expect("the run");
    Run::from_row(row)
}

/// Session `session`'s watch row, as `start_session` leaves it.
fn watch_row(state: &ScheduleState, session: &str) -> Option<String> {
    store::db(&state.paths).kv_get(AGENT_STATUS, session)
}

#[test]
fn a_title_gets_the_local_date_and_time_of_its_run() {
    let at = SystemTime::now();
    let local: DateTime<Local> = at.into();
    assert_eq!(
        expand_title("review {date} {time}", at),
        format!("review {} {}", local.format("%Y-%m-%d"), local.format("%H:%M"))
    );
    assert_eq!(expand_title("plain", at), "plain");
}

#[test]
fn a_refusal_reads_as_its_words() {
    assert_eq!(refusal_text(&ApiError::bad_request("cwd is required")), "cwd is required");
    assert_eq!(
        refusal_text(&ApiError::coded(StatusCode::BAD_REQUEST, "unknown_agent", "no agent named x")),
        "unknown_agent: no agent named x"
    );
}

/// A schedule's session is made as `start_session` makes one: its title,
/// written out for the run; the login asked for; its `reportTo`, with
/// receipts on; and the schedule as its creator, in its record and in its
/// first message.
#[tokio::test]
async fn a_schedule_session_is_recorded_as_start_session_records_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let run = fired(&state, dir.path(), "s", "made-1", |action| {
        action.title = Optional(Some("nightly {date}".into()));
        action.account = Optional(Some(LOCAL_ACCOUNT.into()));
        action.report_to = Optional(Some("claude/boss".into()));
    })
    .await;
    assert_eq!(run.status, ScheduleRunStatus::Started);
    assert_eq!(run.session_ref.0.as_deref(), Some("claude/made-1"));
    assert_eq!(run.warning.0, None);
    assert_eq!(run.archive.0, None, "a schedule keeps its sessions unless it says otherwise");

    let meta = get_meta(&state.paths, Source::Claude, "made-1").expect("its record");
    assert_eq!(meta.created_by, "schedule/s");
    assert_eq!(meta.report_to, "claude/boss");
    // `local` is the machine's own login, stored as an account here.
    let account = meta.account.expect("an account");
    assert_eq!(account.name, "Local login");
    assert_eq!(meta.permission_source.as_deref(), Some("default"));

    let scheduled = time_of(ms_of(&run.scheduled_for).expect("a time"));
    let titles = state.drive.titles.read().await;
    assert_eq!(
        titles.get("claude:made-1").map(String::as_str),
        Some(expand_title("nightly {date}", scheduled).as_str())
    );
    let watch = watch_row(&state, "claude/made-1").expect("a watch row");
    assert!(watch.contains("\"reportToReceipts\":true"), "{watch}");

    let prompt = prompt_of(dir.path(), "s");
    assert!(prompt.contains(" created-by=\"schedule/s\""), "{prompt}");
    assert!(prompt.contains(" report-to=\"claude/boss\""), "{prompt}");
    assert!(prompt.contains(" account=\""), "{prompt}");
}

/// The run is written down as soon as the session is there: nobody is
/// waiting to hear what its CLI says it runs on, and a stop before it did
/// would leave a session no run knows of.
#[tokio::test]
async fn a_run_does_not_wait_for_what_the_cli_says_it_runs_on() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let run = tokio::time::timeout(Duration::from_secs(10), fired(&state, dir.path(), "u", "unsaid-1", |_| {}))
        .await
        .expect("the run is recorded without it");
    assert_eq!(run.status, ScheduleRunStatus::Started);
    assert_eq!(stored_run(&state, "claude/unsaid-1").row.id, run.run_id);
}

/// Without a `reportTo` a schedule's session reports to nobody — there is
/// no calling session to default to — and with `statusReceipts: false` it
/// is not watched at all. Its login, unset, is the one New Session picks.
#[tokio::test]
async fn a_schedule_session_reports_to_nobody_unless_asked() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let run = fired(&state, dir.path(), "quiet", "quiet-1", |action| {
        action.status_receipts = Optional(Some(false));
    })
    .await;
    assert_eq!(run.status, ScheduleRunStatus::Started);
    let meta = get_meta(&state.paths, Source::Claude, "quiet-1").expect("its record");
    assert_eq!(meta.report_to, "");
    assert!(meta.account.is_some(), "the default login, settled before the start");
    assert_eq!(watch_row(&state, "claude/quiet-1"), None);
    assert!(!prompt_of(dir.path(), "quiet").contains("report-to="));
}

/// What a schedule leaves unset is what `start_session` would start with:
/// the model and effort New Session remembers, and never its permission mode.
#[tokio::test]
async fn a_schedule_starts_on_the_stored_model_and_effort_but_never_the_stored_permission() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    state
        .drive
        .composer
        .update(
            Source::Claude,
            ModelRule::NAMED,
            None,
            &ComposerChoice {
                model: Optional(Some("opus".into())),
                effort: Optional(Some("medium".into())),
                permission: Optional(Some("acceptEdits".into())),
                ..Default::default()
            },
        )
        .await
        .expect("remember New Session's choices");
    let run = fired(&state, dir.path(), "d", "defaults-1", |_| {}).await;
    assert_eq!(run.status, ScheduleRunStatus::Started);
    let flags = std::fs::read_to_string(dir.path().join("d").join("fake-start-flags")).expect("flags");
    let flags: serde_json::Value = serde_json::from_str(&flags).expect("json");
    // The fake CLI knows no `auto` mode, so its safe default is none at all.
    assert_eq!(flags, serde_json::json!({"model": "opus", "effort": "medium", "permission": null}));
}

/// What was there when the schedule was saved is checked again when its time
/// comes: a directory or a login gone since fails the run, which says why,
/// and starts nothing.
#[tokio::test]
async fn a_directory_or_a_login_gone_since_fails_the_run_and_starts_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let gone = dir.path().join("gone").to_string_lossy().into_owned();
    let no_dir = fired(&state, dir.path(), "g", "never-1", |action| action.cwd = gone.clone()).await;
    let no_login = fired(&state, dir.path(), "l", "never-2", |action| {
        action.account = Optional(Some("removed since".into()));
    })
    .await;
    for (run, why) in [(no_dir, "not a directory"), (no_login, "removed since")] {
        assert_eq!(run.status, ScheduleRunStatus::Failed, "{why}");
        assert_eq!(run.session_ref.0, None, "{why}");
        assert!(
            run.error.0.as_deref().is_some_and(|error| error.contains(why)),
            "{why}: {:?}",
            run.error.0
        );
    }
    for id in ["g", "l"] {
        assert!(!dir.path().join(id).join("fake-start-text").exists(), "{id}: nothing was started");
    }
    assert_eq!(get_meta(&state.paths, Source::Claude, "never-1"), None);
    assert_eq!(get_meta(&state.paths, Source::Claude, "never-2"), None);
}

/// A `reportTo` archived since the schedule was saved does not stop the
/// run: the session starts, reporting there all the same, and the run says
/// what is wrong.
#[tokio::test]
async fn a_schedule_whose_report_to_is_archived_starts_all_the_same_and_says_so() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let run = fired(&state, dir.path(), "r", "r-1", |action| {
        action.report_to = Optional(Some("claude/archived-boss".into()));
    })
    .await;
    assert_eq!(run.status, ScheduleRunStatus::Started);
    let warning = run.warning.0.expect("a warning");
    assert!(warning.contains("claude/archived-boss") && warning.contains("archived"), "{warning}");
    assert_eq!(stored_run(&state, "claude/r-1").body().warning.as_deref(), Some(warning.as_str()));
    let meta = get_meta(&state.paths, Source::Claude, "r-1").expect("its record");
    assert_eq!(meta.report_to, "claude/archived-boss");
}

/// `afterRun: archive`: the session goes a minute after its turn ends, as
/// `archive_session` would archive it, never by force, and the run says so;
/// a schedule that keeps its sessions has nothing taken.
#[tokio::test]
async fn a_schedule_that_archives_its_session_does_so_a_minute_after_its_turn() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    // `ended-`: the fake session's first turn is over by the time it starts.
    let run = fired(&state, dir.path(), "a", "ended-a-1", |action| {
        action.after_run = Optional(Some(ScheduleAfterRun::Archive));
    })
    .await;
    assert_eq!(run.archive.0, Some(ScheduleRunArchive::Pending));
    let kept = fired(&state, dir.path(), "k", "ended-k-1", |_| {}).await;
    assert_eq!(kept.archive.0, None);

    let ended = ms_of("2026-01-01T00:00:01Z").expect("the fake turn's end");
    assert_eq!(stored_run(&state, "claude/ended-a-1").body().archive_due_ms, Some(ended + 60_000));
    assert!(
        after_run::take_due(&db, time_of(ended + 59_000)).expect("take").is_empty(),
        "not before the minute is up"
    );
    let due = after_run::take_due(&db, SystemTime::now()).expect("take");
    assert_eq!(due.len(), 1, "only the session whose schedule archives it");
    after_run::archive(&state, due.into_iter().next().expect("one")).await;

    assert!(was_archived(&state.paths, "ended-a-1"));
    assert!(!was_archived(&state.paths, "ended-k-1"));
    let after = stored_run(&state, "claude/ended-a-1");
    assert_eq!(after.body().archive, Some(ScheduleRunArchive::Archived));
    assert_eq!(after.body().archive_error, None);
    let audit = list_audit(&state.paths, Some("claude/ended-a-1"), 10);
    let entry = audit.iter().find(|entry| entry.action == "archive_session").expect("audited");
    assert_eq!(entry.caller_ref, "schedule/a");
    assert!(entry.summary.contains("force=false"), "{}", entry.summary);
}

/// A session that is not idle when its minute is up stays; the refusal is
/// kept on the run, and the next turn that ends tries again.
#[tokio::test]
async fn a_session_that_is_not_idle_is_kept_and_archived_after_its_next_turn() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = testing::state(dir.path());
    let db = store::db(&state.paths);
    fired(&state, dir.path(), "b", "ended-b-1", |action| {
        action.after_run = Optional(Some(ScheduleAfterRun::Archive));
    })
    .await;

    let (_entered, release) = gate_archive(&state.paths, "ended-b-1", ArchiveOutcome::Err("the session has a message queued".into()));
    release.send(()).expect("release the gate");
    let due = after_run::take_due(&db, SystemTime::now()).expect("take");
    after_run::archive(&state, due.into_iter().next().expect("due")).await;
    assert!(!was_archived(&state.paths, "ended-b-1"));
    let refused = stored_run(&state, "claude/ended-b-1");
    assert_eq!(refused.body().archive, Some(ScheduleRunArchive::Pending));
    assert!(
        refused.body().archive_error.as_deref().is_some_and(|why| why.contains("message queued")),
        "{:?}",
        refused.body().archive_error
    );
    assert!(
        after_run::take_due(&db, SystemTime::now() + Duration::from_secs(3600))
            .expect("take")
            .is_empty(),
        "not again until a turn ends"
    );

    let later = SystemTime::now();
    assert!(after_run::turn_ended(&db, "claude/ended-b-1", ms(later)).expect("note"));
    assert!(after_run::take_due(&db, later + Duration::from_secs(59)).expect("take").is_empty());
    let due = after_run::take_due(&db, later + Duration::from_secs(61)).expect("take");
    after_run::archive(&state, due.into_iter().next().expect("due again")).await;
    assert!(was_archived(&state.paths, "ended-b-1"));
    let archived = stored_run(&state, "claude/ended-b-1");
    assert_eq!(archived.body().archive, Some(ScheduleRunArchive::Archived));
    assert_eq!(archived.body().archive_error, None);
}
