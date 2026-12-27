//! Quota readings, rate-limit recording, and turn-result handling for [`Driver`].
//!
//! Records limit observations and quota windows under the resident's login, and
//! handles each turn's `result` event in [`Driver::on_result`] to finish the
//! turn and decide what follows.

use super::*;

impl Driver {
    // ------------------------------------------------------------ limits

    /// Who this resident bills, as the limit log names it, and what it runs.
    ///
    /// The live fingerprint when there is one — the account and the model the
    /// process was *started* with, which are the ones a limit is about. A
    /// resident inherited through an attach and not yet described has none, so
    /// the session's binding stands in for the account and the model is
    /// unknown rather than guessed.
    ///
    /// `None` when the limit is about no login the log names: a session with no
    /// account in this instance's own root runs on the root's own login, and
    /// filing it under the local login would sign the user's `~/.claude` out
    /// for somebody else's failure (see [`rest::claude_limit_account`]).
    pub(super) async fn limit_subject(&self) -> Option<(String, Option<String>)> {
        let (account, model) = match &self.live {
            Some(live) => (live.account.clone(), live.resolved.clone().or_else(|| live.model.clone())),
            None => (
                self.runs.host.accounts.session_account_id_for(&self.id, AccountProvider::Claude).await,
                None,
            ),
        };
        // Which root it runs in matters only when there is no account; read the
        // way `usage_login` reads it, so a reading and a limit agree on whose.
        let root = match (&account, &self.recipe) {
            (Some(_), _) => None,
            (None, Some(recipe)) => Some(recipe_root(&recipe.env)),
            (None, None) => crate::sessions::claude::find_claude_session(&self.runs.host.paths, &self.id)
                .await
                .map(|found| found.root),
        };
        let subject = rest::claude_limit_account(account.as_deref(), root);
        if subject.is_none() {
            tracing::info!(session = %self.id, "a limit on this instance's own root login with no account bound; not filed under the local login");
        }
        subject.map(|account_id| (account_id, model))
    }

    /// Record a `result` that says an account limit was hit, and say which.
    ///
    /// An error result is read in full; one the CLI labelled a success only
    /// when its text is the CLI's own limit sentence (see
    /// [`limits::is_definitive`]), because a successful turn's text is the
    /// model's answer and an answer may well be *about* rate limits.
    ///
    /// A weekly result borrows its reset time from a `rate_limit_event` of
    /// unknown scope seen just before it, when its own words give none — the
    /// event knew when, the result knows whose. See [`limits::with_hint`].
    ///
    /// The verdict comes back for [`Driver::rotate_after_limit`]; `None` when
    /// the result was not a limit.
    pub(super) async fn note_result_limit(&mut self, is_error: bool, detail: Option<&str>, api_status: Option<u16>) -> Option<Verdict> {
        // Taken whatever this result turns out to be: a hint explains the one
        // result after it, and no later one.
        let hint = self.limit_hint.take(Instant::now());
        let text = detail.unwrap_or_default();
        if !is_error && !limits::is_definitive(text) {
            return None;
        }
        limits::classify(text, api_status)?;
        let verdict = limits::read_text(text, api_status)?;
        let verdict = limits::with_hint(verdict, hint.as_ref());
        // The verdict still goes back to the rotation; only the filing needs a
        // login to file it under.
        let Some((account_id, model)) = self.limit_subject().await else {
            return Some(verdict);
        };
        let raw = match api_status {
            Some(status) => format!("{text}\n[api_error_status {status}]"),
            None => text.to_string(),
        };
        self.runs.host.record_limit(Observation {
            account_id,
            session_id: Some(self.id.clone()),
            source: "claude:result",
            model,
            verdict: verdict.clone(),
            raw,
            reason: String::new(),
            may_rest: true,
        });
        Some(verdict)
    }

    /// File a `rate_limit_event`'s windows under the login this process runs on.
    ///
    /// Every event carries them, `allowed` as much as `rejected`, and they are
    /// the reading the quota panel now lives on: made by the credential actually
    /// being billed, at no cost, and with no second login to keep alive. See
    /// [`droppen_accounts::quota::readings`].
    pub(super) async fn note_usage(&self, info: &Value) {
        let windows = info.windows_from_rate_limit_info();
        if windows.is_empty() {
            return;
        }
        let Some(login) = self.usage_login().await else {
            tracing::debug!(session = %self.id, "a quota reading from a session on the managed root's own login; not filed");
            return;
        };
        let mut account_kind = None;
        if let droppen_accounts::quota::UsageLogin::Account(id) = &login {
            // Only for an account that still exists: a reading must not
            // recreate the directory of one deleted under a running session.
            let Some(account) = self.runs.host.accounts.get(id).await else {
                return;
            };
            account_kind = Some(account.kind);
        }
        // A reading with room in every window may be the account a held
        // session is waiting for.
        let headroom = windows.iter().all(|window| window.used_percent < rotation::EXHAUSTED_PERCENT);
        match account_kind {
            Some(kind) => self.runs.host.quota.ingest_session_for_kind(login, kind, windows),
            None => self.runs.host.quota.ingest_session(login, windows),
        }
        if headroom {
            self.runs.recheck_holds_after_reading();
        }
    }

