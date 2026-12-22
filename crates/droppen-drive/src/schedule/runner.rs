//! The loop that watches the clock, and everything it does when a schedule is due.
//!
//! # Where it is started, and why that matters more than it looks
//!
//! [`spawn`] is called from `app::RemoteHandApp::prepare` **inside the
//! block that has already proven this process holds the instance lock**, beside
//! the adoptions. Anywhere else and it would run in two servers that must not
//! both act: every integration test builds a throwaway in-process server per
//! case. A runner outside the lock would have each of those start the user's
//! real nine-o'clock session — a `cargo test` run would spend tokens. The
//! import of the older binary's tasks ([`super::legacy::reconcile`]) runs here
//! for the same reason: it is the one place that owns the list.
//!
//! # The shape of the loop
//!
//! `interval` + [`MissedTickBehavior::Skip`] + a `select!` on the cancellation
//! token, which is the house pattern [`crate::feed::global`]'s watcher uses,
//! first immediate tick swallowed and all. Five seconds is the grain: the
//! schedules are minute-grained, so the only thing a shorter tick would buy is a
//! more punctual second, and the only thing a longer one would cost is a
//! late-looking run. Once a minute it also retries an import that failed and
//! looks for started sessions that went away mid-turn; once an hour it trims
//! old runs and long-finished schedules.
//!
//! # What a tick does
//!
//! One transaction takes every schedule that is due: it decides about each
//! ([`timing::decide`]), writes its next time down, records a run that was
//! missed, and hands back the ones to fire. Writing the next time first is the
//! whole defence against firing twice: a run that took longer than the
//! interval between two occurrences would otherwise still be due when the
//! next tick came round, and a server that crashed while starting one would
//! start it again when it came back. The runs go out on their own tasks so a
//! slow one cannot hold up the tick behind it, and each writes its own run
//! when it knows what happened.

use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::time::MissedTickBehavior;

use super::model::{
    ScheduleAction, ScheduleOverlap, ScheduleRun, ScheduleRunStatus, ScheduleRunTrigger, ScheduleStatus, ScheduleTrigger, StartSessionAction,
};
use super::store::{self, ms, time_of, NewRun, Run, Stored};
use super::{legacy, timing, ScheduleState};
use droppen_instance::db::{Db, StoreResult};
use droppen_instance::paths::Paths;
use droppen_notify::notify::{self, Level, Nudge};
use droppen_provider::SendOptions;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::Source;

/// How often the clock is consulted.
const TICK: Duration = Duration::from_secs(5);

/// How often a failed import is retried and open runs are looked at.
const HOUSEKEEPING: Duration = Duration::from_secs(60);

/// How often old runs and long-finished schedules are removed.
const PRUNE_EVERY: Duration = Duration::from_secs(3600);

/// How long after it started a session may be gone before its run is marked
/// `exited`: long enough that a CLI still starting is not mistaken for one
/// that died.
const EXITED_AFTER: Duration = Duration::from_secs(60);

/// How far back the look for open runs goes. A run older than this whose turn
/// never ended keeps no outcome.
const OPEN_RUNS_FOR: Duration = Duration::from_secs(24 * 3600);

/// How long scheduler-level alerts are counted over, and how many fit.
///
/// The nudge below goes to [`notify::bark::send`] directly, which means it does
/// **not** pass the per-session limiter on `POST /api/notify` — so it brings its
/// own. Without one, a schedule on `* * * * *` whose `cwd` has been deleted is a
/// notification a minute, forever, and the user's answer to that is to turn the
/// whole channel off.
const ALERT_WINDOW: Duration = Duration::from_secs(10 * 60);
/// How many scheduler alerts fit inside [`ALERT_WINDOW`], across every schedule
/// and every kind of trouble.
///
/// Counted across all of them rather than per schedule on purpose: five
/// schedules all failing is one situation, and hearing about it five times over
/// does not make it five situations.
const ALERT_BURST: usize = 3;

