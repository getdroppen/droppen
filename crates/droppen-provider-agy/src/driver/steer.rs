//! Steering an Antigravity (`agy`) session: a queued message sent into the
//! turn in flight, as a prompt of its own, for agy to read at its next step.
//!
//! agy does not say when it reads one. What there is to go by is its answers:
//! it ends the prompt before the new one within milliseconds, and goes on; one
//! it will not take it answers with an error, and the prompt before stays
//! open. That refusal is all that puts a message back in the queue. After any
//! other answer, after none in [`SIGN_DUE`], and when agy is gone, it may have
//! the message, so the message is the turn's: in the transcript, marked sent,
//! and never sent again.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use droppen_acp::conn::PromptId;
use droppen_acp::protocol::{category, PromptResponse};
use droppen_acp::runtime::build_prompt_blocks;
use droppen_acp::transcript::Record;
use droppen_provider::QueueOutcome;
use droppen_sessions::Source;
use semver::Version;
use tokio::sync::oneshot;

use super::{Driver, Message};

/// The first agy known to take a prompt into the turn it is running. Its
/// capabilities do not say, so its version does.
const FIRST_VERSION: Version = Version::new(1, 6, 7);

/// How long agy has to give a sign of a message sent into its turn.
const SIGN_DUE: Duration = Duration::from_secs(5);

/// Where the answer to a request to steer goes.
type Reply = oneshot::Sender<QueueOutcome>;

/// What a session steers.
#[derive(Default)]
pub(super) struct Steers {
    /// The queued messages to steer, by id, in the order they were asked for.
    asked: VecDeque<(String, Reply)>,
    /// The one agy was sent and has given no sign of ([`super::State::steering`]):
    /// the next waits for that.
    sent: Option<Sent>,
    /// agy gave no sign of one in time: the session steers no more.
    off: bool,
}

/// A message sent into the turn in flight.
struct Sent {
    prompt: PromptId,
    /// Its place in the queue, for one that is refused.
    place: usize,
    /// When agy is to have given a sign of it.
    due: Instant,
    reply: Reply,
}

/// Whether an agy that calls itself `version` takes a prompt into its turn.
pub(super) fn takes_prompts_mid_turn(version: Option<&str>) -> bool {
    version.and_then(|said| Version::parse(said).ok()).is_some_and(|said| said >= FIRST_VERSION)
}

impl Driver {
    /// Steer the queued message `qid`, once those asked for before it are.
    pub(super) fn ask_to_steer(&mut self, qid: String, reply: Reply) {
        if self.was_steered(&qid) {
            let _ = reply.send(QueueOutcome::AlreadySteered);
        } else {
            self.steers.asked.push_back((qid, reply));
        }
    }

