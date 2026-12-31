//! The turn in flight of an Antigravity (`agy`) session: the message that
//! opened it, what was steered into it, and the prompts agy has still to
//! answer.

use std::time::{Duration, Instant};

use droppen_acp::conn::PromptId;

use super::soft_limit::LastWords;
use super::stall::Stall;
use super::Message;

/// Per-turn in-flight message, monotonic turn id, cancel-escalation clock,
/// and what the turn said last (kept past its end, until the next starts).
///
/// A message steered into the turn is a prompt of its own. agy answers the
/// prompt before it as soon as it has it, and goes on: the turn is over with
/// the answer to the last of its prompts, not to the first.
#[derive(Default)]
pub(super) struct TurnState {
    pub(super) in_flight: Option<Message>,
    /// Its prompts agy has not answered, in the order they were sent.
    pub(super) open: Vec<PromptId>,
    /// What was steered into it, in that order.
    pub(super) steered: Vec<Message>,
    pub(super) turn_id: u64,
    pub(super) interrupted: bool,
    interrupt_since: Option<Instant>,
    pub(super) said: LastWords,
    pub(super) stall: Stall,
}

/// A turn that is over.
pub(super) struct Finished {
    /// The message that opened it.
    pub(super) message: Message,
    /// What was steered into it, in that order.
    pub(super) steered: Vec<Message>,
    /// It was asked to stop: by somebody, not for standing still.
    pub(super) interrupted: bool,
}

impl TurnState {
    /// Start a turn on `msg`; `prompt` is what it was sent as, when it was.
    pub(super) fn start(&mut self, msg: Message, turn_id: u64, prompt: Option<PromptId>) {
        self.in_flight = Some(msg);
        self.open = prompt.into_iter().collect();
        self.steered.clear();
        self.turn_id = turn_id;
        self.clear_interrupt();
        self.said.clear();
        self.stall = Stall::default();
    }

    /// agy was sent `prompt` while the turn ran.
    pub(super) fn prompted(&mut self, prompt: PromptId) {
        self.open.push(prompt);
        if self.stall.prompted() {
            // The error is not the last thing the turn says.
            self.said.clear();
        }
    }

    pub(super) fn mark_cancelled(&mut self) {
        self.interrupted = true;
        self.interrupt_since = Some(Instant::now());
    }

    pub(super) fn clear_interrupt(&mut self) {
        self.interrupted = false;
        self.interrupt_since = None;
    }

    pub(super) fn finish(&mut self) -> Option<Finished> {
        let message = self.in_flight.take()?;
        let interrupted = self.interrupted && self.stall.failure().is_none();
        self.open.clear();
        self.turn_id = 0;
        self.clear_interrupt();
        Some(Finished {
            message,
            steered: std::mem::take(&mut self.steered),
            interrupted,
        })
    }

    pub(super) fn deadline(&self, step: Duration) -> Option<Instant> {
        self.interrupt_since.map(|at| at + step)
    }
}