/// When the recent scheduler alerts went out.
static RECENT_ALERTS: LazyLock<Mutex<Vec<Instant>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// Take a slot for a scheduler alert, or report that the window is full.
fn take_alert_slot(now: Instant) -> bool {
    let mut recent = RECENT_ALERTS.lock().expect("schedule alert limiter poisoned");
    recent.retain(|sent| now.duration_since(*sent) < ALERT_WINDOW);
    if recent.len() >= ALERT_BURST {
        return false;
    }
    recent.push(now);
    true
}

/// Take in the older binary's tasks and give the schedules their next times,
/// then start the loop. Returns once both are done, so a caller that awaits it
/// before it serves anything never shows a list from before the import; the
/// loop runs on its own task and stops on the shutdown token.
pub async fn spawn(state: &ScheduleState) {
    let state = state.clone();
    let db = store::db(&state.paths);
    let failed = take_in(&db, SystemTime::now()).err().map(|error| error.to_string());
    tokio::spawn(async move { run(state, db, failed).await });
}

/// What the loop remembers between ticks.
struct Loop {
    /// Whether the older binary's tasks have been taken in this boot. Until
    /// they are, nothing fires: a task the older binary deleted or changed
    /// would otherwise run as it was.
    reconciled: bool,
    /// Whether the store failed last time, so a broken one is logged once.
    broken: bool,
    /// When the runner last did its once-a-minute work.
    housekept: Instant,
    /// When it last pruned.
    pruned: Instant,
}

/// Watch the clock until the server stops. `failed` is why the import at
/// startup did not work, if it did not.
async fn run(state: ScheduleState, db: Arc<Db>, failed: Option<String>) {
    let mut looped = Loop {
        reconciled: failed.is_none(),
        broken: false,
        housekept: Instant::now(),
        pruned: Instant::now(),
    };
    if let Some(error) = failed {
        import_failed(&state, &error).await;
    }
    prune(&db, SystemTime::now());

    let mut ticks = tokio::time::interval(TICK);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticks.tick().await; // the first tick is immediate

    loop {
        tokio::select! {
            _ = state.cancel.cancelled() => break,
            _ = ticks.tick() => {
                if looped.reconciled {
                    tick(&state, &db, &mut looped.broken, SystemTime::now()).await;
                }
                if looped.housekept.elapsed() >= HOUSEKEEPING {
                    looped.housekept = Instant::now();
                    if !looped.reconciled {
                        match take_in(&db, SystemTime::now()) {
                            Ok(()) => looped.reconciled = true,
                            Err(error) => import_failed(&state, &error.to_string()).await,
                        }
                    }
                    sweep_exited(&state, &db, SystemTime::now());
                }
                if looped.pruned.elapsed() >= PRUNE_EVERY {
                    looped.pruned = Instant::now();
                    prune(&db, SystemTime::now());
                }
            }
        }
    }

    tracing::debug!("schedule runner stopped");
}

/// Take in the older binary's tasks, then [`boot`]. When the import does not
/// work it is tried again a minute later; nothing is lost meanwhile, since the
/// import never changes the task rows.
fn take_in(db: &Db, now: SystemTime) -> StoreResult<()> {
    let done = legacy::reconcile(db)?;
    if done != legacy::Reconciled::default() {
        tracing::info!(
            imported = done.imported,
            updated = done.updated,
            deleted = done.deleted,
            runs = done.runs,
            "took in the scheduled tasks an older build left"
        );
    }
    boot(db, now);
    Ok(())
}

/// Say that the import did not work, once per alert budget.
async fn import_failed(state: &ScheduleState, error: &str) {
    tracing::error!(%error, "cannot take in the scheduled tasks; retrying in a minute");
    alert(
        &state.paths,
        "scheduled tasks",
        &format!("the scheduled tasks could not be brought over: {error}"),
    )
    .await;
}

