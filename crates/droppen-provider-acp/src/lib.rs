//! Agents driven over the Agent Client Protocol: one agent process per
//! session, spoken to over stdio.
//!
//! [ACP](https://agentclientprotocol.com) is JSON-RPC 2.0, one message per
//! line. This server is its client half ([`droppen_acp::conn`] for the wire, [`crate::protocol`]
//! for the messages), and uses the part of the protocol that holds a
//! conversation:
//!
//! * `initialize`, advertising the file and terminal methods: an agent may run
//!   its shell and file tools through the client, and [`droppen_acp::client`] is that
//!   client;
//! * `session/new` for a new session, `session/load` to reopen one — which
//!   replays the session's history as `session/update` notifications;
//! * `session/prompt` per message, answered with a stop reason when the turn
//!   ends, with the turn itself streamed as `session/update` notifications in
//!   between;
//! * `session/set_config_option` before a turn whose message picked another
//!   model or effort than the session has: the agent publishes both as
//!   configuration options (categories `model` and `thought_level`), and
//!   [`AcpRuns::acp_options`] reads them for the composer before any
//!   session exists, by opening one in a scratch directory and closing it;
//! * `session/cancel` to stop a turn.
//!
//! What the agent says is written down as it arrives, in the transcript
//! [`crate::sessions`] keeps; that file is what the session
//! view reads.
//!
//! Everything here is the same for every ACP agent. Which agents there are is
//! the user's to configure ([`crate::agents`]); each session records the one
//! it runs on, and is started, reopened and resumed with that agent and no
//! other. Its id is this server's own and the agent's id is kept beside it
//! ([`crate::sessions`]): two agents may give two sessions the
//! same id, and both still have to be told apart here.
//!
//! One message runs at a time. A message sent mid-turn waits in the driver's
//! queue and goes in when the turn ends: ACP takes a second `session/prompt`
//! only behind the first, so holding it here is the same thing with a queue
//! the user can see and take a message back out of.
//!
//! Unlike the Claude and Codex residents, an ACP agent is not started through
//! the session shim and is not journalled: it is this server's child, and it
//! ends with this server. A turn in flight when the server stops is cut short
//! (what it said so far is in the transcript), and the next message reopens the
//! session with `session/load`. A process left idle past the configured grace
//! period ([`droppen_provider::idle_exit`]) is closed, for the same reason:
//! the agent keeps the conversation, and an idle process per session is not
//! worth keeping for it.

pub mod agents;
mod driver;
mod lifecycle;
mod mcp;
pub mod models;
mod options;
mod picks;
pub use droppen_acp::protocol;
pub mod sessions;
mod spawn;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;

pub(crate) use droppen_acp::acp_base_env;
use droppen_acp::launch::StartedAcp;
use droppen_acp::mcp::McpNoticeTracker;
use droppen_acp::option_cache::OptionCache;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::agents::AcpAgentRegistry;
use crate::protocol::{ConfigOption, SessionModes};
use driver::Cmd;
pub(crate) use driver::Handle;
use droppen_acp::runtime::Transcript;
use droppen_http::error::ApiError;
use droppen_provider::common::{QueueOutcome, ResidentState};
use droppen_provider::{
    Capabilities, DriverStatesBuilder, InjectError, InjectionRegistry, PermissionOutcome, PermissionReply, Provider, ProviderRuns, Run, RunHost,
    SendTo, Sent, SpawnDecoration, SpawnGate, StartAt,
};
use droppen_sessions::{Injection, SessionSummary, Source};
use futures_util::future::BoxFuture;
pub(crate) use picks::{no_effort, offered_values};
use tokio::sync::mpsc;

#[cfg(test)]
use crate::agents::{AcpAgent, AcpCheckState};
#[cfg(test)]
use crate::protocol::{category, option_for};
#[cfg(test)]
use crate::sessions::store as acp_store;
#[cfg(test)]
use driver::State;
#[cfg(test)]
use droppen_provider::{AccountChoice, Placement, SendOptions};
#[cfg(test)]
use picks::{check_choice, check_options, check_switched_effort, message, Offer};

/// How long an agent may take to start and open a session
/// ([`droppen_provider::AGENT_START_TIMEOUT`]).
const START_TIMEOUT: Duration = droppen_provider::AGENT_START_TIMEOUT;

