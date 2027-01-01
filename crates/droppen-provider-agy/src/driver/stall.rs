//! A turn agy stopped on an error and does not end.
//!
//! agy says an error of its own in a line it starts with a warning sign
//! ([`ERROR_LINE`]), stops working and answers the prompt. With a steered
//! message still to be read it does not answer: the message's prompt stays
//! open, and nothing more comes until agy is sent another prompt or a cancel.
//! So a turn that has gone quiet on such a line is sent one: the message that
//! waits first, or else a word to go on.
//!
//! Silence with no such line is nobody's error, however long it is: agy says
//! nothing while it waits on a command, a timer or a sub-agent, and the wait
//! on a sub-agent shows in no open tool call either.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use droppen_acp::protocol::{ContentBlock, ContentChunk, PromptResponse, SessionUpdate, StopReason, ToolCall, ToolCallStatus, ToolKind};
use droppen_acp::runtime::build_prompt_blocks;
use droppen_acp::transcript::Record;
use droppen_acp::waiting::is_daemon;
use droppen_sessions::Source;
use tokio::sync::oneshot;

use super::Driver;

/// What agy starts an error of its own with, in a message chunk of its own.
const ERROR_LINE: &str = "\n⚠ ";

/// How long a turn is quiet after an error before agy is told to go on. It
/// answers a turn it does end within a millisecond of the error.
const QUIET: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

/// How long agy has to do anything about a prompt sent then: it was recorded
/// to within 15 ms.
const GIVE_UP: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 60 });

/// What agy is told when no message waits.
const GO_ON: &str = "The last step ended in an error. Go on with the task, and answer every message you have not answered yet.";

/// What the conversation says when it is.
const TOLD_TO_GO_ON: &str = "Antigravity stopped on an error; Droppen told it to go on";

/// Why a turn that agy never went on with failed.
const GAVE_UP: &str = "Antigravity stopped on an error and did not go on";

/// Whether the turn in flight stands still on an error.
#[derive(Default)]
pub(super) struct Stall {
    quiet: Quiet,
    /// The timers agy set that have not run out.
    timers: HashSet<String>,
    /// A message that waited was sent for it.
    passed_on: bool,
    /// agy was told to go on.
    told: bool,
    /// The turn is being stopped for it.
    gave_up: bool,
}

/// What agy has done since an error of its own.
#[derive(Default, Clone, Copy)]
enum Quiet {
    /// It had none, or went on after it.
    #[default]
    No,
    /// Nothing since then; none until the driver has looked at the turn, and
    /// while it waits on something.
    AfterError(Option<Instant>),
    /// Nothing about the prompt it was sent then.
    AfterPrompt(Instant),
}

impl Stall {
    /// Take in one update of the turn.
    pub(super) fn note(&mut self, update: &SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(chunk) if is_error(chunk) => self.quiet = Quiet::AfterError(None),
            SessionUpdate::AgentMessageChunk(_) | SessionUpdate::AgentThoughtChunk(_) => self.quiet = Quiet::No,
            SessionUpdate::ToolCall(call) => {
                if is_timer(call) && !call.status.is_some_and(is_terminal) {
                    self.timers.insert(call.tool_call_id.clone());
                }
                self.quiet = Quiet::No;
            }
            SessionUpdate::ToolCallUpdate(update) => {
                if update.status.is_some_and(is_terminal) {
                    self.timers.remove(&update.tool_call_id);
                }
                self.start_over();
            }
            _ => self.start_over(),
        }
    }

    /// Wait the whole of [`QUIET`] again.
    fn start_over(&mut self) {
        if let Quiet::AfterError(since) = &mut self.quiet {
            *since = None;
        }
    }

    /// agy was sent a prompt; whether it stood still.
    pub(super) fn prompted(&mut self) -> bool {
        let still = matches!(self.quiet, Quiet::AfterError(_));
        if still {
            self.quiet = Quiet::AfterPrompt(Instant::now());
        }
        still
    }

    /// agy answered a prompt of the turn, and `took` the one after it: it
    /// works again. One that refuses a prompt stands where it did.
    pub(super) fn answered(&mut self, took: bool) {
        if matches!(self.quiet, Quiet::AfterPrompt(_)) {
            self.quiet = if took { Quiet::No } else { Quiet::AfterError(None) };
        }
    }

    /// When to do something about it. A turn that `waits` on something is let
    /// be, for as long as it does.
    fn due(&mut self, waits: bool, now: Instant) -> Option<Instant> {
        match &mut self.quiet {
            Quiet::No => None,
            Quiet::AfterError(since) if waits || !self.timers.is_empty() => {
                *since = None;
                None
            }
            Quiet::AfterError(since) => Some(*since.get_or_insert(now) + QUIET),
            Quiet::AfterPrompt(since) => Some(*since + GIVE_UP),
        }
    }

    /// Somebody stopped the turn as well: that is how it ends.
    pub(super) fn stopped_by_somebody(&mut self) {
        self.gave_up = false;
    }

    /// Why the turn failed, when it was stopped for standing still.
    pub(super) fn failure(&self) -> Option<&'static str> {
        self.gave_up.then_some(GAVE_UP)
    }
}