/// Give every active schedule that has no next time one.
///
/// Run once at startup. A schedule that has a next time keeps it: the first
/// tick decides about it exactly as any tick would, so a time that came while
/// the server was down is on time within the grace, made up if the schedule
/// asks for that, and recorded as missed otherwise ([`timing`]).
///
/// It is also where a schedule whose expression no longer parses — a croner
/// that has tightened, or a hand-edited row — gets said so, once.
pub(crate) fn boot(db: &Db, now: SystemTime) {
    let outcome = db.schedules(|s| {
        for row in s.all()? {
            let mut stored = Stored::from_row(row);
            if !stored.is_known() || stored.status() != Some(ScheduleStatus::Active) || stored.row.next_run_ms.is_some() {
                continue;
            }
            let before = (stored.row.clone(), stored.body.clone());
            super::reschedule(&mut stored, now);
            if (stored.row.clone(), stored.body.clone()) != before {
                store::put(s, &mut stored)?;
            }
        }
        Ok(())
    });
    if let Err(error) = outcome {
        tracing::error!(%error, "cannot schedule the schedules; the first tick will try again");
    }
}

/// Remove old runs and long-finished schedules.
fn prune(db: &Db, now: SystemTime) {
    match store::prune(db, now) {
        Ok((0, 0)) => {}
        Ok((runs, schedules)) => tracing::info!(runs, schedules, "removed old schedule runs and long-finished schedules"),
        Err(error) => tracing::warn!(%error, "cannot remove old schedule runs"),
    }
}

/// A due schedule, taken: its next time is already written down.
#[derive(Debug, Clone)]
pub(crate) struct Claim {
    /// The schedule's id.
    pub schedule_id: String,
    /// Its name, for the envelope and the log.
    pub name: String,
    /// What to do.
    pub action: ScheduleAction,
    /// Whether a busy previous session skips this run.
    pub overlap: ScheduleOverlap,
    /// Whether it starts the way the scheduled-task routes always did.
    pub legacy_start: bool,
    /// The run's id, minted now so the envelope can name it.
    pub run_id: String,
    /// How the run came about.
    pub trigger: ScheduleRunTrigger,
    /// The time it is for.
    pub scheduled_ms: i64,
    /// When it was taken.
    pub fired_ms: i64,
}

impl Claim {
    /// A claim on `stored`, which [`Stored::is_known`] said yes to.
    fn of(stored: &Stored, trigger: ScheduleRunTrigger, scheduled_for: SystemTime, now: SystemTime) -> Option<Self> {
        let body = stored.body.as_ref()?;
        Some(Self {
            schedule_id: stored.id().to_string(),
            name: body.name.clone(),
            action: stored.action()?,
            overlap: body.overlap(),
            legacy_start: body.legacy_start,
            run_id: super::new_id(),
            trigger,
            scheduled_ms: ms(scheduled_for),
            fired_ms: ms(now),
        })
    }
}

/// Move a schedule on past the run that is going out now.
///
/// A one-shot is done. A recurring one gets its next time, unless the run
/// going out is the last its `maxRuns` allows: then it has none until that run
/// says whether it started anything ([`settle`]).
fn advance(stored: &mut Stored, now: SystemTime) {
    match stored.trigger() {
        Some(ScheduleTrigger::At(_)) => stored.set_status(ScheduleStatus::Completed, ms(now)),
        Some(ScheduleTrigger::Cron(_)) => {
            let last = stored
                .body
                .as_ref()
                .is_some_and(|body| body.max_runs.is_some_and(|max| body.run_count.saturating_add(1) >= max));
            if last {
                stored.row.next_run_ms = None;
            } else {
                super::reschedule(stored, now);
            }
        }
        None => {}
    }
}

/// Take everything that is due at `now`.
///
/// Decided outside the write lock, since a schedule making up a gap walks its
/// times; then written in one transaction, each decision only if its row is
/// still the one it was made about. A row that changed meanwhile is left to
/// the next tick, which decides about it as it is.
pub(crate) fn claim_due(db: &Db, now: SystemTime) -> StoreResult<Vec<Claim>> {
    let decided = decide_due(db, now)?;
    take_decided(db, decided, now)
}

/// The schedules due at `now`, each with what to do about it.
fn decide_due(db: &Db, now: SystemTime) -> StoreResult<Vec<(Stored, timing::Due)>> {
    Ok(db
        .schedules_read(|s| s.due(ms(now)))?
        .into_iter()
        .map(Stored::from_row)
        .filter_map(|stored| {
            let due = decide(&stored, now)?;
            (due != timing::Due::NotYet).then_some((stored, due))
        })
        .collect())
}