/// How long a check waits for `initialize` to be answered.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a start waits for its first message to set the session's model
/// and effort before it answers with what was picked instead
/// ([`AcpRuns::acp_started_on`]): the agent is open by then, so this is a
/// switch or two.
#[cfg(not(test))]
const RUNNING_ON_WAIT: Duration = Duration::from_secs(5);
#[cfg(test)]
const RUNNING_ON_WAIT: Duration = Duration::from_millis(500);

/// How long a probe that found an agent offering nothing is believed
/// ([`droppen_acp::option_cache::Offered::found_nothing`]): long enough that picks made of it in a row
/// do not each start it again, short enough that one it offers something
/// again is asked soon.
#[cfg(not(test))]
const EMPTY_OFFER_TTL: Duration = Duration::from_secs(60);
#[cfg(test)]
const EMPTY_OFFER_TTL: Duration = Duration::from_millis(300);

/// A session this server already has a transcript for.
struct Recorded {
    /// Its transcript.
    file: PathBuf,
    /// The id the agent gave it.
    agent_session: String,
    /// Where it ran.
    cwd: Option<String>,
}

/// A session whose agent is being started, outside the spawn gate. Its handle
/// is in the map already, with the first message on its way, so the session
/// is busy — it is not removed, archived or started twice — and a message
/// sent to it meanwhile queues behind the first.
///
/// Dropped before [`AcpRuns::acp_attach`] took it — the start failed, or a
/// new session's request was given up on — it takes its handle out again and
/// puts back the one it replaced, and says so to the session's feed and the
/// list; the messages on their way are dropped, and their senders told why
/// the agent did not start ([`Handle::failure`]), or that it exited before it
/// took them. A session reopened for a message is started on a task of its
/// own ([`AcpRuns::acp_reopen`]), which no request's end drops.
struct Starting {
    runs: Arc<AcpRuns>,
    /// The session's id.
    id: String,
    handle: Handle,
    rx: Option<mpsc::UnboundedReceiver<Cmd>>,
    replaced: Option<Handle>,
}

impl Drop for Starting {
    fn drop(&mut self) {
        if self.rx.is_none() {
            return;
        }
        let key = self.runs.host.key_of(Source::Acp, &self.id);
        let mut servers = self.runs.acp_servers.lock().unwrap_or_else(|e| e.into_inner());
        if servers.get(&key).is_some_and(|handle| handle.shares(&self.handle.shared())) {
            match self.replaced.take() {
                Some(replaced) => servers.insert(key, replaced),
                None => servers.remove(&key),
            };
            drop(servers);
            self.runs.host.announce(Source::Acp, &self.id);
        }
    }
}

/// A session's agent, started, with the session open and its transcript
/// ready: what a driver is made of.
struct Open {
    agent_session: String,
    started: StartedAcp,
    transcript: Transcript,
    options: Vec<ConfigOption>,
    /// Its `models.availableModels`, for each model's own effort ladder.
    available_models: Vec<String>,
    modes: Option<SessionModes>,
    /// Where it runs, checked for workspace `.mcp.json` on idle exit.
    workdir: PathBuf,
    /// What keeps its extra MCP servers' tokens good, held by its driver.
    lease: Option<Arc<dyn droppen_provider::McpLease>>,
}

/// A scratch directory for an agent that is only asked something: removed
/// when it is dropped, a cancelled request's included.
struct ScratchDir(tempfile::TempDir);

impl ScratchDir {
    fn path(&self) -> &Path {
        self.0.path()
    }
}

/// A new [`ScratchDir`], the only one an agent is started in without a permit.
fn scratch(kind: &str) -> std::io::Result<ScratchDir> {
    tempfile::Builder::new().prefix(&format!("droppen-acp-{kind}-")).tempdir().map(ScratchDir)
}

/// Every configured ACP agent, as the provider registry knows them.
pub struct Acp {
    /// Its agents' processes and what they offer.
    runs: Arc<AcpRuns>,
    /// Each agent's models.
    models: crate::models::AcpModels,
}

impl Acp {
    /// The ACP agents, run on `registry`'s host.
    pub fn new(registry: Arc<InjectionRegistry>) -> Self {
        let runs = AcpRuns::new(registry.host.clone(), registry.decoration.clone());
        let models = crate::models::AcpModels::new(runs.host.paths.clone(), runs.clone());
        Self { runs, models }
    }

    /// Its runs, for the ACP agents' own routes.
    pub(crate) fn runs(&self) -> &Arc<AcpRuns> {
        &self.runs
    }
}

