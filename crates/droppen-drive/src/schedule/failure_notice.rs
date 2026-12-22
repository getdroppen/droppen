//! Telling a session that a schedule's runs fail.
//!
//! `notifyOnFailure` names it: the session that set the schedule up, say,
//! which would otherwise have to look at its runs to find out.
//!
//! # When
//!
//! Something is wrong with a run that could not start its session or send its
//! message, and with one whose session reports to one that is archived. The
//! session is told when that begins and when the reason becomes another, not
//! at every run; and again after a run that worked. What it was told last is
//! kept with the schedule ([`Parties::told_failure`]).
//!
//! A run by hand tells nobody: whoever asked for it has its answer. One that
//! works ends the trouble all the same. A run that was skipped says nothing
//! either way.
//!
//! # When it cannot be told
//!
//! The notice goes the way a schedule's messages go ([`deliver`]), and within
//! the same limits. One that is not delivered is written down in the run's
//! `warning` and nowhere else: telling yet another session of that has no end.
//! The next run that fails tries again.
//!
//! The phone has its own alert ([`super::runner::alert`]), which goes out
//! whether or not there is a session to tell.
//!
//! [`deliver`]: crate::agents::routes::deliver

use droppen_base::text::clip;
use droppen_http::error::ApiError;
use droppen_instance::db::StoreResult;

use super::launch::{refusal_text, run_ref};
use super::message;
use super::model::{Body, Parties, ScheduleRun, ScheduleRunStatus, ScheduleRunTrigger};
use super::runner::Claim;
use super::store::{self, Run, Stored};
use super::ScheduleState;
use crate::agents::routes::deliver::{self, Delivery, Sender};
use crate::agents::routes::SendDeliveryMode;

/// How much of a reason is kept to tell the next one from it, in characters.
const MAX_GIST: usize = 300;
/// How many digits make a word one that differs from run to run: a pid, a
/// time, an id. An HTTP status or an exit code has fewer.
const DIGITS_OF_A_NUMBER: usize = 4;

/// What is wrong with the runs of a schedule, going by `run`: nothing
/// (`Some(None)`), this (`Some(Some(reason))`), or it does not say.
fn trouble(run: &ScheduleRun) -> Option<Option<&str>> {
    match run.status {
        ScheduleRunStatus::Failed => Some(Some(run.error.0.as_deref().unwrap_or("it does not say why"))),
        ScheduleRunStatus::Started | ScheduleRunStatus::Delivered | ScheduleRunStatus::Queued => Some(run.warning.0.as_deref()),
        ScheduleRunStatus::SkippedBusy | ScheduleRunStatus::SkippedMissed => None,
    }
}

/// `reason` with `#` for each word that differs from run to run, so that the
/// same failure reads the same the next time.
fn gist(reason: &str) -> String {
    let in_word = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':');
    let mut out = String::new();
    let mut rest = reason;
    while let Some(first) = rest.chars().next() {
        let end = rest.find(|c| in_word(c) != in_word(first)).unwrap_or(rest.len());
        let (part, after) = rest.split_at(end);
        match part.chars().filter(char::is_ascii_digit).count() >= DIGITS_OF_A_NUMBER {
            true => out.push('#'),
            false => out.push_str(part),
        }
        rest = after;
    }
    clip(&out, MAX_GIST)
}

/// What a session is to be told, as [`note`] noted it with the schedule.
struct News {
    /// The session.
    session: String,
    /// What is wrong, as [`gist`] has it.
    gist: String,
}

impl News {
    /// Whether `body` says this still: since it was noted, no other session was
    /// named and nothing else is what was told last.
    fn stands_in(&self, body: &Body) -> bool {
        let Parties {
            notify_on_failure,
            told_failure,
            ..
        } = &body.parties;
        notify_on_failure.as_ref() == Some(&self.session) && told_failure.as_ref() == Some(&self.gist)
    }
}

/// Note on `stored` what `run` says is wrong with its runs, if that is news.
/// `None` when it is not, and otherwise what to tell, if something is wrong
/// now.
fn note(stored: &mut Stored, run: &ScheduleRun) -> Option<Option<News>> {
    let wrong = trouble(run)?.map(gist);
    if wrong.is_some() && run.trigger == ScheduleRunTrigger::Manual {
        return None;
    }
    let body = stored.body_mut();
    let session = body.parties.notify_on_failure.clone()?;
    if body.parties.told_failure == wrong {
        return None;
    }
    let news = wrong.clone().map(|gist| News { session, gist });
    body.set_told_failure(wrong);
    Some(news)
}

/// After `claim` made `run`: tell the session its schedule names what is wrong,
/// if that is news. The run back, as it is on record then.
pub(super) async fn after(state: &ScheduleState, claim: &Claim, run: ScheduleRun) -> ScheduleRun {
    // Noted before it is told: a run that fails while the session's agent is
    // still starting does not tell it a second time.
    let noted = store::update(&store::db(&state.paths), &claim.schedule_id, |stored| {
        Ok::<_, store::Refused>(note(stored, &run))
    });
    let news = match noted {
        Ok(Ok(Some(Some(news)))) => news,
        Ok(_) => return run,
        Err(error) => {
            tracing::warn!(schedule = %claim.name, %error, "cannot note that a schedule's runs fail");
            return run;
        }
    };
    let session = &news.session;
    let Err(refusal) = tell(state, claim, session, &run).await else {
        tracing::info!(schedule = %claim.name, %session, "told a session that a schedule's run failed");
        return run;
    };
    let why = format!("{session} was to be told of this and was not: {}", refusal_text(&refusal));
    tracing::warn!(schedule = %claim.name, why, "a schedule's failure notice was not delivered");
    match not_told(state, &run, &news, &why) {
        Ok(changed) => changed.unwrap_or(run),
        Err(error) => {
            tracing::warn!(schedule = %claim.name, %error, "cannot note that a failure notice was not delivered");
            run
        }
    }
}

/// Send `session` the notice that `run` failed, or what is wrong with it.
async fn tell(state: &ScheduleState, claim: &Claim, session: &str, run: &ScheduleRun) -> Result<(), ApiError> {
    let delivery = Delivery {
        from: Sender::ScheduleFailure {
            run: run_ref(claim),
            started: run.status.is_done(),
        },
        target: message::find(state, session).await?,
        message: trouble(run).flatten().unwrap_or_default().to_string(),
        mode: SendDeliveryMode::Queue,
        queue_position: None,
        reason: None,
    };
    deliver::deliver(state.drive.clone(), state.global.clone(), delivery).await.map(|_| ())
}

/// Write down that nobody was told `news` of `run`, because of `why`: on the
/// run, for whoever reads it, and on its schedule, for the next one that fails.
/// The schedule may say something else by now, that a later run was told of:
/// that stays.
fn not_told(state: &ScheduleState, run: &ScheduleRun, news: &News, why: &str) -> StoreResult<Option<ScheduleRun>> {
    store::db(&state.paths).schedules(|s| {
        if let Some(mut stored) = s.get(&run.schedule_id)?.map(Stored::from_row).filter(Stored::is_known) {
            if news.stands_in(stored.body_mut()) {
                stored.body_mut().set_told_failure(None);
                store::put(s, &mut stored)?;
            }
        }
        let Some(mut run) = s.run(&run.run_id)?.map(Run::from_row) else {
            return Ok(None);
        };
        let warning = match run.body().warning.as_deref() {
            Some(warning) => format!("{warning}; {why}"),
            None => why.to_string(),
        };
        run.set_warning(Some(warning));
        store::put_run(s, &run)?;
        Ok(run.to_wire())
    })
}

#[cfg(test)]
mod tests;
