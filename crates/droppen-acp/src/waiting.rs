//! The commands a turn is waiting on.
//!
//! An ACP agent can hold its `session/prompt` open while a command it started
//! runs on: Antigravity moves a `run_command` that outlasts its
//! `WaitMsBeforeAsync` to the background and keeps the turn open until the
//! command ends. Over ACP all that shows is an `execute` tool call with no
//! terminal status yet, so the session read as a turn that had gone quiet.
//! [`OpenCommands`] keeps those calls for the turn in flight, and reports the
//! ones still open past their wait as the session's background tasks
//! (`ResidentState::background`, `ResidentState::tasks`).
//!
//! Only `execute` calls count. An agent's `read` and `edit` calls often never
//! get a terminal update, so one left open says nothing about what the turn
//! waits on. Nor do MCP tool calls, though Antigravity reports its
//! `call_mcp_tool` as `execute` too: its input names the server it calls
//! (`ServerName`) and has no `CommandLine`, from the call's first frame. One
//! left open is the turn waiting on a tool's answer, not on a command it
//! started.

use std::time::{Duration, Instant, SystemTime};

use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Optional;
use droppen_sessions::BackgroundTask;
use serde_json::Value;

use crate::protocol::{SessionUpdate, ToolCallStatus, ToolKind};

/// How long a command runs before it counts as waited on when its call does
/// not say: the longest `WaitMsBeforeAsync` Antigravity takes, after which it
/// has moved the command to the background.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(10);

/// The `task_type` a waited-on command is reported as: Claude Code's name for
/// a background shell command.
const TASK_TYPE: &str = "local_bash";

/// How many open calls are kept. A turn with more open at once is an agent
/// gone wrong: the calls past it are not kept, until kept ones end.
const MOST_KEPT: usize = 256;

/// How many reported calls [`OpenCommands::tasks`] lists, as Claude Code's
/// driver caps its own (`TASKS_ON_THE_WIRE`): [`OpenCommands::count`] still
/// counts them all.
const TASKS_ON_THE_WIRE: usize = 100;

/// The `execute` calls of the turn in flight that have not ended, oldest first.
///
/// The driver feeds it the turn's updates ([`OpenCommands::note`]), shows the
/// calls whose wait ran out ([`OpenCommands::show_due`]) when
/// [`OpenCommands::due`] comes, and clears it ([`OpenCommands::clear`]) when
/// the turn ends, fails, is cancelled or its process exits, before anything
/// is told the turn is over.
#[derive(Debug, Clone, Default)]
pub struct OpenCommands {
    calls: Vec<OpenCommand>,
}

/// One `execute` call that has not ended.
#[derive(Debug, Clone)]
struct OpenCommand {
    /// The call's id: the task's id, and the `tool_use_id` that joins it to
    /// the transcript.
    id: String,
    /// What it runs: the agent's `toolSummary`, else the call's title.
    summary: Option<Summary>,
    /// When it started running, by this server's clock.
    started_at: String,
    /// When it started running, for its wait: none while it waits to start,
    /// as it does while the agent asks for its permission.
    since: Option<Instant>,
    /// How long it may run before it counts as waited on.
    wait: Duration,
    /// Its wait ran out: it is reported.
    shown: bool,
    /// It was started to stay up ([`is_daemon`]).
    daemon: bool,
}

/// What a call runs, and who said it.
#[derive(Debug, Clone)]
enum Summary {
    /// The agent's own `toolSummary`: only a newer one replaces it.
    Input(String),
    /// The call's title, which may be a placeholder: a later title or the
    /// agent's summary replaces it.
    Title(String),
}

impl Summary {
    /// What it says, whoever said it.
    fn text(&self) -> &str {
        match self {
            Summary::Input(text) | Summary::Title(text) => text,
        }
    }
}