/// The ACP agents' runs: the agent process behind each session, what each
/// agent offers, and the probes that ask it. Kept here rather than on the
/// host they run on, whose shared parts — the paths, the runs journal, the
/// feeds — they reach through it.
pub(crate) struct AcpRuns {
    /// What they run on.
    host: Arc<RunHost>,
    /// Server-injected per-session spawn decorations (including MCP servers).
    decoration: Arc<dyn SpawnDecoration>,
    /// The agent process behind each ACP session, keyed
    /// [`droppen_provider::RunHost::key_of`].
    acp_servers: Mutex<HashMap<String, Handle>>,
    /// The extra MCP servers each session was last told it runs without, by
    /// session id, so a session reopened as it was is not told again
    /// ([`AcpRuns::mcp_notices`]).
    mcp_noticed: McpNoticeTracker,
    /// What each ACP agent last said it offers, by agent id: its model list
    /// and effort ladder, for the composer; see [`AcpRuns::acp_options`].
    acp_options: OptionCache,
    /// Explicit override for post-turn idle grace (`None` reads live
    /// `scope::PREFS`; `Some(None)` disables; `Some(Some(d))` overrides base grace).
    idle_exit_override: droppen_provider::idle_exit::IdlePolicyOverride,
    /// Shared process snapshot + MCP config cache for fail-closed non-MCP
    /// descendant detection.
    process_cache: droppen_provider::children::ProcessTableCache,
    /// Per-session serialization for offline transcript operations
    /// (`permission_picked`, `archive_acp`, `unarchive_acp`).
    offline_permissions: lifecycle::OfflinePermissions,
    /// Test-only override for the startup child-block ceiling (N3).
    #[cfg(test)]
    child_block_cap_override: Mutex<Option<Option<Duration>>>,
    /// Test-only override for how long one try at opening a session with its
    /// extra MCP servers may take ([`AcpRuns::open_try`]).
    #[cfg(test)]
    open_try_override: Mutex<Option<Duration>>,
    /// Test-only synchronization hooks for offline permission race tests.
    #[cfg(test)]
    offline_test_hooks: lifecycle::OfflineTestHooks,
    /// Test-only one-shot pause inside the fallback hard-link unarchive move.
    #[cfg(any(test, feature = "test-support"))]
    unarchive_move_pause: Mutex<Option<testing::HardLinkMoveGate>>,
}