fn is_error(chunk: &ContentChunk) -> bool {
    matches!(&chunk.content, ContentBlock::Text { text } if text.starts_with(ERROR_LINE))
}

/// Whether a call is a timer of agy's that the turn waits on: its input says
/// how long it runs, or when it goes off, and not that it is a daemon.
fn is_timer(call: &ToolCall) -> bool {
    let input = call.raw_input.as_ref();
    let timed = input.is_some_and(|input| input.get("DurationSeconds").or(input.get("CronExpression")).is_some());
    call.kind == ToolKind::Other && timed && !is_daemon(input)
}

fn is_terminal(status: ToolCallStatus) -> bool {
    matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed)
}

impl Driver {
    /// When to do something about a turn that stands still. Only one with a
    /// steered message in it can: agy ends any other itself.
    pub(super) fn stall_due(&mut self) -> Option<Instant> {
        if self.turn.steered.is_empty() || self.turn.interrupted {
            return None;
        }
        let commands = self.state.lock().unwrap_or_else(|e| e.into_inner()).commands.hold_turn();
        let waits = commands || self.is_awaiting_steer() || !self.pending_permissions.is_empty();
        self.turn.stall.due(waits, Instant::now())
    }

    /// Get a turn that stands still to go on, or to end.
    pub(super) async fn stalled(&mut self) {
        if !self.runtime.conn.events.is_empty() {
            return; // agy said something nobody has read yet.
        }
        let model = self.state.lock().unwrap_or_else(|e| e.into_inner()).current_model();
        let ended = PromptResponse {
            stop_reason: StopReason::EndTurn,
        };
        if matches!(self.turn.stall.quiet, Quiet::AfterPrompt(_)) {
            self.give_up().await;
        } else if self.quota_refusal(ended.stop_reason.as_str(), model.as_deref()).is_some() {
            // Another prompt would run into the same limit. The turn ends on
            // it, as agy ends one with nothing left to read.
            self.handle_turn_end(Ok(ended)).await;
        } else if let Some(qid) = self.message_to_pass_on() {
            self.turn.stall.passed_on = true;
            // Nobody asked for it, so nobody waits for the answer. When it is
            // not sent, the turn stands as still as before, and is due again.
            let (reply, _) = oneshot::channel();
            self.send_steer(&qid, reply).await;
        } else if std::mem::replace(&mut self.turn.stall.told, true) {
            self.give_up().await;
        } else {
            self.tell_to_go_on().await;
        }
    }

    /// The message that waits first, unless one was sent for this turn before.
    fn message_to_pass_on(&self) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let first = state.queue.front().filter(|m| !m.is_continuation && !self.turn.stall.passed_on)?;
        Some(first.id.clone())
    }

    async fn tell_to_go_on(&mut self) {
        tracing::warn!(session = %self.session_id, "Antigravity stopped on an error with a message unread; telling it to go on");
        let caps = self.runtime.conn.prompt_capabilities();
        let sent = match build_prompt_blocks(&self.host.paths, GO_ON, &[], &[], &caps).await {
            Ok(content) => self.runtime.conn.prompt(&self.agent_session_id, content).await.map_err(|e| e.to_string()),
            Err(reason) => Err(reason),
        };
        match sent {
            Ok(prompt) => {
                self.turn.prompted(prompt);
                let mut records = self.translator.flush();
                records.push(Record::Notice { message: TOLD_TO_GO_ON }.stamped());
                self.append_records(&records).await;
                self.host.poke_feed(Source::Agy, &self.session_id);
            }
            Err(error) => {
                tracing::warn!(session = %self.session_id, %error, "Antigravity did not take the prompt to go on");
                self.end_if_deaf().await;
            }
        }
    }

    /// Stop the turn. It failed: nobody asked for it to be stopped.
    async fn give_up(&mut self) {
        tracing::warn!(session = %self.session_id, "Antigravity stopped on an error and did not go on; stopping the turn");
        self.turn.stall.gave_up = true;
        self.cancel_turn().await;
    }
}

#[cfg(test)]
mod tests;