/// Write down what [`decide_due`] decided, for the rows still as it saw them,
/// and hand back the runs to fire.
fn take_decided(db: &Db, decided: Vec<(Stored, timing::Due)>, now: SystemTime) -> StoreResult<Vec<Claim>> {
    if decided.is_empty() {
        return Ok(Vec::new());
    }
    db.schedules(|s| {
        let mut claims = Vec::new();
        for (mut stored, due) in decided {
            if s.get(stored.id())?.as_ref() != Some(&stored.row) {
                continue;
            }
            let (Some(trigger), Some(name)) = (stored.trigger(), stored.body.as_ref().map(|body| body.name.clone())) else {
                continue;
            };
            match due {
                timing::Due::NotYet => continue,
                timing::Due::OnTime { scheduled_for, .. } => {
                    claims.extend(Claim::of(&stored, ScheduleRunTrigger::Timer, scheduled_for, now));
                    advance(&mut stored, now);
                }
                timing::Due::CatchUp { scheduled_for, late } => {
                    tracing::info!(schedule = %name, late_secs = late.as_secs(), "a schedule's time went by while the server was down; running it once now");
                    claims.extend(Claim::of(&stored, ScheduleRunTrigger::CatchUp, scheduled_for, now));
                    advance(&mut stored, now);
                }
                timing::Due::Missed { scheduled_for, late } => {
                    tracing::info!(schedule = %name, late_secs = late.as_secs(), "a schedule's time went by unattended; not making it up");
                    let run = Run::new(NewRun {
                        id: super::new_id(),
                        schedule_id: stored.id(),
                        scheduled_ms: ms(scheduled_for),
                        fired_ms: ms(now),
                        trigger: ScheduleRunTrigger::Timer,
                        status: ScheduleRunStatus::SkippedMissed,
                        session_ref: None,
                        error: None,
                    });
                    store::put_run(s, &run)?;
                    match trigger {
                        ScheduleTrigger::At(_) => stored.set_status(ScheduleStatus::Completed, ms(now)),
                        ScheduleTrigger::Cron(_) => super::reschedule(&mut stored, now),
                    }
                }
                timing::Due::Expired => stored.set_status(ScheduleStatus::Expired, ms(now)),
            }
            store::put(s, &mut stored)?;
        }
        Ok(claims)
    })
}

/// What a tick does about one schedule, if it is one this binary runs.
fn decide(stored: &Stored, now: SystemTime) -> Option<timing::Due> {
    if !stored.is_known() {
        return None;
    }
    let (trigger, next, body) = (stored.trigger()?, stored.row.next_run_ms?, stored.body.as_ref()?);
    let offset = match trigger {
        ScheduleTrigger::Cron(_) => timing::jitter_offset(stored.id(), body.jitter_seconds),
        ScheduleTrigger::At(_) => Duration::ZERO,
    };
    let expires = body.expires_at.as_deref().and_then(store::ms_of).map(time_of);
    Some(timing::decide(&trigger, offset, time_of(next), body.missed(), expires, now))
}

/// One pass of the clock: take what came due, then act on it.
async fn tick(state: &ScheduleState, db: &Db, broken: &mut bool, now: SystemTime) {
    let claims = match claim_due(db, now) {
        Ok(claims) => {
            if *broken {
                tracing::info!("the schedule store can be written again");
                *broken = false;
            }
            claims
        }
        Err(error) => {
            // Nothing may be fired: a run whose next time was not written down
            // would fire again on the next tick.
            if !*broken {
                tracing::error!(%error, "cannot read or write the schedules; nothing runs until they can be");
                *broken = true;
            }
            return;
        }
    };
    for claim in claims {
        let state = state.clone();
        tokio::spawn(async move { fire(&state, claim).await });
    }
}

