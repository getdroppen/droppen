//! How a run starts its session.
//!
//! A task from the scheduled-task routes starts exactly as those tasks always
//! have ([`task`]): what it leaves unset is left to the CLI, its account is
//! the default rule's, and its prompt goes as written. Any other schedule
//! starts as `start_session` does ([`start()`]): the same checks, the same
//! defaults and the same launch, with `schedule/<id>` as the session's creator
//! and the schedule's envelope around its prompt. A schedule that sends a
//! message starts none; see [`super::message`].

use std::time::{Duration, SystemTime};

use chrono::{DateTime, Local};

use droppen_http::error::ApiError;
use droppen_provider::SendOptions;
use droppen_sessions::attention::seen::key_of;

use super::model::{ScheduleAfterRun, ScheduleRun, ScheduleRunArchive, ScheduleRunStatus, ScheduleRunTrigger, StartSessionAction};
use super::runner::{failed, note_ended_turn, record, Claim};
use super::{store, ScheduleState};
use crate::agents::routes::start;
use crate::agents::AgentsCaller;

/// A task's start, as the scheduled-task routes always made it.
pub(super) async fn task(state: &ScheduleState, claim: &Claim, action: &StartSessionAction) -> Option<ScheduleRun> {
    // Re-checked at the moment of the spawn as well as when the task was
    // saved: a directory that was there in March can be gone in April, and the
    // failure is worth a message rather than an unexplained CLI error.
    let cwd = match droppen_workbench::files::resolve_safe(&state.paths, Some(&action.cwd)) {
        Ok(resolved) if tokio::fs::metadata(&resolved).await.map(|meta| meta.is_dir()).unwrap_or(false) => resolved.to_string_lossy().into_owned(),
        _ => return failed(state, claim, format!("the working directory is gone: {}", action.cwd)).await,
    };
    let options = SendOptions {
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
    let id = match state
        .drive
        .providers
        .start_new_session(action.source, &cwd, &action.prompt, &options)
        .await
    {
        Ok(id) => id,
        Err(error) => return failed(state, claim, error.client_message("could not start the session")).await,
    };
    tracing::info!(schedule = %claim.name, source = %action.source, session = %id, "a schedule started a session");
    // The run first, so a first turn that ends from here on finds it; one
    // that ended sooner found nothing to tell, and is asked after.
    let run = record(
        state,
        claim,
        claim.run(ScheduleRunStatus::Started, Some(key_of(action.source, &id)), None),
    )
    .await;
    if run.is_some() {
        note_ended_turn(state, action.source, &id);
    }
    // The session started with the model, effort and permission it was
    // handed, which are this task's own choices, so they stay this session's
    // own across cold `--resume` restarts (#563).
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

/// What a schedule's start asks for, as `start_session` would be asked,
/// with its title written out for the run it is for.
pub(super) fn ask<'a>(action: &'a StartSessionAction, title: Option<&'a str>) -> start::Ask<'a> {
    start::Ask {
        prompt_field: "prompt",
        source: action.source,
        cwd: &action.cwd,
        prompt: &action.prompt,
        acp_agent: action.acp_agent.0.as_deref(),
        title,
        model: action.model.0.as_deref(),
        effort: action.effort.0.as_deref(),
        permission: action.permission.0.as_deref(),
        // `"local"` is the CLI's own login, as `start_session` reads it.
        account: action.account.0.as_deref().map(Some),
        report_to: action.report_to.0.as_deref(),
    }
}

/// Any other schedule's start: checked again now, since a directory or a
/// login that was there when it was saved can be gone, then launched as
/// `start_session` launches.
pub(super) async fn start(state: &ScheduleState, claim: &Claim, action: &StartSessionAction) -> Option<ScheduleRun> {
    let drive = &state.drive;
    let title = action
        .title
        .0
        .as_deref()
        .map(|title| expand_title(title, store::time_of(claim.scheduled_ms)));
    let checked = match start::validate(drive, ask(action, title.as_deref())).await {
        Ok(checked) => checked,
        Err(refusal) => return failed(state, claim, refusal_text(&refusal)).await,
    };
    // Decided when it was saved: only the length is checked then. A
    // `reportTo` since archived does not stop the run; the run says so, and
    // so does the phone.
    let warning = archived_report_to(state, checked.report_to.as_deref()).await;
    let origin = start::Origin::Schedule(run_ref(claim));
    let receipts = action.status_receipts.0.unwrap_or(true);
    let started = match start::launch(drive.clone(), state.global.clone(), checked, receipts, origin).await {
        Ok(started) => started,
        Err(refusal) => return failed(state, claim, refusal_text(&refusal)).await,
    };
    tracing::info!(schedule = %claim.name, source = %started.source, session = %started.id, "a schedule started a session");
    let mut run = claim.run(ScheduleRunStatus::Started, Some(started.session_ref.clone()), None);
    run.set_warning(warning.clone());
    if action.after_run.0.unwrap_or_default() == ScheduleAfterRun::Archive {
        run.set_archive(Some(ScheduleRunArchive::Pending));
    }
    let recorded = record(state, claim, run).await;
    if recorded.is_some() {
        note_ended_turn(state, started.source, &started.id);
    }
    if let Some(warning) = warning {
        super::runner::alert(&state.paths, "a scheduled session started with a problem", &claim.name, &warning).await;
    }
    recorded
}

/// The run `claim` made, as an envelope names it.
pub(super) fn run_ref(claim: &Claim) -> start::ScheduleRunRef {
    start::ScheduleRunRef {
        schedule_id: claim.schedule_id.clone(),
        name: claim.name.clone(),
        run_id: claim.run_id.clone(),
        trigger: trigger_word(claim.trigger),
        scheduled_for: store::iso_ms(claim.scheduled_ms),
        late_by: Duration::from_millis(u64::try_from(claim.fired_ms.saturating_sub(claim.scheduled_ms)).unwrap_or(0)),
    }
}

/// The word a run's trigger has in its envelope.
fn trigger_word(trigger: ScheduleRunTrigger) -> &'static str {
    match trigger {
        ScheduleRunTrigger::Timer => "timer",
        ScheduleRunTrigger::Manual => "manual",
        ScheduleRunTrigger::CatchUp => "catch_up",
    }
}

/// A title with `{date}` and `{time}` written out as the local date
/// (`YYYY-MM-DD`) and time (`HH:MM`) of `at`, the time the run is for.
pub(crate) fn expand_title(title: &str, at: SystemTime) -> String {
    let at: DateTime<Local> = at.into();
    title
        .replace("{date}", &at.format("%Y-%m-%d").to_string())
        .replace("{time}", &at.format("%H:%M").to_string())
}

/// What a refusal says, as a run's error: its `error`, and the words a
/// refusal with a code carries beside it.
pub(crate) fn refusal_text(refusal: &ApiError) -> String {
    let body = refusal.body();
    let error = body
        .get("error")
        .and_then(|error| error.as_str())
        .unwrap_or("could not start the session");
    let more = ["message", "detail", "hint", "reason"]
        .iter()
        .find_map(|key| body.get(*key).and_then(|value| value.as_str()));
    match more {
        Some(more) => format!("{error}: {more}"),
        None => error.to_string(),
    }
}

/// What a run says when the session it reports to is archived.
async fn archived_report_to(state: &ScheduleState, report_to: Option<&str>) -> Option<String> {
    let to = report_to?;
    let session = AgentsCaller::parse(to)?;
    state
        .drive
        .transcripts
        .is_archived(&state.paths, session.source(), session.id())
        .await
        .then(|| format!("the session it reports to, {to}, is archived; the session was started all the same"))
}

#[cfg(test)]
mod tests;
