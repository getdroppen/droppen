//! Session API, serde, and OpenAPI schema models: list rows, detail payloads,
//! injection records, transcript-recorded CLI choices, and server settings.

use droppen_http::openapi_ext::Nullable;
#[cfg(doc)]
use droppen_instance::identity::ServerId;
use droppen_instance::paths::ClaudeRoot;
use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use crate::account::{self, AccountRef};
#[cfg(doc)]
use crate::apply_driver;
use crate::children;
#[cfg(doc)]
use crate::context;
use crate::context::ModelIdExt;
use crate::delivery;
#[cfg(doc)]
use crate::owned_sessions;
use crate::resident::ResidentInfo;
use crate::status::{SessionActivity, SessionScope, SessionStatus, Source};
use crate::util::TranscriptItem;

/// One row in the session list.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    /// Pinned above the ordinary sidebar list in this server instance.
    #[serde(default)]
    pub pinned: bool,
    /// The CLI's session id.
    pub id: String,
    /// Which CLI it belongs to.
    pub source: Source,
    /// Whether this server made the session, or is only looking at it.
    pub scope: SessionScope,
    /// Which remote-hand server this row came from, as [`ServerId`] spells it.
    ///
    /// It answers two subtly different questions depending on `scope`, and the
    /// difference is worth stating because a client will eventually route on
    /// this:
    ///
    /// * **`owned`** — the server that *made* the session. Read from the
    ///   session's own ownership row ([`owned_sessions`]), so it survives a
    ///   restart and is a claim about history.
    /// * **`external`** — the server the session is *reachable through*. A
    ///   discovered transcript (the user's own `~/.claude`, a codex thread
    ///   started from a terminal) was made by nobody here; what is true of it
    ///   is that this server can see the file and serve its contents, so this
    ///   server names itself.
    ///
    /// Both answers are "the server to ask about this row", which is what makes
    /// one field reasonable; neither is "the machine the work happened on", and
    /// nothing should read it as that.
    ///
    /// Filled in by the ownership overlay — `claude::mark_owned` and
    /// `codex::apply_ownership` — alongside `scope`, because both can change
    /// without the transcript being touched and neither may be cached against
    /// it. `#[serde(default)]` for the summaries `sessions::index` cached
    /// before this field existed: they parse, and the overlay fills them in.
    #[serde(default)]
    pub server: String,
    /// Best available title: user override, CLI custom title, summary, or first message.
    pub title: String,
    /// Working directory the session ran in.
    pub cwd: Nullable<String>,
    /// The git repository `cwd` belongs to, as a canonical path, or `null`.
    ///
    /// Every worktree of one repository shares this, so a client can group the
    /// four checkouts of one project into one heading instead of four. Purely a
    /// display key: it never widens what a server lists, and two sessions sharing
    /// a `repoKey` have no relationship beyond the repository they sit in.
    pub repo_key: Nullable<String>,
    /// Git branch recorded at session start.
    pub git_branch: Nullable<String>,
    /// Transcript mtime, ISO-8601.
    pub updated_at: String,
    /// When the session was started, ISO-8601.
    ///
    /// The first timestamp its own transcript recorded, falling back to the
    /// file's mtime for a transcript too odd to date. Appending to a session
    /// moves `updatedAt` and never this, which is what lets recent directories
    /// be ranked by where work was started rather than by what is loudest.
    pub created_at: String,
    /// Transcript size in bytes.
    pub size_bytes: u64,
    /// Absolute path of the transcript file.
    pub file_path: String,
    /// Whether a live CLI process is attached, and what it is doing.
    ///
    /// Derived from a live-process registration plus the tail of the
    /// transcript, then corrected by [`apply_driver`] wherever this server
    /// drives the session itself. Prefer [`SessionSummary::activity`], which
    /// says the same thing with more resolution and never has to guess.
    pub status: SessionStatus,
    /// Whether anything is in flight, and if not, what is holding it up.
    ///
    /// The field a list row should render "busy" from. Unlike `status` it can
    /// tell a queued message from an idle session, and background work from
    /// nothing at all.
    pub activity: SessionActivity,
    /// This server's resident process for the session, when it has one.
    ///
    /// Null for every session this server does not drive, which is most of
    /// them: an external transcript, a codex thread, a claude somebody's own
    /// terminal has open.
    ///
    /// [`Nullable`] rather than a bare `Option` because the field is always
    /// *present* on the wire and is `null` when there is no resident, which is
    /// what a client reading it as `row.resident?.phase` needs the schema to
    /// say.
    pub resident: Nullable<ResidentInfo>,
    /// Which Claude config root holds the session file (claude sessions only).
    ///
    /// Added with the accounts subsystem (`claude_roots`); `None` for
    /// codex, which has one root.
    pub claude_root: Option<ClaudeRoot>,
    /// The id of the ACP agent an acp session runs on; null for claude and
    /// codex. It may name an agent that has since been removed, whose sessions
    /// are listed and read but not continued.
    pub acp_agent: Option<String>,
    /// The name other agent sessions message this one by (Claude Code's
    /// `ListAgents` and `SendMessage`), while its CLI is running; absent
    /// otherwise, and always for codex and acp.
    ///
    /// Read off the live CLI's registration (`<root>/sessions/<pid>.json`) by
    /// the overlay that reads its live status, on every listing, and never
    /// cached with the row: the CLI picks the name when it starts, so a
    /// resident this server restarts can come back under another. The `[ref]`
    /// `ListAgents` adds to tell two agents of one name apart is not in the
    /// registration, and not here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Account the session is pinned to, for managed-root sessions.
    pub account_id: Option<String>,
    /// When the assistant last spoke on the main chain, ISO-8601.
    ///
    /// Derived from the transcript by `sessions::attention`, not stored; `null`
    /// for a session the assistant has not said anything in yet.
    pub attention_at: Nullable<String>,
    /// Whether the session is waiting on the user: the assistant has spoken
    /// since the user last looked, and the session is not mid-turn.
    pub unread: bool,
    /// How many agent messages arrived since the user last looked, at most 99.
    ///
    /// Assistant text only — not tool calls or results, not thinking, not the
    /// CLI's own synthetic notices — counted from the start for a session never
    /// opened. Not suppressed while a turn runs, unlike `unread`: a working
    /// session can be holding answers nobody has read. `unread` is never true
    /// with a count of zero. See `sessions::attention::unread`.
    pub unread_count: u32,
    /// Whether the agent has stopped to ask the user something, and cannot go
    /// on without an answer.
    ///
    /// Much narrower than `status: waiting`, which only says a live process
    /// finished its turn — and this server keeps a finished session's process
    /// alive, so that is true of nearly every session it drives. For a session
    /// this server drives it is the resident's own word ([`ResidentInfo::asking`]):
    /// true from the moment claude's `AskUserQuestion` arrives until it is
    /// answered, dismissed or withdrawn — mid-turn, so while `activity` says
    /// `working`. For any other live claude it is read off the transcript: a
    /// tail ending on an `AskUserQuestion` no result has answered yet, and never
    /// while [`apply_driver`] knows a turn is in flight. Always false for codex:
    /// it runs with approvals off, and every interactive request its app server
    /// makes is refused, so it has no way to stop and ask.
    ///
    /// `#[serde(default)]` for the summaries `sessions::index` cached before
    /// this field existed; the live overlay fills it in.
    #[serde(default)]
    pub asking: bool,
    /// The subagents this session delegated work to, as a tree: each child
    /// with its own children, when the agent runtime records who spawned whom.
    ///
    /// An overlay like `unread` (`sessions::children::apply`), never cached with the
    /// row: a child writes to a file of its own, so the parent's transcript can
    /// sit still while its children change. Empty for a session with none, and
    /// for a runtime that keeps no parent links. Forks are not children — only
    /// work a session delegated is.
    #[serde(default)]
    pub children: Vec<children::SessionChild>,
    /// The session this one is a delegated subagent of, for a thread the
    /// runtime keeps as a session of its own (Codex), when it is opened by id:
    /// the way back to the conversation that spawned it. `null` otherwise.
    #[serde(default)]
    pub parent_id: Nullable<String>,
}