    /// Whether `qid` was sent into the turn in flight: agy has it, or has given
    /// no sign of it yet.
    pub(super) fn was_steered(&self, qid: &str) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.steering.iter().chain(&self.turn.steered).any(|message| message.id == qid)
    }

    /// Send agy the next message to steer, unless it was sent one it has given
    /// no sign of.
    pub(super) async fn steer_next(&mut self) {
        while self.steers.sent.is_none() {
            let Some((qid, reply)) = self.steers.asked.pop_front() else {
                return;
            };
            self.send_steer(&qid, reply).await;
        }
    }

    /// Send agy the queued message `qid`, or tell `reply` why it waits still.
    pub(super) async fn send_steer(&mut self, qid: &str, reply: Reply) {
        match self.steer(qid).await {
            Ok((prompt, place)) => {
                let due = Instant::now() + SIGN_DUE;
                self.steers.sent = Some(Sent { prompt, place, due, reply });
            }
            Err(outcome) => {
                let _ = reply.send(outcome);
            }
        }
    }

    /// Send the queued message `qid` into the turn in flight: what it was sent
    /// as and where in the queue it was, or why it waits there still.
    async fn steer(&mut self, qid: &str) -> Result<(PromptId, usize), QueueOutcome> {
        let waiting = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let place = state.queue.iter().position(|m| m.id == qid && !m.is_continuation);
            place.and_then(|place| Some((place, state.queue.get(place)?.clone())))
        };
        let (place, message) = waiting.ok_or_else(|| {
            // Asked for twice, it is steered by the first.
            match self.was_steered(qid) {
                true => QueueOutcome::AlreadySteered,
                false => QueueOutcome::Unknown,
            }
        })?;
        self.fits_the_turn(&message).await?;
        let caps = self.runtime.conn.prompt_capabilities();
        let content = build_prompt_blocks(&self.host.paths, &message.text, &message.images, &message.files, &caps)
            .await
            .map_err(|reason| QueueOutcome::Refused {
                reason: self.host.redact(&reason),
            })?;

        self.host.pending().mark_taken(qid);
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.steering = state.queue.remove(place);
        }
        match self.runtime.conn.prompt(&self.agent_session_id, content).await {
            Ok(prompt) => {
                self.turn.prompted(prompt.clone());
                self.host.poke_feed(Source::Agy, &self.session_id);
                Ok((prompt, place))
            }
            Err(error) => {
                // agy did not get the whole line, so it has no message.
                tracing::warn!(session = %self.session_id, %error, "Antigravity did not take a message sent into its turn");
                self.back_in_queue(place);
                self.end_if_deaf().await;
                Err(QueueOutcome::Unreachable)
            }
        }
    }

    /// End an agy that takes no more input: it can be told nothing, a stop
    /// included. Its end is the turn's (`handle_closed`).
    pub(super) async fn end_if_deaf(&mut self) {
        if !self.runtime.conn.takes_input().await {
            self.runtime.process.kill().await;
        }
    }

    /// Whether `message` can run as part of the turn in flight, or why not. A
    /// turn keeps what it started with, so a message for another account,
    /// model, effort or permission mode waits for a turn of its own, and so
    /// does every message while agy would refuse it.
    async fn fits_the_turn(&self, message: &Message) -> Result<(), QueueOutcome> {
        let refused = |reason: &str| Err(QueueOutcome::Refused { reason: reason.to_owned() });
        let able = !self.steers.off && takes_prompts_mid_turn(self.runtime.conn.agent_version());
        if !able || self.turn.open.is_empty() {
            return refused("Antigravity takes the next message when the turn in flight ends");
        }
        if self.turn.interrupted {
            return refused("the turn in flight is being stopped");
        }
        if !self.pending_permissions.is_empty() {
            return refused("Antigravity takes no message while it waits for a permission answer");
        }

        let mut wanted = message.clone();
        self.resolve_queued_permission(&mut wanted);
        let mut differences = Vec::new();
        if self.desired_account(&wanted).await != self.account_id {
            differences.push("another account");
        }
        if self.desired_turbo(&wanted) != self.turbo {
            differences.push(if self.turbo { "Turbo off" } else { "Turbo on" });
        }
        if self.mcp_due() {
            differences.push("the current MCP servers");
        }
        if !differences.is_empty() {
            return Err(QueueOutcome::NeedsRestart {
                differences: differences.join(" and "),
            });
        }

        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let same_mode = wanted.permission.is_none() || wanted.permission == state.current_permission();
        if same_mode && state.runs_on(category::MODEL, wanted.model.as_deref()) && state.runs_on(category::THOUGHT_LEVEL, wanted.effort.as_deref()) {
            Ok(())
        } else {
            refused("a steered message keeps the running turn's model, effort and permission mode, and this one asks for others")
        }
    }

    /// Put the message agy was sent back where it waited: agy does not have it.
    fn back_in_queue(&mut self, place: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(message) = state.steering.take() {
            self.host.pending().mark_waiting(&message.id);
            let place = place.min(state.queue.len());
            state.queue.insert(place, message);
        }
        drop(state);
        self.host.poke_feed(Source::Agy, &self.session_id);
    }

    /// agy has the message it was sent, or may have: it is part of the turn.
    /// Nothing when it was sent none.
    pub(super) async fn settle_steer(&mut self) {
        let Some(sent) = self.steers.sent.take() else { return };
        let message = self.state.lock().unwrap_or_else(|e| e.into_inner()).steering.clone();
        let Some(message) = message else { return };
        let flushed = self.translator.flush();
        if !flushed.is_empty() {
            self.append_records(&flushed).await;
        }
        let written = self
            .append_records(&[Record::User {
                text: &message.text,
                images: &message.images,
                files: &message.files,
            }
            .stamped()])
            .await;
        self.state.lock().unwrap_or_else(|e| e.into_inner()).steering = None;
        self.host.note_sent(Source::Agy, &self.session_id, &message.id, written);
        self.turn.steered.push(message);
        self.host.poke_feed(Source::Agy, &self.session_id);
        let _ = sent.reply.send(QueueOutcome::Done);
    }

    /// Whether agy was sent a message and has given no sign of it.
    pub(super) fn is_awaiting_steer(&self) -> bool {
        self.steers.sent.is_some()
    }

    /// When to look after a turn agy has gone quiet in ([`Self::on_quiet`]).
    pub(super) fn quiet_due(&mut self) -> Option<Instant> {
        let sign = self.steers.sent.as_ref().map(|sent| sent.due);
        sign.or_else(|| self.stall_due())
    }

    pub(super) async fn on_quiet(&mut self) {
        if self.is_awaiting_steer() {
            self.steer_overdue().await;
        } else {
            self.stalled().await;
        }
    }

    /// The turn is over. What agy was sent is part of it, and what was still to
    /// be steered into it waits: the next turn is not the one it was meant for.
    pub(super) async fn end_steering(&mut self) {
        self.settle_steer().await;
        for (qid, reply) in std::mem::take(&mut self.steers.asked) {
            let waits = self.state.lock().unwrap_or_else(|e| e.into_inner()).queue.iter().any(|m| m.id == qid);
            let _ = reply.send(if waits {
                QueueOutcome::Refused {
                    reason: "the turn in flight ended before Antigravity could be sent this message".to_owned(),
                }
            } else if self.was_steered(&qid) {
                QueueOutcome::AlreadySteered
            } else {
                QueueOutcome::Unknown
            });
        }
    }

    /// The time for a sign of the message agy was sent is up.
    async fn steer_overdue(&mut self) {
        // The sign may be among what agy said and nobody has read yet.
        if let Some(sent) = self.steers.sent.as_mut().filter(|_| !self.runtime.conn.events.is_empty()) {
            sent.due = Instant::now() + Duration::from_millis(100);
            return;
        }
        tracing::warn!(session = %self.session_id, "Antigravity gave no sign of a message sent into its turn; steering no more in this session");
        self.steers.off = true;
        self.settle_steer().await;
    }

    /// agy answered prompt `id`. The answer to the last of the turn's prompts
    /// ends the turn; any before it says what became of the one after.
    pub(super) async fn prompt_answered(&mut self, id: &PromptId, result: Result<PromptResponse, String>) {
        let Some(at) = self.turn.open.iter().position(|open| open == id) else {
            return;
        };
        self.turn.open.remove(at);
        if self.turn.open.is_empty() {
            let result = match self.turn.stall.failure() {
                Some(why) => Err(why.to_owned()),
                None => result,
            };
            self.handle_turn_end(result).await;
            return;
        }
        // An error is a refusal from the newest prompt. From any before it, the
        // turn goes on with the next.
        let newest = at == self.turn.open.len();
        self.turn.stall.answered(result.is_ok() || !newest);
        match result {
            // The prompts still open are answered the same.
            Ok(answer) if answer.stop_reason.as_str() == "cancelled" => {}
            Ok(_) => self.settle_steer().await,
            Err(reason) => {
                let reason = self.host.redact(&reason);
                match self.steers.sent.take_if(|sent| sent.prompt == *id) {
                    Some(sent) => {
                        self.back_in_queue(sent.place);
                        let _ = sent.reply.send(QueueOutcome::Refused { reason });
                    }
                    // The turn goes on with the prompts after it, so agy has them.
                    None => {
                        self.append_records(&[Record::Error { message: &reason }.stamped()]).await;
                        self.settle_steer().await;
                        self.host.poke_feed(Source::Agy, &self.session_id);
                    }
                }
            }
        }
    }
}