/// Do what a claimed run is for, record what happened, and hand back the run.
pub(crate) async fn fire(state: &ScheduleState, claim: Claim) -> Option<ScheduleRun> {
    let ScheduleAction::StartSession(action) = claim.action.clone();

    if claim.overlap == ScheduleOverlap::Skip {
        if let Some(reason) = still_busy(state, &claim.schedule_id) {
            tracing::info!(schedule = %claim.name, reason, "a schedule's previous session is still working; skipping this run");
            return record(state, &claim, ScheduleRunStatus::SkippedBusy, None, None).await;
        }
    }

    // Re-checked at the moment of the spawn as well as when the schedule was
    // saved: a directory that was there in March can be gone in April, and the
    // failure is worth a message rather than an unexplained CLI error.
    let paths = state.paths.clone();
    let cwd = match droppen_workbench::files::resolve_safe(&paths, Some(&action.cwd)) {
        Ok(resolved) if tokio::fs::metadata(&resolved).await.map(|meta| meta.is_dir()).unwrap_or(false) => resolved.to_string_lossy().into_owned(),
        _ => return failed(state, &claim, format!("the working directory is gone: {}", action.cwd)).await,
    };

    let (options, prompt) = start_with(state, &claim, &action).await;
    match state.drive.providers.start_new_session(action.source, &cwd, &prompt, &options).await {
        Ok(id) => {
            tracing::info!(schedule = %claim.name, source = %action.source, session = %id, "a schedule started a session");
            // The run first, so a first turn that ends from here on finds it;
            // one that ended sooner found nothing to tell, and is asked after.
            let run = record(state, &claim, ScheduleRunStatus::Started, Some(key_of(action.source, &id)), None).await;
            if run.is_some() {
                note_ended_turn(state, action.source, &id);
            }
            // The session started with the model, effort and permission it was
            // handed, which are this schedule's own choices, so they stay this
            // session's own across cold `--resume` restarts (#563).
            if let Err(error) = state
                .drive
                .composer
                .record_start_choice(
                    action.source,
                    state.drive.providers.model_rule(action.source),
                    &id,
                    options.model.as_deref(),
                    options.effort.as_deref(),
                    options.permission.as_deref(),
                )
                .await
            {
                tracing::warn!(session = %id, %error, "cannot record the scheduled session's startup settings");
            }
            // The sidebar has to show the new session before its first transcript
            // line lands, so the refresh names it and the feed retries until it
            // appears — exactly as the composer's own new-session route does.
            state.global.request_refresh(Some((action.source, &id)));
            run
        }
        Err(error) => failed(state, &claim, error.client_message("could not start the session")).await,
    }
}

/// Write how the first turn of `id` ended onto its run, for a turn that was
/// over before the run was: the alert it raised then had no run to tell.
fn note_ended_turn(state: &ScheduleState, source: Source, id: &str) {
    let Some(injection) = state.drive.providers.injection_for(source, id) else {
        return;
    };
    let Some((outcome, why)) = super::alerts::ended(injection.state, injection.error.0, injection.interrupted) else {
        return;
    };
    let at = injection
        .finished_at
        .0
        .as_deref()
        .and_then(store::ms_of)
        .unwrap_or_else(|| ms(SystemTime::now()));
    if let Err(error) = store::finish_first_turn(&store::db(&state.paths), &key_of(source, id), outcome, why, at) {
        tracing::warn!(session = %id, %error, "cannot note how a scheduled session's first turn ended");
    }
}

/// The options and the first message a run starts its session with.
///
/// A task from the scheduled-task routes starts as those always have: what it
/// leaves unset is left to the CLI, and the prompt goes as written. Any other
/// schedule starts as `start_session` does: an unset model and effort are New
/// Session's defaults, an unset permission is the provider's safe mode and
/// never the web's default, and the prompt arrives in the schedule's envelope.
async fn start_with(state: &ScheduleState, claim: &Claim, action: &StartSessionAction) -> (SendOptions, String) {
    let drive = &state.drive;
    let mut options = SendOptions {
        model: action.model.0.clone(),
        effort: action.effort.0.clone(),
        permission: action.permission.0.clone(),
        // The same choice `POST /api/sessions/new` makes: without an explicit
        // account a new session follows the default configured for its own CLI;
        // with none, the machine's own login, unless that login is known to be
        // signed out (`accounts::rotation::start_for`).
        use_default_account: true,
        ..Default::default()
    };
    if claim.legacy_start {
        return (options, action.prompt.clone());
    }
    if options.model.is_none() {
        options.model = crate::agents::routes::ui_default_model(drive, action.source).await;
    }
    if options.effort.is_none() {
        options.effort = crate::agents::routes::ui_default_effort(drive, action.source).await;
    }
    if options.permission.is_none() {
        options.permission = crate::agents::routes::default_start_permission(drive, action.source, None).await;
    }
    let late = Duration::from_millis(u64::try_from(claim.fired_ms.saturating_sub(claim.scheduled_ms)).unwrap_or(0));
    let trigger = match claim.trigger {
        ScheduleRunTrigger::Timer => "timer",
        ScheduleRunTrigger::Manual => "manual",
        ScheduleRunTrigger::CatchUp => "catch_up",
    };
    let prompt = crate::agents::bus::wrap_schedule_prompt(
        &claim.schedule_id,
        &claim.name,
        &claim.run_id,
        trigger,
        &store::iso_ms(claim.scheduled_ms),
        late,
        &action.prompt,
    );
    (options, prompt)
}