/// The session list response.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct SessionList {
    /// The page of sessions, newest first.
    pub sessions: Vec<SessionSummary>,
    /// How many sessions matched before the limit was applied.
    pub total: usize,
}

/// State of a message remote-hand injected into a session.
///
/// Filled in by `provider::InjectionRegistry`; `null` for a session
/// remote-hand has never driven.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct Injection {
    /// Where the run got to.
    pub state: InjectionRunState,
    /// Failure text, when it failed.
    pub error: Nullable<String>,
    /// Whether the user interrupted it.
    pub interrupted: bool,
    /// When it started, ISO-8601.
    pub started_at: String,
    /// When it finished, ISO-8601.
    pub finished_at: Nullable<String>,
}

impl Injection {
    /// Construct an in-flight injection record stamped at `started_at`.
    pub fn running(started_at: String) -> Self {
        Self {
            state: InjectionRunState::Running,
            error: Nullable(None),
            interrupted: false,
            started_at,
            finished_at: Nullable(None),
        }
    }

    /// Construct a completed injection record finished at `finished_at`.
    pub fn finished(started_at: String, finished_at: String, error: Option<String>, interrupted: bool) -> Self {
        let state = if error.is_some() || interrupted {
            InjectionRunState::Failed
        } else {
            InjectionRunState::Ok
        };
        Self {
            state,
            error: Nullable(error),
            interrupted,
            started_at,
            finished_at: Nullable(Some(finished_at)),
        }
    }
}