impl AcpRuns {
    /// None yet, on `host`.
    fn new(host: Arc<RunHost>, decoration: Arc<dyn SpawnDecoration>) -> Arc<Self> {
        Arc::new(Self {
            host,
            decoration,
            acp_servers: Mutex::new(HashMap::new()),
            mcp_noticed: McpNoticeTracker::new(),
            acp_options: OptionCache::with_empty_ttl(EMPTY_OFFER_TTL),
            idle_exit_override: droppen_provider::idle_exit::IdlePolicyOverride::from_env(),
            process_cache: droppen_provider::children::ProcessTableCache::default(),
            offline_permissions: lifecycle::OfflinePermissions::default(),
            #[cfg(test)]
            child_block_cap_override: Mutex::new(None),
            #[cfg(test)]
            open_try_override: Mutex::new(None),
            #[cfg(test)]
            offline_test_hooks: lifecycle::OfflineTestHooks::default(),
            #[cfg(any(test, feature = "test-support"))]
            unarchive_move_pause: Mutex::new(None),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn arm_unarchive_move_pause(&self) -> testing::HardLinkMovePause {
        let (gate, pause) = testing::HardLinkMoveGate::pair();
        *self.unarchive_move_pause.lock().expect("unarchive_move_pause poisoned") = Some(gate);
        pause
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn take_unarchive_move_pause(&self) -> Option<testing::HardLinkMoveGate> {
        self.unarchive_move_pause
            .lock()
            .expect("unarchive_move_pause poisoned")
            .take()
    }

    /// Current effective post-turn idle grace for ACP session `id`.
    pub(crate) fn effective_idle_grace(&self, id: &str) -> Option<Duration> {
        self.idle_exit_override.effective_grace(&self.host.paths, Source::Acp, id)
    }

    /// Process-level `DROPPEN_RESIDENT_IDLE_MS` override, if any.
    pub(crate) fn idle_env_override(&self) -> Option<Option<Duration>> {
        self.idle_exit_override.get()
    }

    /// Effective startup child-block fallback ceiling (N3).
    pub(crate) fn child_block_max_hold(&self) -> Option<Duration> {
        #[cfg(test)]
        {
            let value = *self.child_block_cap_override.lock().expect("child_block_cap_override poisoned");
            if let Some(cap) = value {
                return cap;
            }
        }
        droppen_provider::idle_exit::child_block_max_hold()
    }

    #[cfg(test)]
    pub(crate) fn set_idle_override(&self, value: Option<Option<Duration>>) {
        self.idle_exit_override.set(value);
    }

    #[cfg(test)]
    pub(crate) fn set_child_block_cap_override(&self, value: Option<Option<Duration>>) {
        *self.child_block_cap_override.lock().expect("child_block_cap_override poisoned") = value;
    }

    #[cfg(test)]
    pub(crate) fn pause_next_offline_start(&self) -> lifecycle::PauseControl {
        self.offline_test_hooks.pause_next_start()
    }

    #[cfg(test)]
    pub(crate) fn pause_next_offline_open(&self) -> lifecycle::PauseControl {
        self.offline_test_hooks.pause_next_open()
    }

    #[cfg(test)]
    pub(crate) fn pause_next_offline_append(&self) -> lifecycle::PauseControl {
        self.offline_test_hooks.pause_next_append()
    }

    #[cfg(test)]
    pub(crate) fn pause_next_send_before_gate(&self) -> lifecycle::PauseControl {
        self.offline_test_hooks.pause_next_send_before_gate()
    }

    #[cfg(test)]
    pub(crate) fn pause_next_reopen_before_transcript(&self) -> lifecycle::PauseControl {
        self.offline_test_hooks.pause_next_reopen_before_transcript()
    }

    #[cfg(test)]
    pub(crate) fn watch_next_archive_wait(&self) -> tokio::sync::oneshot::Receiver<()> {
        self.offline_test_hooks.watch_next_archive_wait()
    }

    pub(crate) fn acp_handle(&self, id: &str) -> Option<Handle> {
        self.acp_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.host.key_of(Source::Acp, id))
            .cloned()
    }
}

/// An ACP agent's process is never journalled, so no run of one is adopted:
/// it dies with the server that started it.
impl ProviderRuns for AcpRuns {
    fn source(&self) -> Source {
        Source::Acp
    }

    fn host(&self) -> &Arc<RunHost> {
        &self.host
    }

    fn add_to(&self, states: &mut DriverStatesBuilder) {
        self.acp_driver_states(states);
    }

    fn cli_name(&self) -> &'static str {
        "the ACP agent"
    }

    fn permission_holders(&self) -> Vec<String> {
        self.acp_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|(key, handle)| handle.alive().then(|| key.rsplit('/').next().map(str::to_owned)).flatten())
            .collect()
    }
}

impl Provider for Acp {
    fn source(&self) -> Source {
        Source::Acp
    }

    /// Tool permission requests (`session/request_permission`) are held open
    /// for the user to approve or reject on any connected device. A schedule
    /// may start its sessions; instant chats may not.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            permissions: true,
            schedules: true,
            ..Capabilities::default()
        }
    }

    fn run(&self) -> &dyn Run {
        self
    }

    fn runs(&self) -> Arc<dyn ProviderRuns> {
        self.runs.clone()
    }

    fn models(&self) -> &dyn droppen_provider::models::Models {
        &self.models
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn purge_archived<'a>(
        &'a self,
        gate: &'a SpawnGate,
        paths: &'a droppen_instance::paths::Paths,
        cutoff_ms: i64,
    ) -> BoxFuture<'a, droppen_sessions::Purged> {
        Box::pin(async move {
            let skip = |id: &str| droppen_provider::has_work_in_flight(self.resident(id).as_ref());
            crate::sessions::purge_archived(gate, paths, cutoff_ms, &skip).await
        })
    }
}