/// The session a schedule's newest started run made, as a source and an id.
fn previous_session(paths: &Paths, schedule_id: &str) -> Option<(Source, String)> {
    let db = store::db(paths);
    let run = db.schedules_read(|s| store::newest_started(s, schedule_id)).ok().flatten()?;
    let session = run.row.session_ref?;
    let (source, id) = session.split_once('/')?;
    Some((Source::parse(source)?, id.to_string()))
}

/// Whether the session this schedule last started is still working.
///
/// `None` — not busy — covers every way there is nothing to wait for: the
/// schedule has never started one, or the process it started has since
/// exited. Each CLI answers from where it keeps its runs
/// ([`droppen_provider::Run::schedule_busy`]).
fn still_busy(state: &ScheduleState, schedule_id: &str) -> Option<&'static str> {
    let (source, id) = previous_session(&state.paths, schedule_id)?;
    state.drive.providers.schedule_busy(source, &id)
}

/// Record a run that started nothing, and tell the user's phone if there is
/// one to tell.
///
/// Only *this* kind of failure: the run never started, so no turn exists and
/// nothing downstream will ever report it. A session that starts and then goes
/// wrong is already covered — [`droppen_notify::push::notify_turn`] fires when its turn
/// ends, exactly as it would for a session started by hand, and for every CLI.
///
/// The two go out over different channels, and that is worth naming rather than
/// hiding: the turn notification is Web Push to a subscribed browser, while this
/// one is Bark to the phone [`droppen_notify::notify`] was configured with.
async fn failed(state: &ScheduleState, claim: &Claim, reason: String) -> Option<ScheduleRun> {
    tracing::error!(schedule = %claim.name, reason, "a schedule could not start a session");
    let run = record(state, claim, ScheduleRunStatus::Failed, None, Some(reason.clone())).await;
    alert(&state.paths, &claim.name, &reason).await;
    run
}

/// Write a run, and what it means for its schedule, in one transaction.
async fn record(
    state: &ScheduleState,
    claim: &Claim,
    status: ScheduleRunStatus,
    session_ref: Option<String>,
    error: Option<String>,
) -> Option<ScheduleRun> {
    let run = Run::new(NewRun {
        id: claim.run_id.clone(),
        schedule_id: &claim.schedule_id,
        scheduled_ms: claim.scheduled_ms,
        fired_ms: claim.fired_ms,
        trigger: claim.trigger,
        status,
        session_ref,
        error,
    });
    let db = store::db(&state.paths);
    let now = SystemTime::now();
    let outcome = db.schedules(|s| {
        let Some(row) = s.get(&claim.schedule_id)? else { return Ok(false) };
        // The run first, so the older binary's row written with the schedule
        // below shows it.
        store::put_run(s, &run)?;
        let mut stored = Stored::from_row(row);
        if stored.is_known() {
            if claim.trigger != ScheduleRunTrigger::Manual {
                settle(&mut stored, status, now);
            }
            store::put(s, &mut stored)?;
        }
        Ok(true)
    });
    match outcome {
        Ok(true) => run.to_wire(),
        Ok(false) => {
            tracing::debug!(schedule = %claim.schedule_id, "the schedule was deleted while its run was starting");
            None
        }
        Err(error) => {
            tracing::error!(schedule = %claim.schedule_id, %error, "cannot record a schedule's run");
            None
        }
    }
}