/// How an injected run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "lowercase")]
pub enum InjectionRunState {
    /// Still going.
    Running,
    /// Finished cleanly.
    Ok,
    /// Finished with an error.
    Failed,
}

/// The model/effort/permission a session actually ran with, per its own
/// transcript.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct CliChoice {
    /// Model id.
    pub model: Nullable<String>,
    /// Reasoning effort.
    pub effort: Nullable<String>,
    /// Permission mode the turn ran under, when the transcript records it.
    pub permission: Nullable<String>,
    /// Timestamp of the transcript entry the reading came from.
    pub at: Nullable<String>,
}

impl CliChoice {
    /// The choice with its model named as the session's process runs it or the
    /// next message asks for it (`asked`): the long-context marker the
    /// transcript leaves out goes back on when the two name the same model, as
    /// on the reading ([`context::ContextUsage::run_by`]). Without it a
    /// composer that follows the transcript offers the bare id, and the next
    /// message asks for the 200k variant.
    pub fn run_by(mut self, asked: Option<&str>) -> Self {
        if let Some(named) = self.model.0.as_deref().zip(asked).and_then(|(model, asked)| model.long_context_as(asked)) {
            self.model = Nullable(Some(named));
        }
        self
    }
}

/// Session state plus a page of its transcript.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    /// The list row for this session.
    pub summary: SessionSummary,
    /// A remote-hand-injected run, when one is in flight.
    pub injection: Nullable<Injection>,
    /// Whether the composer may send right now.
    pub can_send: bool,
    /// Why it may not.
    pub send_block_reason: Nullable<String>,
    /// Model/effort the session last actually ran with.
    pub cli_choice: Nullable<CliChoice>,
    /// How much of the context window the last request occupied; `null` until
    /// the session has made one.
    pub context_tokens: Option<u64>,
    /// The window those tokens are measured against — the size the CLI reported
    /// itself where it does, and otherwise inferred from the model id.
    pub context_window: u64,
    /// Config root of a claude session; `null` for codex.
    pub claude_root: Option<ClaudeRoot>,
    /// Account a managed claude session runs under; `null` when it runs locally.
    pub account: Option<AccountRef>,
    /// The latest time this session was moved off an account that hit a limit,
    /// or tried to be; absent or `null` when it never was.
    pub rotation: Option<account::SessionRotation>,
    /// What became of the messages clients sent this session under a
    /// `clientMessageId`, over the last two hours (at most 100, oldest first).
    pub receipts: Vec<delivery::MessageReceipt>,
    /// The questions the agent stopped to ask (`AskUserQuestion`), oldest
    /// first: the one it is blocked on, if any, and the recent ones with what
    /// became of them. At most 20, from the last week; empty for codex.
    pub questions: Vec<delivery::SessionQuestion>,
    /// The tool permission prompts the agent asked, oldest first: the ones it
    /// is blocked on and recent settled ones. At most 20, from the last week.
    #[serde(default)]
    pub permissions: Vec<delivery::SessionPermission>,
    /// User-visible session notices recorded by the provider (for example when
    /// a saved cold-resume setting was skipped because it is no longer offered).
    #[serde(default)]
    pub notices: Vec<String>,
    /// Opaque transcript signature; echo it back via `?sig=` to poll cheaply.
    pub sig: String,
    /// False when `sig` matched: `items` is empty and client state stays as-is.
    pub items_changed: bool,
    /// True when `items` is a full snapshot; false when it appends after `?after=`.
    pub reset: bool,
    /// The page of transcript items.
    pub items: Vec<TranscriptItem>,
    /// Absolute index of the first item in `items`.
    pub start_index: usize,
    /// Absolute index one past the last item in `items`.
    pub end_index: usize,
    /// How many items the transcript holds in total.
    pub total_items: usize,
    /// Whether older items exist before `start_index`.
    pub has_more_before: bool,
    /// How many items were dropped off the front of this page.
    pub omitted_items: usize,
}

