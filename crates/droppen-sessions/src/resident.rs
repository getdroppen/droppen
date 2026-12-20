//! Wire representations of a live resident CLI process, its queued messages,
//! background tasks, and live ACP Turbo state.

use droppen_http::openapi_ext::{Nullable, Optional};
use gotcha::Schematic;
use serde::{Deserialize, Serialize};

#[cfg(doc)]
use crate::apply_driver;
use crate::status::SessionActivity;

/// Where a resident process is in its cycle.
///
/// The wire form of `provider::common::Phase`. A separate type because
/// the driver's is an internal enum that the injection subsystem is free to
/// grow states on, and this one is a contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum ResidentPhase {
    /// Spawned, but the CLI has not said it is listening yet.
    Starting,
    /// A turn is in flight.
    Working,
    /// Between turns. The process is alive and costs nothing.
    Idle,
}

/// One message a resident has been given and has not answered yet.
///
/// The queue used to be a number, which is enough to say "something is waiting"
/// and not enough to do anything about it: a user who queued the wrong message
/// behind a half-hour turn could neither see what they had sent nor take it
/// back. Each entry carries the id the two queue routes take —
/// `DELETE /api/sessions/{source}/{id}/queue/{qid}` and
/// `POST /api/sessions/{source}/{id}/queue/{qid}/steer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct QueuedMessage {
    /// Stable for as long as the message waits, and across a restart: it is
    /// written to the journal with the message. Never reused.
    pub id: String,
    /// The prompt, cut to a preview length with an ellipsis where it was cut.
    ///
    /// A preview rather than the whole thing because this rides on every list
    /// row: the transcript is where a prompt is read in full, and a queue of
    /// hundred-thousand-character messages would otherwise be sent to a phone
    /// once a second.
    pub text: String,
    /// Whether this one has already been written to claude's stdin, ahead of
    /// its turn, by a steer.
    ///
    /// It is still counted in [`ResidentInfo::queued`] because it has not run
    /// yet — but it is past the point of being taken back, so a client should
    /// offer neither Delete nor Steer on it. Both answer `409`.
    pub steered: bool,
}

/// One piece of work claude started and left running behind its turn.
///
/// The stream says far more about these than a count can carry: every
/// `system:task_started` names the task and says what kind it is, and every
/// `system:background_tasks_changed` republishes the whole live list with the
/// same fields. Keeping only the count meant a session could say "3 background
/// tasks" and nothing else — not what they are, not when they began — while the
/// CLI had been describing each of them all along.
///
/// Everything but the id is optional because the CLI's own shape is: a snapshot
/// entry may carry a `task_type` and no `description`, and this parses
/// tolerantly rather than dropping a task it cannot fully describe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundTask {
    /// The CLI's own `task_id`, stable for the task's life.
    pub id: String,
    /// The id of the `tool_use` that launched it, when the CLI said which.
    ///
    /// The join key between this list and the transcript. A client holding both
    /// can only pair them by this: the transcript knows what the child was
    /// handed — the prompt, the command — and this knows whether it is *still
    /// running*, which the transcript cannot say for a child that reports
    /// through its own channel. Without the pairing a client has to choose one
    /// source and be wrong the other way.
    ///
    /// Null for a task this server only ever heard about in a
    /// `background_tasks_changed` snapshot, which carries no `tool_use_id` —
    /// most often after a restart, when the whole list is reconstructed from
    /// one. Such a task is still worth listing; it just cannot be joined.
    pub tool_use_id: Nullable<String>,
    /// What claude said the task is doing, when it said anything.
    pub description: Nullable<String>,
    /// The CLI's `task_type` — `local_agent`, `local_bash`, whatever it adds
    /// next. Passed through rather than parsed into an enum, because a value
    /// this server has never heard of is still worth showing.
    pub task_type: Nullable<String>,
    /// When this server first heard of the task, by its own clock.
    ///
    /// Not the CLI's start time, which the stream does not carry: after a
    /// restart the whole list is reconstructed from one snapshot, and every task
    /// in it is first seen then. Honest about what it is — the moment remote-hand
    /// learned of the task — rather than precise about something it cannot know.
    pub started_at: Nullable<String>,
    /// Which agent type is running it, for a `local_agent` task.
    ///
    /// The five fields below all come from `system:task_progress`, which the CLI
    /// republishes every few seconds for every live task and which this server
    /// used to step over: a background panel could say "Scout the codebase" and
    /// a stopwatch, while the stream had been reporting the tool it was in, its
    /// token spend and its tool count the whole time. Absent — rather than
    /// null — until the first progress line for that task arrives, so a client
    /// can tell "no progress yet" from "progress said nothing".
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub subagent_type: Optional<String>,
    /// The tool the task was last seen using — `Bash`, `Read`, `Edit`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub last_tool_name: Optional<String>,
    /// Tokens the task has spent so far, as the CLI counts them.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub total_tokens: Optional<u64>,
    /// How many tools it has run so far.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub tool_uses: Optional<u64>,
    /// How long it has been running, in milliseconds, by the CLI's clock.
    ///
    /// The CLI's own duration rather than `startedAt` arithmetic, which is wrong
    /// by however long this server was down or attached late.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub duration_ms: Optional<u64>,
}