    /// Which login this process bills, as the quota readings name it.
    ///
    /// The account the process was started with, or the session's binding when
    /// nothing was written down (see [`Driver::limit_subject`]). With no account,
    /// the root decides: the user's own `~/.claude` is the local login, while
    /// this instance's managed root runs on whatever login that root holds and
    /// is nobody's to file under. The root is read off the recipe's environment
    /// when this server started the process, and off where the transcript lives
    /// when it inherited one.
    pub(super) async fn usage_login(&self) -> Option<droppen_accounts::quota::UsageLogin> {
        let account = match &self.live {
            Some(live) => live.account.clone(),
            None => self.runs.host.accounts.session_account_id_for(&self.id, AccountProvider::Claude).await,
        };
        let root = match (&account, &self.recipe) {
            (Some(_), _) => None,
            (None, Some(recipe)) => Some(recipe_root(&recipe.env)),
            (None, None) => crate::sessions::claude::find_claude_session(&self.runs.host.paths, &self.id)
                .await
                .map(|found| found.root),
        };
        crate::quota::session_login(account.as_deref(), root)
    }

    /// Record a refused `rate_limit_event`. Recording only.
    ///
    /// A weekly window whose name does not say which models it covers is
    /// logged under scope `unknown` and rests nothing: it is held as a hint for
    /// the `result` that follows, which does say (see [`limits::WindowHint`]).
    pub(super) async fn note_rate_limit(&mut self, info: &Value) {
        let Some(reading) = limits::read_rate_limit_event(info) else { return };
        let window = info.get("rateLimitType").and_then(Value::as_str).unwrap_or("unknown");
        let status = info.get("status").and_then(Value::as_str).unwrap_or("unknown");
        let may_rest = reading.hint.is_none();
        if let Some(hint) = reading.hint {
            self.limit_hint.hold(hint, Instant::now());
        }
        let Some((account_id, model)) = self.limit_subject().await else { return };
        self.runs.host.record_limit(Observation {
            account_id,
            session_id: Some(self.id.clone()),
            source: "claude:rate_limit_event",
            model,
            verdict: reading.verdict,
            // The whole payload, `unifiedWindows` and all: every window's
            // utilization at the moment of refusal is worth more later than
            // the one line that names this one.
            raw: info.to_string(),
            reason: format!("rate_limit_event: {window} window {status}"),
            may_rest,
        });
    }

    /// Record a death whose stderr says the credential was refused.
    ///
    /// Only `auth`: a process that dies of anything else is the recovery
    /// ladder's business and says nothing about the account. Nothing changes
    /// about that ladder either — it still resumes with the same credential.
    pub(super) async fn note_exit_limit(&self) {
        if self.retiring {
            return;
        }
        let reason = self.death_reason();
        if !reason.lines().any(|line| limits::classify(line, None) == Some(LimitClass::Auth)) {
            return;
        }
        let Some((account_id, model)) = self.limit_subject().await else { return };
        self.runs.host.record_limit(Observation {
            account_id,
            session_id: Some(self.id.clone()),
            source: "claude:exit",
            model,
            verdict: Verdict {
                class: LimitClass::Auth,
                scope: limits::SCOPE_ALL.to_string(),
                until_ms: None,
            },
            raw: reason,
            reason: String::new(),
            may_rest: true,
        });
    }