/// Server and data-source information.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// Which instance this server owns; `default` unless `APP_INSTANCE` says
    /// otherwise. Two servers on one machine must differ here, and everything
    /// that survives a restart is scoped to it.
    pub instance: String,
    /// The name of the server answering, as [`ServerId`] spells it.
    ///
    /// The same value as [`Self::instance`] today, and additive on purpose: the
    /// two are one concept seen from two sides — `instance` is where this
    /// server's private directory is, `serverId` is what a session reference
    /// made on it is scoped to. A client that wants to say *which* server a
    /// session came from reads this one; `instance` keeps meaning what it has
    /// always meant to the clients already reading it.
    pub server_id: String,
    /// The machine's host name.
    pub hostname: String,
    /// Node-style platform name (`darwin`, `linux`, `win32`).
    pub platform: String,
    /// Runtime version. The Rust server reports its own runtime here.
    pub node_version: String,
    /// Exactly which build this is: the crate version, plus the commit it was
    /// built from. A client that watches this can tell that the server it is
    /// talking to has been replaced under it — see `droppen_server::selfupdate`.
    pub server_version: String,
    /// The home directory sessions are discovered under.
    pub home_dir: String,
    /// The system's temporary directories (`droppen_http::temp_dirs`): a
    /// session directory under one is scratch space, not offered to start a
    /// new session in.
    pub temp_dirs: Vec<String>,
    /// Where Claude Code keeps its transcripts.
    pub claude_dir: String,
    /// Where *this instance* keeps the transcripts of the sessions it owns.
    ///
    /// Per-instance since ownership landed: two servers on one machine report
    /// two different directories here, and each lists only what is in its own.
    pub claude_managed_dir: String,
    /// Where Codex keeps its transcripts.
    pub codex_dir: String,
    /// How many Claude sessions were found.
    pub claude_session_count: usize,
    /// How many Codex sessions were found.
    pub codex_session_count: usize,
    /// When this server process started, ISO-8601.
    pub server_started_at: String,
    /// Every plugin installed in this instance, as the instance sees it — the
    /// same list `GET /api/plugins` answers. Empty when none is installed, and
    /// empty for a request bridged from droppen.app.
    pub plugins: Vec<droppen_plugins::wire::PluginStatus>,
}