impl OpenCommands {
    /// Take in one update of the turn in flight, which came in at `now`.
    /// Whether what is reported changed: a reported call ended, or says
    /// anew what it runs.
    pub fn note(&mut self, update: &SessionUpdate, now: Instant) -> bool {
        match update {
            SessionUpdate::ToolCall(call) => {
                let ended = call.status.is_some_and(is_terminal);
                if call.kind == ToolKind::Execute
                    && !ended
                    && !is_mcp_call(call.raw_input.as_ref())
                    && self.calls.len() < MOST_KEPT
                    && !self.calls.iter().any(|open| open.id == call.tool_call_id)
                {
                    self.calls.push(OpenCommand {
                        id: call.tool_call_id.clone(),
                        summary: tool_summary(call.raw_input.as_ref())
                            .map(Summary::Input)
                            .or_else(|| text_of(Some(&call.title)).map(Summary::Title)),
                        started_at: iso8601(SystemTime::now()),
                        since: (call.status != Some(ToolCallStatus::Pending)).then_some(now),
                        wait: wait_of(call.raw_input.as_ref()).unwrap_or(DEFAULT_WAIT),
                        shown: false,
                        daemon: is_daemon(call.raw_input.as_ref()),
                    });
                }
                false
            }
            SessionUpdate::ToolCallUpdate(update) => {
                let Some(at) = self.calls.iter().position(|open| open.id == update.tool_call_id) else {
                    return false;
                };
                // Ended, or its input says only now that it is an MCP call.
                if update.status.is_some_and(is_terminal) || is_mcp_call(update.raw_input.as_ref()) {
                    return self.calls.remove(at).shown;
                }
                let open = &mut self.calls[at];
                let mut changed = false;
                match update.status {
                    // Waiting to start again, as while Antigravity asks for
                    // the call's permission: what it waits on is the user.
                    Some(ToolCallStatus::Pending) => {
                        open.since = None;
                        changed = std::mem::take(&mut open.shown);
                    }
                    Some(ToolCallStatus::InProgress) if open.since.is_none() => {
                        open.since = Some(now);
                        open.started_at = iso8601(SystemTime::now());
                    }
                    _ => {}
                }
                // An agent may leave the input to the first update, as it may
                // for the transcript (`Translator::update`), and refine a
                // placeholder title. Its own summary wins over any title.
                if let Some(wait) = wait_of(update.raw_input.as_ref()) {
                    open.wait = wait;
                }
                open.daemon |= is_daemon(update.raw_input.as_ref());
                let summary = match tool_summary(update.raw_input.as_ref()) {
                    Some(said) => Some(Summary::Input(said)),
                    None if matches!(open.summary, Some(Summary::Input(_))) => None,
                    None => text_of(update.title.as_deref()).map(Summary::Title),
                };
                let Some(summary) = summary else {
                    return changed;
                };
                let anew = open.summary.as_ref().map(Summary::text) != Some(summary.text());
                open.summary = Some(summary);
                changed || (anew && open.shown)
            }
            _ => false,
        }
    }

    /// When the next call still unreported runs out its wait.
    pub fn due(&self) -> Option<Instant> {
        self.calls.iter().filter(|open| !open.shown).filter_map(OpenCommand::due).min()
    }

    /// Report every call whose wait has run out by `now`; whether any had not
    /// been reported yet.
    pub fn show_due(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for open in self.calls.iter_mut().filter(|open| !open.shown && open.due().is_some_and(|due| due <= now)) {
            open.shown = true;
            changed = true;
        }
        changed
    }

    /// Forget every call: the turn is over, or its process is gone.
    pub fn clear(&mut self) {
        self.calls.clear();
    }

    /// Whether the turn cannot end yet for a call still open, reported or not:
    /// it can with only daemons up.
    pub fn hold_turn(&self) -> bool {
        self.calls.iter().any(|open| !open.daemon)
    }

    /// How many calls are reported, those [`OpenCommands::tasks`] leaves out too.
    pub fn count(&self) -> usize {
        self.calls.iter().filter(|open| open.shown).count()
    }

    /// The first [`TASKS_ON_THE_WIRE`] reported calls as background tasks,
    /// oldest first.
    pub fn tasks(&self) -> Vec<BackgroundTask> {
        self.calls
            .iter()
            .filter(|open| open.shown)
            .take(TASKS_ON_THE_WIRE)
            .map(|open| BackgroundTask {
                id: open.id.clone(),
                tool_use_id: Some(open.id.clone()).into(),
                description: open.summary.as_ref().map(|summary| summary.text().to_owned()).into(),
                task_type: Some(TASK_TYPE.to_string()).into(),
                started_at: Some(open.started_at.clone()).into(),
                subagent_type: Optional(None),
                last_tool_name: Optional(None),
                total_tokens: Optional(None),
                tool_uses: Optional(None),
                duration_ms: Optional(None),
            })
            .collect()
    }
}

impl OpenCommand {
    /// When its wait runs out, if it is running.
    fn due(&self) -> Option<Instant> {
        self.since.map(|since| since + self.wait)
    }
}

fn is_terminal(status: ToolCallStatus) -> bool {
    matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed)
}

/// Whether a call is an MCP tool call, not a command: its input names the
/// server it calls, as Antigravity's `call_mcp_tool` does, and has no command
/// line.
fn is_mcp_call(input: Option<&Value>) -> bool {
    input.is_some_and(|input| input.get("ServerName").is_some_and(Value::is_string) && input.get("CommandLine").is_none())
}

/// Whether a call starts something meant to stay up, a development server say:
/// Antigravity's `IsDaemon`. It ends a turn with one running.
pub fn is_daemon(input: Option<&Value>) -> bool {
    input.and_then(|input| input.get("IsDaemon")?.as_bool()).unwrap_or(false)
}

/// What a call runs, as the agent summed it up in its input.
fn tool_summary(input: Option<&Value>) -> Option<String> {
    text_of(input?.get("toolSummary")?.as_str())
}

/// `text`, when it says anything.
fn text_of(text: Option<&str>) -> Option<String> {
    text.map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// The call's own `WaitMsBeforeAsync`, no longer than [`DEFAULT_WAIT`].
fn wait_of(input: Option<&Value>) -> Option<Duration> {
    let wait = input?.get("WaitMsBeforeAsync")?;
    let ms = wait.as_u64().or_else(|| wait.as_str()?.trim().parse().ok())?;
    Some(Duration::from_millis(ms).min(DEFAULT_WAIT))
}

#[cfg(test)]
mod tests;