/// What a timer's run means for a schedule's count: one more session started.
/// A one-shot was done when it was taken; a recurring one is done when the
/// count reaches `maxRuns`, and has a next time again when [`advance`] held it
/// back for a run that started nothing.
fn settle(stored: &mut Stored, status: ScheduleRunStatus, now: SystemTime) {
    let Some(trigger) = stored.trigger() else { return };
    let body = stored.body_mut();
    if status == ScheduleRunStatus::Started {
        body.run_count = body.run_count.saturating_add(1);
    }
    if matches!(trigger, ScheduleTrigger::At(_)) {
        return;
    }
    let done = body.max_runs.is_some_and(|max| body.run_count >= max);
    if done {
        stored.set_status(ScheduleStatus::Completed, ms(now));
    } else if stored.status() == Some(ScheduleStatus::Active) && stored.row.next_run_ms.is_none() {
        super::reschedule(stored, now);
    }
}

/// Run a schedule now, whatever its state: a person asked. Its next time and
/// its run count stay as they are.
pub(crate) async fn run_now(state: &ScheduleState, stored: &Stored) -> Option<ScheduleRun> {
    let now = SystemTime::now();
    let claim = Claim::of(stored, ScheduleRunTrigger::Manual, now, now)?;
    fire(state, claim).await
}

/// Mark the runs whose session went away before its first turn ended.
fn sweep_exited(state: &ScheduleState, db: &Db, now: SystemTime) {
    let since = ms(now.checked_sub(OPEN_RUNS_FOR).unwrap_or(SystemTime::UNIX_EPOCH));
    let open = match db.schedules_read(|s| s.open_runs_since(since)) {
        Ok(open) => open,
        Err(error) => {
            tracing::debug!(%error, "cannot read the open schedule runs");
            return;
        }
    };
    for row in open {
        let Some((source, id)) = row.session_ref.as_deref().and_then(|session| session.split_once('/')) else {
            continue;
        };
        let Some(source) = Source::parse(source) else { continue };
        let started_long_enough_ago = ms(now).saturating_sub(row.fired_ms) >= i64::try_from(EXITED_AFTER.as_millis()).unwrap_or(i64::MAX);
        let providers = &state.drive.providers;
        if started_long_enough_ago && !providers.is_running(source, id) && !providers.has_resident(source, id) {
            let session = row.session_ref.clone().unwrap_or_default();
            if let Err(error) = store::finish_first_turn(db, &session, super::model::ScheduleRunOutcome::Exited, None, ms(now)) {
                tracing::debug!(%error, "cannot mark a schedule run's session as gone");
            }
        }
    }
}

/// Nudge the phone about something the scheduler could not do.
///
/// Gated on [`droppen_notify::notify::store::StoredNotify::is_live`], so a user who has
/// not configured Bark — or has silenced it — is never the reason a failure
/// turns into an HTTP request; and on the one budget every scheduler alert
/// shares ([`ALERT_BURST`]).
pub(crate) async fn alert(paths: &Paths, subject: &str, reason: &str) {
    let stored = notify::store::read(paths).await;
    if !stored.is_live() {
        return;
    }
    if !take_alert_slot(Instant::now()) {
        tracing::warn!(subject, "a scheduler alert is due, but the alert budget for this window is spent");
        return;
    }
    let nudge = Nudge {
        title: "scheduled task did not run".to_string(),
        body: reason.to_string(),
        subtitle: Some(subject.to_string()),
        group: Some("Droppen · schedule".to_string()),
        // The settings page is where the schedule can be fixed, and the only
        // place this failure is visible; a link to a session would be a link to
        // something that was never created.
        url: (!stored.base_url.is_empty()).then(|| format!("{}/settings", stored.base_url)),
        // Not `timeSensitive`: a schedule that missed is worth knowing about at
        // the next glance, not worth breaking a Focus mode for.
        level: Level::Active,
    };
    if let Err(error) = notify::bark::send(&stored.endpoint, &nudge).await {
        tracing::warn!(subject, %error, "could not tell the phone about a scheduler problem");
    }
}

#[cfg(test)]
mod tests;
