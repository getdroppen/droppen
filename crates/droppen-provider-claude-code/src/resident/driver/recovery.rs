//! Crash-recovery ladder, steered-message requeueing, and exit-reason reporting for [`Driver`].

use super::super::*;

impl Driver {
    /// The process died. Bring it back, or say why it is not coming back.
    ///
    /// `true` means a replacement is behind the link and the driver's loop
    /// should carry on; `false` means the session is over and [`Driver::finish`]
    /// takes it from here.
    ///
    /// Only *unexpected* deaths are recovered, and everything else in this file
    /// exists to make that distinction cheap:
    ///
    /// * an **idle** resident that went away has lost nothing — that is the
    ///   whole difference between a process ending and a turn ending — so it is
    ///   cleaned up in silence and the next message starts a fresh one;
    /// * a resident this server **stopped on purpose** — the interrupt ladder's
    ///   last rung, the idle shutdown — is not a crash, and restarting it would
    ///   undo the thing that was asked for;
    /// * a **settings respawn** that could not start its replacement has already
    ///   said so in `fatal`, and trying the same spawn again would only fail
    ///   again.
    pub(in super::super) async fn recover(&mut self) -> bool {
        // A question is a promise from *this* process: the turn it blocks is
        // the only place an answer could go, and `--resume` closes the call as
        // interrupted and never asks it again. So it expires the moment the
        // process does, whatever happens next — and stays answerable, as an
        // ordinary message to whatever comes back.
        self.close_questions(QuestionState::Expired, "the process that asked it is gone");
        // Its draft goes with it: a process that is gone is not thinking.
        self.draft.end();
        // Before anything decides whether there is work left: a message steered
        // into the process that just died went into a pipe nothing will ever
        // read, so it is undelivered again — and it has to be back in the queue
        // *now*, both because the emptiness test below is the test for "is
        // there anything to recover for", and because everything downstream
        // (the relink's journal entry, the failure report if the breaker trips)
        // reads the queue and not this.
        self.requeue_delivered();
        let in_flight = self.turn.as_ref().is_some_and(|turn| turn.ladder.is_none());
        // `recovering` keeps an episode alive between rungs: a replacement that
        // dies *before saying it is listening* has no turn and usually no queue,
        // and without the flag it would read as an idle death — ending the
        // episode one rung in, with the fork never tried.
        if self.retiring || self.fatal.is_some() || (!in_flight && self.queue.is_empty() && !self.recovering) {
            return false;
        }
        let Some(recipe) = self.recipe.clone().or_else(|| self.queue.front().and_then(|next| next.recipe.clone())) else {
            // A resident inherited through an attach, with nothing queued behind
            // it: the journal knows what settings it ran under but not the
            // environment it ran with, and inventing one would start claude with
            // no credentials against somebody's repository.
            tracing::warn!(session = %self.id, "cannot recover a re-attached resident: nothing has described how to start one");
            self.fatal = Some("claude died and this server does not know how to start it again".to_string());
            return false;
        };

        // The breaker counts deaths, not attempts, and over a window rather than
        // in a row: a session that dies four times in five minutes is not going
        // to be fixed by a fifth restart, and one that dies once an hour is a
        // session that has been running for hours.
        let now = Instant::now();
        self.deaths.retain(|at| now.duration_since(*at) < RECOVERY_WINDOW);
        self.deaths.push_back(now);
        if self.deaths.len() >= RECOVERY_STRIKES {
            tracing::error!(session = %self.id, deaths = self.deaths.len(), "a resident claude is in a crash loop; giving up");
            self.fatal = Some(format!(
                "claude died {} times in {} minutes and could not be recovered (tried --resume, then --resume --fork-session)",
                self.deaths.len(),
                RECOVERY_WINDOW.as_secs() / 60,
            ));
            return false;
        }
        let selector = match self.rung {
            0 => Selector::Resume,
            1 => Selector::Fork,
            _ => {
                tracing::error!(session = %self.id, "a resident claude could not be resumed or forked; giving up");
                self.fatal = Some("claude died and neither --resume nor --resume --fork-session could bring the session back".to_string());
                return false;
            }
        };
        // The rung only advances for a process that died *before* saying it was
        // listening, because that is what makes the resume itself the suspect. A
        // process that reached `init` and then fell over has a healthy resume
        // path and a different problem, and forking its session would answer the
        // wrong question — see [`Driver::on_init`], which resets this.
        if !self.ready {
            self.rung = self.rung.saturating_add(1);
        }
        let ladder = &self.runs.recovery_backoff;
        let backoff = ladder[(self.deaths.len() - 1).min(ladder.len() - 1)];
        tracing::warn!(
            session = %self.id,
            ?selector,
            ?backoff,
            deaths = self.deaths.len(),
            "a resident claude died unexpectedly; recovering"
        );
        // The death's own reason, which is what makes a recording of a crash
        // loop readable: three `recover` lines all saying "exited with code 91"
        // is a different bug from three saying different things.
        #[cfg(any(test, feature = "test-support"))]
        self.runs.note_recover_entered();
        tokio::time::sleep(backoff).await;

        // The turn that was in flight is failed either way. Its work is in the
        // transcript up to the point claude stopped, and re-sending the prompt
        // into the resumed session would run the half of it that already
        // happened a second time — writing the same files, sending the same
        // mail. The queue is different: those messages were never delivered at
        // all, and now there is a session to deliver them to.
        if let Some(turn) = self.turn.take() {
            let reason = self.death_reason();
            self.close_turn(
                &turn,
                InjectionRunState::Failed,
                Some(format!("{reason}\nthe session was recovered; this turn was not")),
            );
        }
        if let Err(error) = self.relink(&recipe, selector).await {
            tracing::error!(session = %self.id, %error, ?selector, "cannot start a replacement for a resident that died");
            self.fatal = Some(format!("claude died and could not be restarted: {error}"));
            return false;
        }
        self.recovering = true;
        self.publish();
        // The replacement says nothing until it reads something (see `pump`),
        // so the queue this recovery exists to deliver is pumped at it now
        // rather than waited on.
        self.pump().await;
        true
    }