impl Run for Acp {
    /// Reopened where it ran, whatever `cwd` says: see `acp_send`.
    fn send<'a>(&'a self, gate: &'a SpawnGate, to: SendTo<'a>) -> BoxFuture<'a, Result<Sent, InjectError>> {
        Box::pin(self.runs.acp_send(gate, to.id, to.text, to.options))
    }

    /// The id is this server's own and the transcript it is kept in is this
    /// instance's, so there is no ownership to record.
    fn start<'a>(&'a self, gate: &'a SpawnGate, at: StartAt<'a>) -> BoxFuture<'a, Result<String, InjectError>> {
        Box::pin(async move {
            let agent = at
                .options
                .acp_agent
                .as_deref()
                .ok_or_else(|| InjectError::message("a new ACP session needs the agent it runs on"))?;
            self.runs.acp_start(gate, agent, at.cwd, at.text, at.options).await
        })
    }

    /// The agent process's own state: ACP runs are not journalled, so the runs
    /// map holds none of them.
    fn injection(&self, id: &str) -> Option<Injection> {
        self.runs.acp_handle(id).and_then(|handle| handle.injection())
    }

    fn resident(&self, id: &str) -> Option<ResidentState> {
        self.runs.acp_handle(id).filter(|h| h.visible()).map(|h| h.state())
    }

    /// Busy while the agent process holds work for the session: a turn under
    /// way, a message queued, or background work.
    fn schedule_busy(&self, id: &str) -> Option<&'static str> {
        self.resident(id)
            .filter(|state| droppen_provider::has_work_in_flight(Some(state)))
            .map(|_| "previous ACP agent run is still in progress")
    }

    // The agent id becomes a path segment, the agent's transcript directory
    // (`sessions::store(paths).agent_dir`), so it is held to `valid_agent_id` before
    // it is looked up; then it has to name a configured agent.
    fn check_start(&self, acp_agent: Option<&str>) -> Result<(), ApiError> {
        match acp_agent {
            None => Err(ApiError::bad_request("an ACP session needs acpAgent: the agent it runs on")),
            Some(id) if !crate::sessions::valid_agent_id(id) => Err(ApiError::bad_request(format!("invalid ACP agent id: {id}"))),
            Some(id) if AcpAgentRegistry::of(&self.runs.host.paths).get(id).is_none() => {
                Err(ApiError::bad_request(format!("no ACP agent \"{id}\" is configured")))
            }
            Some(_) => Ok(()),
        }
    }

    // A session whose agent was removed cannot be continued.
    fn send_block(&self, summary: &SessionSummary) -> Option<String> {
        AcpAgentRegistry::of(&self.runs.host.paths).send_block(summary)
    }

    fn drop_queued<'a>(&'a self, id: &'a str, qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        Box::pin(self.runs.acp_queue_action(id, qid, false))
    }

    fn steer_queued<'a>(&'a self, id: &'a str, qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        Box::pin(self.runs.acp_queue_action(id, qid, true))
    }

    /// The agent process, when one is running: an ACP session has no run
    /// outside it.
    fn interrupt(&self, id: &str) -> bool {
        self.runs.acp_handle(id).filter(Handle::alive).is_some_and(|handle| handle.interrupt())
    }

    fn respond_permission<'a>(
        &'a self,
        id: &'a str,
        request_id: &'a str,
        reply: PermissionReply,
        by: Option<String>,
    ) -> BoxFuture<'a, PermissionOutcome> {
        Box::pin(self.runs.acp_respond_permission(id, request_id, reply, by))
    }

    /// When no process is running and the user explicitly picks a permission
    /// mode, records the change in the transcript so the UI reflects the
    /// current mode immediately (including leaving `yolo`).
    fn permission_picked(&self, id: &str, permission: &str) {
        if self.runs.acp_handle(id).is_some_and(|handle| handle.alive()) {
            return;
        }
        let ticket = self.runs.offline_permissions.begin(id);
        let runs = self.runs.clone();
        let permission = permission.to_string();
        tokio::spawn(async move {
            #[cfg(test)]
            let _done = runs.offline_test_hooks.wait_start().await;
            runs.apply_offline_permission_change(ticket, &permission).await;
        });
    }

    // The transcript moves out of the agent's list (`archive_acp`).
    fn archive<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<droppen_provider::ArchiveCleanup, String>> {
        Box::pin(async move {
            self.runs
                .archive_acp(gate, id)
                .await
                .map(|()| droppen_provider::ArchiveCleanup::default())
                .map_err(|error| error.to_string())
        })
    }

    // Move the transcript back out of the agent's `archived/` directory (`unarchive_acp`).
    fn unarchive<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.runs.unarchive_acp(gate, id).await.map_err(|error| error.to_string()) })
    }

    // The sessions of the agents whose extra MCP servers changed get them
    // anew ([`AcpRuns::refresh_mcp_of`]); no message is refused for it.
    fn renew_extra_mcp<'a>(&'a self, gate: &'a SpawnGate, agents: &'a [String]) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _permit = gate.permit().await;
            self.runs
                .refresh_mcp_of(|handle| agents.is_empty() || agents.iter().any(|agent| handle.runs_on(agent)));
        })
    }
}

#[cfg(test)]
mod tests;