    /// `result`: the turn is over, whatever else the process goes on to do.
    pub(super) async fn on_result(&mut self, result: ResultEvent) {
        let (is_error, detail) = (result.is_error, result.detail.as_deref());
        // Whether or not a turn is in flight here: a `result` is claude saying
        // nothing more is coming, which is what closes the draft — no think is
        // in flight after it. See `drafts`.
        self.draft.end();
        // A question cannot outlive the turn that asked it. One still open here
        // ended without an answer — a stop, most likely, whose cancel this
        // driver did not see — and nobody may answer it into the next turn.
        self.close_questions(QuestionState::Cancelled, "the turn it was asked in ended");
        // Before the turn is taken, and whether or not there is one: a turn
        // claude opened on its own can hit a limit as well as one this server
        // asked for. A turn being stopped from here cannot — its failure is the
        // Stop, not the account.
        let limit = if !self.turn.as_ref().is_some_and(|turn| turn.ladder.is_some()) {
            self.note_result_limit(is_error, result.said(), result.api_status).await
        } else {
            None
        };
        #[cfg(any(test, feature = "test-support"))]
        if let Some((entered, release)) = self.runs.take_turn_end_pause() {
            let _ = entered.send(());
            let _ = release.await;
        }
        let Some(turn) = self.turn.take() else {
            // A result with no turn is a turn that already ended — the ladder
            // killed it, a replay gap swallowed the message that opened it, or
            // a settle judged a steered message absorbed a moment before its
            // own answer arrived. Nothing to close, but it is still proof that
            // claude is between turns, so the queue is pumped: the alternative
            // is a driver holding messages for a process that is sitting idle,
            // which is the one failure mode this whole file exists to refuse.
            tracing::debug!(session = %self.id, "a result arrived with no turn in flight");
            self.pump().await;
            return;
        };
        let (outcome, error) = if turn.ladder.is_some() {
            (InjectionRunState::Failed, Some("interrupted from Droppen".to_string()))
        } else if is_error {
            let message = result.failure(|text| self.runs.host.redact(text));
            (InjectionRunState::Failed, Some(message))
        } else {
            (InjectionRunState::Ok, None)
        };
        let switches = turn.rotation_attempt;
        // Neither refused nor stopped from here, nor failed: the quiet point at
        // which the session may move ahead of a limit, before anything else
        // goes into the process.
        let ended_normally = limit.is_none() && turn.ladder.is_none() && !is_error;
        let slash_model = self.pending_slash_model.take();
        self.close_turn(&turn, outcome, error);
        if ended_normally && result.is_answer() {
            self.note_local_login_works(turn.asked_at_ms).await;
        }
        if ended_normally {
            if let Some(pending) = slash_model {
                if !pending.awaiting_init {
                    if slash_model_confirmed(detail) {
                        let mut changed = false;
                        if let Some(live) = self.live.as_mut() {
                            if live.model.as_deref() != Some(pending.target.as_str()) {
                                if live.resolved.as_deref() != Some(pending.target.as_str()) {
                                    live.resolved = None;
                                }
                                live.model = Some(pending.target.clone());
                                changed = true;
                            }
                        }
                        if changed {
                            self.publish();
                            self.note_fingerprint();
                        }
                        if let Some(picks) = self.runs.host.picks.get() {
                            picks.model_switched(Source::Claude, &self.id, &pending.target);
                        }
                    } else {
                        // Claude CLI returns `subtype: "success", is_error: false`
                        // even when `/model <name>` is rejected ("Model '...' not found"
                        // / "Unable to validate model: …"). Do not mutate `live` or
                        // persist without CLI confirmation; wait only for the next
                        // turn's `system:init` in case a CLI version changed wording.
                        self.pending_slash_model = Some(PendingSlashModel {
                            target: pending.target,
                            awaiting_init: true,
                        });
                    }
                }
            }
            // Backfill missing stored settings for pre-upgrade sessions after
            // each clean turn.
            self.backfill_live_picks();
        }
        // A limit on the session's own turn is where the queue used to be fed,
        // message after message, to the account that had just refused. Now the
        // pump waits for the decision, and the decision may be to move.
        if let Some(verdict) = limit {
            if self.rotate_after_limit(&verdict, switches).await {
                return;
            }
        }
        if ended_normally {
            self.rotate_ahead().await;
        }
        self.pump().await;
    }
}

/// Whether a Claude Code `/model` turn's `result` text confirms the switch.
///
/// Verified against real Claude Code 2.1.312 under `--input-format stream-json`:
/// both accepted switches (`"Set model to `Sonnet 5.5` for this session only"`)
/// and rejections (`"Model '...' not found"`, `"Unable to validate model: …"`,
/// `"Current model: …"`) emit `subtype: "success", is_error: false`. Only a
/// `"Set model to …"` result proves the CLI accepted the switch.
fn slash_model_confirmed(detail: Option<&str>) -> bool {
    let Some(text) = detail.map(str::trim) else {
        return false;
    };
    let stripped = text
        .strip_prefix("<local-command-stdout>")
        .and_then(|rest| rest.strip_suffix("</local-command-stdout>"))
        .map(str::trim)
        .unwrap_or(text);
    stripped.starts_with("Set model to ")
}