    /// Put steered messages back in the queue, for a process that cannot run them.
    ///
    /// The one thing that undoes a steer, and the only safe one: the write went
    /// into a pipe whose reader is gone, so the message provably never reached
    /// claude and re-delivering it runs it for the first time. Back at the
    /// *head*, in order, because that is where they were — ahead of everything
    /// still queued.
    ///
    /// Note what this is not: a message whose turn had already opened is not
    /// here to be requeued. It left `delivered_ahead` when its turn started,
    /// and a turn that died is failed rather than retried — see
    /// [`Driver::recover`].
    pub(in super::super) fn requeue_delivered(&mut self) {
        if self.delivered_ahead.is_empty() {
            return;
        }
        tracing::warn!(
            session = %self.id,
            steered = self.delivered_ahead.len(),
            "messages steered into a process that died were never read; they go back to the queue"
        );
        while let Some(pending) = self.delivered_ahead.pop_back() {
            self.queue.push_front(pending);
        }
        self.publish();
    }

    /// What the tombstone and the stderr tail say about the exit just seen.
    pub(in super::super) fn death_reason(&self) -> String {
        let reason = match self.sidecars.read_tombstone() {
            Some(shim::Exit { signal: Some(signal), .. }) => format!("claude was {}", droppen_provider::signal_name(signal).to_lowercase()),
            Some(shim::Exit { status: Some(code), .. }) => format!("claude exited with code {code}"),
            _ => "claude exited for an unknown reason".to_string(),
        };
        let tail = self
            .sidecars
            .read_stderr()
            .map(|stderr| self.runs.host.redact(&last_lines(&stderr, STDERR_TAIL_LINES)))
            .unwrap_or_default();
        if tail.is_empty() {
            reason
        } else {
            format!("{reason}\n{tail}")
        }
    }
}