/// What this server's resident CLI says about a session.
///
/// Present exactly when *this* server holds a live process for the session, and
/// absent for external sessions and legacy one-shot runs. A client that finds it here should prefer it to
/// every other signal on the row: it is the process' own account of itself,
/// not an inference from the file it writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ResidentInfo {
    /// Where the process is in its cycle.
    pub phase: ResidentPhase,
    /// How many messages are waiting behind whatever is in flight.
    ///
    /// The field the composer was missing: a send that is answered
    /// `{"accepted":true,"queued":true}` had nowhere to show up afterwards, so
    /// a user who sent one while a turn was running saw a session that looked
    /// finished and a message that had apparently vanished.
    ///
    /// Counts the steered messages too: they have been handed to claude but
    /// have not run, so a session with one of them outstanding is not finished.
    /// Always equal to `queuedMessages.len()`.
    pub queued: u32,
    /// The messages behind that count, in the order they will run.
    ///
    /// Steered messages first — they are already in claude's stdin, so they run
    /// before anything still waiting here — then the queue proper, oldest
    /// first, except that a message sent to the head of the queue goes ahead
    /// of the rest.
    pub queued_messages: Vec<QueuedMessage>,
    /// How many background tasks claude is still minding.
    ///
    /// These outlive the turn that started them, which is why a session can be
    /// `idle` and still be doing work.
    ///
    /// Stays the authoritative number. `tasks` is capped and this is not, so a
    /// session minding more than the cap reports all of them here and describes
    /// the first hundred there.
    pub background: u32,
    /// Those tasks, oldest first, as far as the CLI described them.
    ///
    /// Empty whenever `background` is zero, and never longer than the cap the
    /// driver publishes — see `droppen_provider_claude_code::resident::TASKS_ON_THE_WIRE`.
    pub tasks: Vec<BackgroundTask>,
    /// Whether the head of the queue is parked waiting for that background work.
    ///
    /// A message asking for a different model, effort or account needs a new
    /// process, and replacing the running one would kill whatever it is minding
    /// in the background — so it waits. Without this the session reads as
    /// simply idle with something queued, which is indistinguishable from a bug.
    pub awaiting_background: bool,
    /// Whether the turn in flight has produced nothing for a long time.
    ///
    /// Never a reason to kill anything; it is the flag a Stop button is offered
    /// beside.
    pub stalled: bool,
    /// When the turn in flight began, by this server's clock, ISO-8601; `null`
    /// between turns.
    ///
    /// The moment the resident left `idle` for `starting` or `working`, so a
    /// list row can say how long a session has been at it. Kept across a
    /// recovery inside one turn, and cleared when the turn ends. Null for a
    /// driver that does not track it (codex's app-server).
    pub turn_started_at: Nullable<String>,
    /// Whether claude is blocked on an `AskUserQuestion` this server is holding
    /// open, mid-turn, waiting for the user's answer.
    ///
    /// The process' own word, so it is what [`apply_driver`] reports as the
    /// row's `asking` — while the turn is `working`, which is exactly when a
    /// question is open. Always false for codex. `#[serde(default)]` for rows a
    /// cache wrote before the field existed.
    #[serde(default)]
    pub asking: bool,
    /// Turbo, as the session's agent process runs it right now: present only
    /// for an ACP session whose agent has a known skip-all-permissions flag.
    /// The process's own word, so a client shows Turbo from it rather than from
    /// the transcript, whose last `config` record may be far behind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turbo: Option<TurboLive>,
    /// The permission mode the process runs in now, as the id the composer's
    /// permission picker offers for it — not the session's pick, which can be
    /// ahead of it: a Claude Code process takes a new mode only when it is
    /// replaced (`POST /api/sessions/{source}/{id}/settings/apply`), the
    /// others with the next turn.
    ///
    /// Claude Code: the mode the CLI itself last reported in `system:init` or
    /// `system:status`, else the `--permission-mode` it was started with, else
    /// the CLI's own `default`. Codex: read off the sandbox policy the app
    /// server runs turns in; `full-access` and `bypass-all` run the same
    /// policy, so it names whichever of the two the session asked for, and is
    /// absent when it cannot tell them apart. An ACP agent: its current mode,
    /// or `turbo` while an Antigravity session runs with its skip-all flag.
    ///
    /// Absent when the process does not say — a Claude Code instant chat has
    /// no permission mode, while a Codex one runs `read-only` and says so —
    /// and from an older server: a client then knows only the pick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// The permission mode this process was asked to run in, as the picker id
    /// — for Claude Code, the `--permission-mode` it was started with, else
    /// the CLI's own `default`.
    ///
    /// Lets a client tell a pick still waiting to apply
    /// (`requestedPermissionMode != pick`) from a mode the CLI itself
    /// downgraded after launch (`requestedPermissionMode == pick`, while
    /// `permissionMode` differs — for instance `auto` on a model that does not
    /// support it, which falls back to `default`), where restarting the
    /// process would only downgrade again.
    ///
    /// Claude Code only; absent for instant chats, other engines, and
    /// pre-upgrade adopted processes whose launch flags were not recorded
    /// (once such a process takes a message carrying settings, this field
    /// adopts that message's mode even though the running process may have
    /// been launched under a different flag).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_permission_mode: Option<String>,
    /// How many session-only scheduled tasks the process holds: live cron
    /// jobs, plus one for a pending scheduled wakeup. They live in the
    /// process' memory, so replacing or retiring it ends them, like the
    /// background tasks in `background`.
    ///
    /// Claude Code only; absent for the other CLIs, which this server does
    /// not see schedule anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<u32>,
}

/// An ACP session's Turbo, live ([`ResidentInfo::turbo`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct TurboLive {
    /// The process runs with the agent's skip-all flag now.
    pub on: bool,
    /// The session's latest pick wants it. Differing from `on`, a restart with
    /// or without the flag waits for the turn in flight.
    pub wanted: bool,
    /// The last try to run with the flag failed: the session runs without it
    /// until Turbo is picked again.
    pub unavailable: bool,
    /// The agent's own mode now (`auto` in Turbo), when it publishes one.
    pub mode: Nullable<String>,
}

impl ResidentInfo {
    /// This resident's contribution to the row's [`SessionActivity`].
    ///
    /// Order matters, and it is the order a person reads the session in: a turn
    /// in flight is the headline whatever else is true, a queue is the next
    /// thing worth saying, and background work is what is left when nothing
    /// else is happening.
    pub fn activity(&self) -> SessionActivity {
        match self.phase {
            ResidentPhase::Starting | ResidentPhase::Working => SessionActivity::Working,
            ResidentPhase::Idle if self.queued > 0 => SessionActivity::Queued,
            ResidentPhase::Idle if self.background > 0 => SessionActivity::Background,
            ResidentPhase::Idle => SessionActivity::Idle,
        }
    }
}
