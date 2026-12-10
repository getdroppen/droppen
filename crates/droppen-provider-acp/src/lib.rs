//! Agents driven over the Agent Client Protocol: one agent process per
//! session, spoken to over stdio.
//!
//! [ACP](https://agentclientprotocol.com) is JSON-RPC 2.0, one message per
//! line. This server is its client half ([`conn`] for the wire, [`crate::protocol`]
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
mod mcp;
pub mod models;
pub use droppen_acp::protocol;
pub mod sessions;
mod spawn;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;

use droppen_acp::launch::StartedAcp;
use droppen_acp::mcp::McpNoticeTracker;
use droppen_acp::option_cache::{Offered, OptionCache};
use droppen_acp::store::{archive_file, unarchive_file};
use droppen_acp::{acp_base_env, conn};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_provider::common::{new_uuid, session_workdir, QueueOutcome, ResidentState};
use droppen_provider::{AccountChoice, Capabilities, DriverStatesBuilder, InjectError, InjectionRegistry, PermissionOutcome, PermissionReply, Placement, Provider, ProviderRuns, Run, RunHost, SendOptions, SendTo, Sent, SpawnDecoration, SpawnGate, SpawnPermit, StartAt};
use futures_util::future::BoxFuture;
use crate::protocol::{category, option_for, ConfigOption, InitializeResponse, SessionModes};
use crate::agents::{AcpAgent, AcpAgentRegistry, AcpCheck, AcpCheckState};
use crate::sessions::{read_header, store as acp_store, Record};
use droppen_sessions::{Injection, SessionSummary, Source};
use droppen_http::error::ApiError;
use droppen_acp::runtime::Transcript;
pub(crate) use driver::Handle;
use driver::{Cmd, Delivery, Driver, Message, State};
use crate::sessions::Translator;
use tokio::sync::mpsc;

/// How long an agent may take to start and open a session.
///
/// Generous: `initialize` may import a whole framework and its plugins (an
/// agent may be a Python program), and `session/load` reads and replays the
/// whole history.
const START_TIMEOUT: Duration = Duration::from_secs(120);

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
/// ([`Offered::found_nothing`]): long enough that picks made of it in a row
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

fn message(text: &str, options: &SendOptions) -> Message {
    let picked = |value: &Option<String>| value.as_deref().map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned);
    Message {
        id: options.message_id.clone().unwrap_or_else(new_uuid),
        text: text.to_string(),
        images: options.images.clone(),
        files: options.files.clone(),
        model: picked(&options.model),
        effort: picked(&options.effort),
        permission: picked(&options.permission),
    }
}

/// Refuse what an ACP session cannot do differently per message.
///
/// An ACP agent has no accounts here and cannot run instant chats; a request
/// that asks for either is refused rather than quietly run on something else.
/// Its model, effort and permission mode are its own configuration options (or
/// legacy session modes), checked against what it publishes ([`check_choice`]).
fn check_options(agent: &AcpAgent, options: &SendOptions) -> Result<(), InjectError> {
    let name = &agent.name;
    if options.account.named().is_some() || matches!(options.account, AccountChoice::Rule(_)) {
        return Err(InjectError::message(format!(
            "{name} runs on its own configuration; there is no account to choose"
        )));
    }
    if options.chat {
        return Err(InjectError::message(format!(
            "instant chats run on Claude Code, Codex or an API provider, not {name}"
        )));
    }
    Ok(())
}

/// Refuse a model, effort or permission mode the agent does not offer, when
/// what it offers is known; with nothing known yet, the agent itself answers
/// when it is set. A refusal names what the agent does offer.
///
/// When a message is switching to a different model, the new model may publish
/// a different `thought_level` ladder (or omit it altogether): `effort` is
/// checked against that model's own ladder where the agent publishes one
/// ([`check_switched_effort`]), and otherwise by [`Driver::configure`] once the
/// model switch completes.
fn check_choice(
    agent: &AcpAgent,
    offered: &[ConfigOption],
    modes: Option<&SessionModes>,
    model: Option<&str>,
    effort: Option<&str>,
    permission: Option<&str>,
) -> Result<(), InjectError> {
    if offered.is_empty() && modes.is_none() {
        return Ok(());
    }
    let model_option = option_for(offered, category::MODEL);
    let switching_model = match (model, model_option) {
        (Some(_), None) => {
            return Err(InjectError::message(format!("{} offers no model to choose", agent.name)));
        }
        (Some(wanted), Some(option)) => {
            if !option.accepts(wanted) {
                return Err(InjectError::message(format!(
                    "{} has no model \"{wanted}\"; it offers {}",
                    agent.name,
                    offered_values(option)
                )));
            }
            option.current_value.as_deref() != Some(wanted)
        }
        (None, _) => false,
    };
    if !switching_model {
        if let Some(wanted) = effort {
            match option_for(offered, category::THOUGHT_LEVEL) {
                None => return Err(InjectError::message(format!("{} offers no effort to choose", agent.name))),
                Some(option) if !option.accepts(wanted) => {
                    return Err(InjectError::message(format!(
                        "{} has no effort \"{wanted}\"{}; it offers {}",
                        agent.name,
                        for_model(model_option.and_then(|option| option.current_value.as_deref())),
                        offered_values(option)
                    )));
                }
                Some(_) => {}
            }
        }
    }
    if let Some(wanted) = permission {
        if let Some(option) = option_for(offered, category::MODE) {
            if !option.accepts(wanted) {
                return Err(InjectError::message(format!(
                    "{} has no permission mode \"{wanted}\"; it offers {}",
                    agent.name,
                    offered_values(option)
                )));
            }
        } else if let Some(modes) = modes {
            if !modes.accepts(wanted) {
                return Err(InjectError::message(format!(
                    "{} has no permission mode \"{wanted}\"; it offers {}",
                    agent.name,
                    offered_list(modes.available_modes.iter().map(|mode| mode.id.as_str()))
                )));
            }
        } else {
            return Err(InjectError::message(format!(
                "{} offers no permission mode to choose",
                agent.name
            )));
        }
    }
    Ok(())
}

/// Refuse an effort the model a message switches to does not take, where the
/// agent publishes that model's own ladder ([`models::Ladders`]): checked
/// before anything starts rather than after the switch. A model the agent
/// publishes no ladder for is left to [`Driver::configure`].
fn check_switched_effort(
    agent: &AcpAgent,
    offered: &[ConfigOption],
    available_models: &[String],
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(), InjectError> {
    let (Some(model), Some(effort)) = (model, effort) else {
        return Ok(());
    };
    let current = option_for(offered, category::MODEL).and_then(|option| option.current_value.as_deref());
    if current == Some(model) {
        return Ok(());
    }
    let ladder = models::Ladders::new(offered, available_models, |_| true).of(model);
    if !ladder.own || ladder.efforts.iter().any(|rung| rung == effort) {
        return Ok(());
    }
    Err(InjectError::message(no_effort(&agent.name, effort, model, &ladder.efforts)))
}

/// The refusal of `effort` on `model`, which takes `efforts`.
fn no_effort(name: &str, effort: &str, model: &str, efforts: &[String]) -> String {
    if efforts.is_empty() {
        format!("{name} has no effort \"{effort}\" for \"{model}\": that model takes no effort")
    } else {
        format!(
            "{name} has no effort \"{effort}\" for \"{model}\"; it offers {}",
            offered_list(efforts.iter().map(String::as_str))
        )
    }
}

/// What `option` may be set to, as a refusal names it.
fn offered_values(option: &ConfigOption) -> String {
    offered_list(option.values().into_iter().map(|value| value.value.as_str()))
}

/// `values`, as a refusal names them: quoted, in the order offered.
fn offered_list<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    let quoted: Vec<String> = values.into_iter().map(|value| format!("\"{value}\"")).collect();
    if quoted.is_empty() {
        "nothing".to_string()
    } else {
        quoted.join(", ")
    }
}

/// ` for "<model>"`, when the model is known.
fn for_model(model: Option<&str>) -> String {
    model.map(|model| format!(" for \"{model}\"")).unwrap_or_default()
}

/// Validate `(model, effort, permission)` against what `agent` offers,
/// including per-model effort ladders ([`check_switched_effort`]) and the
/// `known && empty` refusal when a probe proved the agent offers nothing.
#[allow(clippy::too_many_arguments)]
fn check_pick_values(
    agent: &AcpAgent,
    offered: &[ConfigOption],
    available_models: &[String],
    modes: Option<&SessionModes>,
    known: bool,
    model: Option<&str>,
    effort: Option<&str>,
    permission: Option<&str>,
) -> Result<(), InjectError> {
    check_choice(agent, offered, modes, model, effort, permission)
        .and_then(|()| {
            if !known || !offered.is_empty() || modes.is_some() {
                return Ok(());
            }
            let what = match (model, effort, permission) {
                (Some(_), _, _) => "model",
                (None, Some(_), _) => "effort",
                (None, None, Some(_)) => "permission mode",
                (None, None, None) => return Ok(()),
            };
            Err(InjectError::message(format!("{} offers no {what} to choose", agent.name)))
        })
        .and_then(|()| check_switched_effort(agent, offered, available_models, model, effort))
}

/// Whether `picks` carries any setting that a cold reopen would need the
/// agent's offered options to validate before sending.
fn has_cold_picks(picks: &droppen_provider::Picks, chat: bool) -> bool {
    fn non_empty(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim).filter(|v| !v.is_empty())
    }
    let has_model = non_empty(&picks.model).is_some();
    let has_effort = non_empty(&picks.effort).is_some();
    let has_mode = !chat && non_empty(&picks.permission).is_some();
    has_model || has_effort || has_mode
}

/// Fill settings left open on a cold ACP reopen from the session's persisted
/// picks, validating every candidate against the target model's own ladder
/// ([`check_choice`] + [`check_switched_effort`], never clamping).
///
/// Restores explicitly persisted dangerous modes (such as `yolo`, when
/// advertised by the agent). Any stored pick that can no longer be applied is
/// skipped and returned as a user-visible notice for the session transcript (#770 N7).
/// Outcome of applying stored composer picks to a cold ACP reopen (N6).
#[derive(Debug, Default)]
struct ColdPickOutcome {
    notices: Vec<String>,
    skipped_model: bool,
    skipped_effort: bool,
    skipped_permission: bool,
}

#[allow(clippy::too_many_arguments)]
fn apply_cold_picks(
    agent: &AcpAgent,
    offered: &[ConfigOption],
    available_models: &[String],
    modes: Option<&SessionModes>,
    known: bool,
    picks: &droppen_provider::Picks,
    chat: bool,
    message: &mut Message,
) -> ColdPickOutcome {
    fn pick(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim).filter(|value| !value.is_empty())
    }
    let safe_label = |value: &str| -> String {
        let stripped = agent.without_values(value);
        if stripped != value || value.chars().count() > crate::agents::MAX_AGENT_WORD {
            "[redacted]".to_string()
        } else {
            value.to_string()
        }
    };
    let mut outcome = ColdPickOutcome::default();
    if message.model.is_none() {
        if let Some(model) = pick(&picks.model) {
            match check_pick_values(agent, offered, available_models, modes, known, Some(model), None, None) {
                Ok(()) => message.model = Some(model.to_owned()),
                Err(reason) => {
                    let label = safe_label(model);
                    tracing::warn!(
                        agent = %agent.id,
                        model = %label,
                        %reason,
                        "skipping stored ACP model on cold resume because the agent no longer advertises it"
                    );
                    outcome.skipped_model = true;
                    outcome.notices.push(format!(
                        "Skipped saved model \"{label}\" on resume because {} no longer offers it.",
                        agent.name
                    ));
                }
            }
        }
    }
    if message.effort.is_none() {
        if let Some(effort) = pick(&picks.effort) {
            match check_pick_values(
                agent,
                offered,
                available_models,
                modes,
                known,
                message.model.as_deref(),
                Some(effort),
                None,
            ) {
                Ok(()) => message.effort = Some(effort.to_owned()),
                Err(reason) => {
                    let label = safe_label(effort);
                    tracing::warn!(
                        agent = %agent.id,
                        effort = %label,
                        model = ?message.model,
                        %reason,
                        "skipping stored ACP effort on cold resume because it is invalid for the target model"
                    );
                    outcome.skipped_effort = true;
                    outcome.notices.push(format!(
                        "Skipped saved effort \"{label}\" on resume because {} does not support it for the active model.",
                        agent.name
                    ));
                }
            }
        }
    }
    if !chat && message.permission.is_none() {
        if let Some(permission) = pick(&picks.permission) {
            match check_pick_values(agent, offered, available_models, modes, known, None, None, Some(permission)) {
                Ok(()) => message.permission = Some(permission.to_owned()),
                Err(reason) => {
                    let label = safe_label(permission);
                    tracing::warn!(
                        agent = %agent.id,
                        permission = %label,
                        %reason,
                        "skipping stored ACP permission on cold resume because the agent no longer advertises it"
                    );
                    outcome.skipped_permission = true;
                    outcome.notices.push(format!(
                        "Skipped saved permission mode \"{label}\" on resume because {} no longer offers it.",
                        agent.name
                    ));
                }
            }
        }
    }
    outcome
}
/// A session whose agent is being started, outside the spawn gate. Its handle
/// is in the map already, with the first message on its way, so the session
/// is busy — it is not removed, archived or started twice — and a message
/// sent to it meanwhile queues behind the first.
///
/// Dropped before [`AcpRuns::acp_attach`] took it — the start
/// failed, or its request was given up on — it takes its handle out again and
/// puts back the one it replaced, and says so to the session's feed and the
/// list; the messages on their way are dropped, and their senders told the
/// agent exited before it took them.
struct Starting<'a> {
    runs: &'a AcpRuns,
    /// The session's id.
    id: String,
    handle: Handle,
    rx: Option<mpsc::UnboundedReceiver<Cmd>>,
    replaced: Option<Handle>,
}

impl Drop for Starting<'_> {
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
    /// Test-only override for the startup child-block ceiling (N3).
    #[cfg(test)]
    child_block_cap_override: Mutex<Option<Option<Duration>>>,
    /// Test-only override for how long one try at opening a session with its
    /// extra MCP servers may take ([`AcpRuns::open_try`]).
    #[cfg(test)]
    open_try_override: Mutex<Option<Duration>>,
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
            #[cfg(test)]
            child_block_cap_override: Mutex::new(None),
            #[cfg(test)]
            open_try_override: Mutex::new(None),
        })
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
        *self
            .child_block_cap_override
            .lock()
            .expect("child_block_cap_override poisoned") = value;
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
            .filter_map(|(key, handle)| {
                handle
                    .alive()
                    .then(|| key.rsplit('/').next().map(str::to_owned))
                    .flatten()
            })
            .collect()
    }
}

impl Provider for Acp {
    fn source(&self) -> Source {
        Source::Acp
    }

    /// Tool permission requests (`session/request_permission`) are held open
    /// for the user to approve or reject on any connected device. Its sessions
    /// are conversations only: no instant chats, and no scheduled tasks.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            permissions: true,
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

    fn purge_archived<'a>(&'a self, paths: &'a droppen_instance::paths::Paths, cutoff_ms: i64) -> BoxFuture<'a, droppen_sessions::Purged> {
        Box::pin(async move {
            let skip = |id: &str| droppen_provider::has_work_in_flight(self.resident(id).as_ref());
            crate::sessions::purge_archived(paths, cutoff_ms, &skip).await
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

    /// Never asked: a schedule cannot start an ACP session, so no task's
    /// previous session is one.
    fn schedule_busy(&self, _id: &str) -> Option<&'static str> {
        None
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

    fn respond_permission<'a>(&'a self, id: &'a str, request_id: &'a str, reply: PermissionReply, by: Option<String>) -> BoxFuture<'a, PermissionOutcome> {
        Box::pin(self.runs.acp_respond_permission(id, request_id, reply, by))
    }

    /// When no process is running and the user explicitly picks a permission
    /// mode, records the change in the transcript so the UI reflects the
    /// current mode immediately (including leaving `yolo`).
    fn permission_picked(&self, id: &str, permission: &str) {
        if self.runs.acp_handle(id).is_some_and(|handle| handle.alive()) {
            return;
        }
        let runs = self.runs.clone();
        let id = id.to_string();
        let permission = permission.to_string();
        tokio::spawn(async move {
            runs.record_offline_permission_change(&id, Some(&permission)).await;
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

impl AcpRuns {
    /// ACP's part of the session list's snapshot ([`ProviderRuns::add_to`]): the agent processes
    /// the list is to show, and the state of every one's run.
    pub(crate) fn acp_driver_states(&self, states: &mut DriverStatesBuilder) {
        // Already keyed `key_of`, so the keys go in as they are.
        let acp: Vec<(String, Handle)> = self.acp_servers.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(key, h)| (key.clone(), h.clone())).collect();
        for (key, handle) in acp.iter().filter(|(_, h)| h.visible()) {
            states.resident(key.clone(), handle.info());
        }
        for (key, handle) in acp {
            if let Some(injection) = handle.injection() {
                states.run(key, injection);
            }
        }
    }

    /// The configuration options `agent` offers, for the composer: the model
    /// list and the effort ladder.
    ///
    /// Remembered per agent id once read — from a probe, or from a session the
    /// agent created since — and forgotten when its settings change. Only a
    /// fresh session's options are remembered: their current values are the
    /// agent's defaults, which a switched session's are not. With
    /// nothing remembered, a probe opens a session in a scratch directory,
    /// reads its options and closes it, so it leaves no conversation behind.
    pub(crate) async fn acp_options(self: &Arc<Self>, agent: &AcpAgent) -> Result<Offered, InjectError> {
        self.acp_options
            .get_or_probe(&agent.id, || async {
                let scratch = scratch("probe").map_err(|error| InjectError::Internal(error.to_string()))?;
                self.probe(agent, &scratch).await
            })
            .await
    }

    fn remembered(&self, agent: &str) -> Option<Offered> {
        self.acp_options.get(agent)
    }

    async fn probe(&self, agent: &AcpAgent, scratch: &ScratchDir) -> Result<Offered, InjectError> {
        let started = spawn::start_scratch(agent, scratch, &self.host.paths).await?;
        #[cfg(test)]
        self.host.step("agent probed", Source::Acp, None);
        started
            .probe_options(
                scratch.path(),
                START_TIMEOUT,
                Duration::from_secs(10),
                &agent.name,
                |s| self.redact_acp(agent, s),
            )
            .await
    }

    /// What the agent `agent` offers, as a fresh session reports it.
    pub(crate) fn remember_acp_options(
        &self,
        agent: &str,
        options: &[ConfigOption],
        available_models: &[String],
        modes: Option<&SessionModes>,
    ) {
        self.acp_options.remember(agent, options, available_models, modes);
    }

    /// Forget what the agent `agent` offers: its settings changed, so the next
    /// start may run a different configuration.
    pub(crate) fn forget_acp_options(&self, agent: &str) {
        self.acp_options.forget(agent);
    }

    /// What the agent `agent` last offered: its options, its models' own
    /// ladders and its legacy modes; `None` when that is not known.
    fn offered(&self, agent: &str) -> Option<Offered> {
        self.remembered(agent)
    }

    /// Ask the agent `agent` what it offers before `message`'s pick of a model,
    /// an effort or a permission mode is checked, when nothing it offers is
    /// remembered: otherwise a pick on an agent nobody has asked since this
    /// server started goes unchecked until the turn, after the session exists,
    /// and the start that made it has already been answered as accepted. Not
    /// under the spawn gate, as no probe is; an agent that cannot be asked
    /// cannot run the session either, and its start is refused with why.
    ///
    /// Returns `Ok(true)` when persisted cold picks may be applied, or
    /// `Ok(false)` when the send carried **no** explicit picks, probed only
    /// because persisted cold picks exist, and the probe failed — in that case
    /// a warning is logged and the session still starts normally without
    /// applying unchecked stored picks.
    ///
    /// Not for a message to the session `session` while a process runs it
    /// that knows its options: they are what it is checked against, and a
    /// probe that failed would keep a working session from being sent to.
    async fn learn_offer(
        self: &Arc<Self>,
        agent: &str,
        session: Option<&str>,
        message: &Message,
        cold_picks: Option<(&droppen_provider::Picks, bool)>,
    ) -> Result<bool, InjectError> {
        let running = session.and_then(|id| self.acp_handle(id)).filter(|handle| handle.takes_messages());
        if running.as_ref().is_some_and(|handle| handle.knows_options()) {
            return Ok(true);
        }
        let explicit_picks = message.model.is_some() || message.effort.is_some() || message.permission.is_some();
        let stored_picks = running.is_none() && cold_picks.is_some_and(|(picks, chat)| has_cold_picks(picks, chat));
        if (!explicit_picks && !stored_picks) || self.remembered(agent).is_some() {
            return Ok(true);
        }
        // One that is not configured is refused under the gate, as before.
        let Some(agent_cfg) = AcpAgentRegistry::of(&self.host.paths).get(agent) else {
            return Ok(true);
        };
        match self.acp_options(&agent_cfg).await {
            Ok(_) => Ok(true),
            Err(error) if !explicit_picks => {
                tracing::warn!(
                    agent = %agent_cfg.id,
                    session = session.unwrap_or(""),
                    %error,
                    "ACP option probe failed during cold reopen with stored-only picks; skipping stored picks and starting normally"
                );
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Refuse `message`'s picks that the agent does not offer
    /// ([`check_choice`], [`check_switched_effort`]), saying what it does as
    /// the model list shows it ([`AcpRuns::acp_id_shown`]): with anything that
    /// looks like a credential taken out, but not the agent's own variables'
    /// values, which often name its model.
    ///
    /// `known` says what it offers was asked: then offering nothing is no
    /// longer "not known yet", which [`check_choice`] lets through, and every
    /// pick is refused.
    fn check_picks(
        &self,
        agent: &AcpAgent,
        offered: &[ConfigOption],
        available_models: &[String],
        modes: Option<&SessionModes>,
        known: bool,
        message: &Message,
    ) -> Result<(), InjectError> {
        check_pick_values(
            agent,
            offered,
            available_models,
            modes,
            known,
            message.model.as_deref(),
            message.effort.as_deref(),
            message.permission.as_deref(),
        )
        .map_err(|refused| {
            let said = self.host.redact(&refused.to_string());
            InjectError::message(droppen_base::text::clip(&said, crate::agents::MAX_CHECK_ERROR))
        })
    }

    /// The model and effort the new session `id` of `agent`, started with
    /// `model` and `effort`, runs on: what the session reports once its first
    /// message set them ([`AcpRuns::acp_running_on`]) — a rung the agent moved
    /// to itself on a switch included. Until then, as what the agent offers
    /// says ([`Ladders`]): what was picked, and for what was not, the agent's
    /// own default — its fresh session's model, and the rung that model
    /// starts on. `None` where the agent does not say.
    ///
    /// [`Ladders`]: models::Ladders
    pub(crate) async fn acp_started_on(
        self: &Arc<Self>,
        agent: &AcpAgent,
        id: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> droppen_provider::models::StartedOn {
        // What the agent is remembered to offer, without asking it: the start
        // just checked its picks against that, and asking now could take far
        // longer than the wait it is bounded by. Nothing remembered answers
        // with what was picked.
        let offered = self.remembered(&agent.id);
        // An agent that offers nothing has no options to wait for.
        if offered.as_ref().is_none_or(|offered| !offered.is_empty()) {
            if let Some(running) = self.acp_running_on(id).await {
                return running;
            }
        }
        let picked = |value: Option<&str>| value.map(str::to_owned);
        let Some(offered) = offered else {
            return droppen_provider::models::StartedOn::picked(model, effort);
        };
        let default_model = option_for(&offered.options, category::MODEL)
            .and_then(|option| option.current_value.clone())
            .filter(|value| self.acp_id_shown(value));
        let model = picked(model).or(default_model);
        // Nothing sets an effort nobody picked: the session keeps the rung it
        // stands on, where its model takes that rung.
        let effort = picked(effort).or_else(|| match model.as_deref() {
            Some(model) => models::Ladders::new(&offered.options, &offered.available_models, |value| self.acp_id_shown(value)).of(model).default,
            None => option_for(&offered.options, category::THOUGHT_LEVEL)
                .and_then(|option| option.current_value.clone())
                .filter(|value| self.acp_id_shown(value)),
        });
        droppen_provider::models::StartedOn {
            model,
            effort,
            confirmed: false,
            model_confirmed: false,
        }
    }

    /// The model and effort the session `id` reports once its first message
    /// set them ([`Driver::configure`]): its options as its turn started, or
    /// as the message failed. Waited for at most [`RUNNING_ON_WAIT`]; `None`
    /// when they were not set by then, or no process runs it — or another
    /// does by then. Only a process that has started a turn of its own set
    /// them: a handle that carries a turn's end may carry the last process's
    /// ([`Handle::new`]), with options nothing set yet.
    async fn acp_running_on(&self, id: &str) -> Option<droppen_provider::models::StartedOn> {
        let deadline = tokio::time::Instant::now() + RUNNING_ON_WAIT;
        let process = self.acp_handle(id)?.shared();
        loop {
            let handle = self.acp_handle(id).filter(|handle| handle.shares(&process))?;
            if handle.turns() > 0 {
                let options = handle.options();
                let current = |category: &str| {
                    option_for(&options, category)
                        .and_then(|option| option.current_value.clone())
                        .filter(|value| self.acp_id_shown(value))
                };
                return Some(droppen_provider::models::StartedOn::reported(current(category::MODEL), current(category::THOUGHT_LEVEL)));
            }
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Whether an id an agent gave — a model, an effort — can be shown and
    /// sent back as it is: no longer than a name, and nothing in it that
    /// [`droppen_provider::RunHost::redact`] would take out. The agent's own variables'
    /// values are not looked for: they are often what names its model.
    pub(crate) fn acp_id_shown(&self, id: &str) -> bool {
        id.chars().count() <= crate::agents::MAX_AGENT_WORD && self.host.redact(id) == id
    }

    /// What `agent` said, fit to be stored and shown: [`droppen_provider::RunHost::redact`],
    /// after its own variables' values are taken out — they are what an API
    /// key looks like — and then cut to a few KB, as a session's error, its
    /// transcript and a push notification carry it.
    pub(crate) fn redact_acp(&self, agent: &AcpAgent, text: &str) -> String {
        droppen_base::text::clip(&self.host.redact(&agent.without_values(text)), crate::agents::MAX_CHECK_ERROR)
    }

    /// Whether a turn of the agent `agent` is running, in any of its sessions,
    /// or a message is waiting for one.
    fn acp_agent_busy(&self, agent: &str) -> bool {
        self.acp_servers.lock().unwrap_or_else(|e| e.into_inner()).values().any(|handle| handle.runs_on(agent) && handle.busy())
    }

    /// Remove the configured agent `agent` unless a turn of it is running or a
    /// message is waiting for one, which is the `Err`; `Ok(false)` when it was
    /// gone already. Its sessions stay.
    ///
    /// Under the spawn gate, which a start or a send holds from reading its
    /// agent until its message is handed over: no turn starts between the
    /// look and the removal, and none starts on the agent after it.
    pub(crate) async fn remove_acp_agent(&self, gate: &SpawnGate, agent: &AcpAgent) -> Result<bool, String> {
        let _permit = gate.permit().await;
        if self.acp_agent_busy(&agent.id) {
            return Err(format!(
                "{} is running a turn or has a message waiting; stop it, or let it finish, then remove the agent",
                agent.name
            ));
        }
        let removed = AcpAgentRegistry::of(&self.host.paths).remove(&agent.id);
        // An agent configured again under this id is another program, maybe:
        // its sessions start it afresh, and what it offers is asked again.
        self.renew_acp_processes(&agent.id);
        self.forget_acp_options(&agent.id);
        Ok(removed)
    }

    /// Apply `patch` to the agent `id` (adding it when there is none), under
    /// the spawn gate. When its command line or environment changed, its
    /// sessions' processes are renewed ([`AcpRuns::renew_acp_processes`]):
    /// a rotated key, say, reaches every session's next process.
    pub(crate) async fn reconfigure_acp_agent(&self, gate: &SpawnGate, id: &str, patch: &crate::agents::AcpAgentUpdate) -> Result<AcpAgent, String> {
        let _permit = gate.permit().await;
        let agents = AcpAgentRegistry::of(&self.host.paths);
        let before = agents.get(id);
        let after = agents.update(id, patch)?;
        if before.is_none_or(|before| !before.launches_like(&after)) {
            self.renew_acp_processes(id);
        }
        // Another executable or environment may offer other models.
        self.forget_acp_options(id);
        Ok(after)
    }

    /// End the processes `agent`'s sessions run in, so each one's next message
    /// starts the agent as it is configured now. One with nothing to do is
    /// stopped now; one with a turn running, or messages waiting, ends when
    /// they are done. Under the spawn gate, so no message is handed to a
    /// process in between ([`Handle::takes_messages`]).
    fn renew_acp_processes(&self, agent: &str) {
        self.renew_processes_of(|handle| handle.runs_on(agent));
    }

    /// [`AcpRuns::renew_acp_processes`], for the sessions `which` picks.
    fn renew_processes_of(&self, which: impl Fn(&Handle) -> bool) {
        for handle in self.acp_servers.lock().unwrap_or_else(|e| e.into_inner()).values() {
            if which(handle) && handle.alive() {
                handle.retire();
                if !handle.busy() {
                    // Answered once it is gone; nothing waits for that.
                    let _ = handle.request_stop();
                }
            }
        }
    }

    /// Check `agent`: find its executable on its own `PATH`, start it in a
    /// scratch directory, send `initialize`, read the answer, and stop it.
    /// Nothing reaches a model, and no session is opened.
    ///
    /// Bounded: `initialize` gets [`CHECK_TIMEOUT`], what the agent wrote to
    /// stderr is its last few lines, and the error is cut to a few KB. What it
    /// says is redacted ([`AcpRuns::redact_acp`]).
    pub(crate) async fn check_acp_agent(&self, agent: &AcpAgent) -> AcpCheck {
        self.check_acp_agent_within(agent, CHECK_TIMEOUT).await
    }

    /// [`AcpRuns::check_acp_agent`], waiting `patience` for the answer.
    async fn check_acp_agent_within(&self, agent: &AcpAgent, patience: Duration) -> AcpCheck {
        let env = agent.environment(acp_base_env(&self.host.paths.home));
        let searched = format!("PATH={}", env.get("PATH").map(String::as_str).unwrap_or(""));
        let redact = |text: &str| self.redact_acp(agent, text);
        let Some(resolved) = droppen_base::process_env::resolve_on_path(agent.command.trim(), &env) else {
            let error = format!("{}: no such executable\n{searched}", agent.command.trim());
            return AcpCheck::ended(AcpCheckState::NotFound, Some(redact(&error)));
        };
        let scratch = match scratch("check") {
            Ok(scratch) => scratch,
            Err(error) => {
                return AcpCheck::ended(AcpCheckState::Failed, Some(redact(&format!("cannot make a scratch directory: {error}"))));
            }
        };
        let mut started = match spawn::start_scratch(agent, &scratch, &self.host.paths).await {
            Ok(started) => started,
            Err(error) => return AcpCheck::ended(AcpCheckState::Failed, Some(redact(&format!("{error}\n{searched}")))),
        };
        #[cfg(test)]
        self.host.step("agent checked", Source::Acp, None);
        // Only the answer is read: what else the agent says is dropped as it
        // arrives rather than kept.
        started.conn.events.close();
        let answered = tokio::time::timeout(patience, started.conn.initialize()).await;
        started.client.kill_all();
        started.conn.close().await;
        started.process.end(Duration::from_secs(5)).await;
        match answered {
            Ok(Ok(answer)) => AcpCheck::ready(resolved, &InitializeResponse::read(&answer), redact),
            failed => {
                let reason = match failed {
                    Ok(Err(error)) => error.to_string(),
                    _ => format!("{} did not answer initialize within {}s", agent.name, patience.as_secs()),
                };
                let tail = started.stderr.settled().await;
                let said = if tail.is_empty() { reason } else { format!("{reason}\n{tail}") };
                AcpCheck::ended(AcpCheckState::Failed, Some(redact(&said)))
            }
        }
    }

    pub(crate) fn acp_handle(&self, id: &str) -> Option<Handle> {
        self.acp_servers.lock().unwrap_or_else(|e| e.into_inner()).get(&self.host.key_of(Source::Acp, id)).cloned()
    }

    /// Start a new session on the configured agent `agent` in `cwd`, with its
    /// first message; this server's id for it is returned.
    ///
    /// The spawn gate, which every Claude, Codex and ACP send takes, is held to
    /// read the agent and put the session's handle in the map with the message
    /// on its way, and not while the agent starts or the driver takes the
    /// message: a slow agent, or one that never answers, holds up no other
    /// send.
    pub(crate) async fn acp_start(self: &Arc<Self>, gate: &SpawnGate, agent: &str, cwd: &str, text: &str, options: &SendOptions) -> Result<String, InjectError> {
        let message = message(text, options);
        let _ = self.learn_offer(agent, None, &message, None).await?;
        // The agent is read under the gate, which its removal holds too
        // ([`AcpRuns::remove_acp_agent`]).
        let mut permit = gate.permit().await;
        let agent = AcpAgentRegistry::of(&self.host.paths)
            .get(agent)
            .ok_or_else(|| InjectError::message(format!("no ACP agent \"{agent}\" is configured; add it in Settings")))?;
        check_options(&agent, options)?;
        // Checked before anything starts, against what the agent last offered:
        // a refused pick must not leave a new, empty session behind.
        let last = self.offered(&agent.id);
        let known = last.is_some();
        let Offered { options: offered, available_models: available, modes, .. } = last.unwrap_or_default();
        self.check_picks(&agent, &offered, &available, modes.as_ref(), known, &message)?;
        let name = agent.name.clone();
        let id = new_uuid();
        let (starting, delivery) = self.acp_starting(&agent, &id, message);
        #[cfg(test)]
        self.host.step("agent placeholder", Source::Acp, Some(&id));
        permit.ungate();
        let open = self.acp_open(&permit, &agent, &id, None, Some(cwd), &[]).await?;
        self.acp_attach(starting, agent, &id, open);
        delivery.taken(&name).await?;
        Ok(id)
    }

    /// Hand a message to the session `id`, starting its own agent if needed:
    /// the one its transcript is kept under, whatever else is configured now.
    /// Under the gate as [`AcpRuns::acp_start`] is.
    pub(crate) async fn acp_send(self: &Arc<Self>, gate: &SpawnGate, id: &str, text: &str, options: &SendOptions) -> Result<Sent, InjectError> {
        let (agent_id, file) = acp_store(&self.host.paths).locate_agent(id)
            .await
            .ok_or_else(|| InjectError::message("ACP session not found"))?;
        let base_message = message(text, options);
        let apply_stored = self
            .learn_offer(&agent_id, Some(id), &base_message, Some((&options.picks, options.chat)))
            .await?;
        for attempt in 0..5 {
            let mut message = base_message.clone();
            let mut permit = gate.permit().await;
            let agent = AcpAgentRegistry::of(&self.host.paths)
                .get(&agent_id)
                .ok_or_else(|| InjectError::message(crate::agents::removed(&agent_id)))?;
            check_options(&agent, options)?;
            let current = self.acp_handle(id).filter(Handle::alive);
            // Its configuration changed while it had work: that work ends on the
            // process it started on, and nothing more is given to it. One with
            // nothing left is on its way out, and a new one is started.
            if current.as_ref().is_some_and(|handle| handle.retiring() && handle.busy()) {
                return Err(InjectError::message(format!(
                    "{} restarts with its new settings after this turn; send again then",
                    agent.name
                )));
            }
            let running = current.filter(Handle::takes_messages);
            // Checked before anything starts, against the session's own options
            // when a process runs it that knows them, and what the agent last
            // offered otherwise — a process still starting has none yet; a model's
            // own ladder is the agent's either way.
            let last = self.offered(&agent.id);
            let (offered, available, modes, known) = match running.as_ref().filter(|handle| handle.knows_options()) {
                Some(handle) => {
                    let own = handle.available_models();
                    let available = if own.is_empty() { last.map(|last| last.available_models).unwrap_or_default() } else { own };
                    (handle.options(), available, handle.modes(), true)
                }
                None => {
                    let known = last.is_some();
                    let last = last.unwrap_or_default();
                    (last.options, last.available_models, last.modes, known)
                }
            };
            let name = agent.name.clone();
            if let Some(handle) = running {
                self.check_picks(&agent, &offered, &available, modes.as_ref(), known, &message)?;
                let delivery = handle.deliver(message, options.placement());
                permit.ungate();
                match delivery.taken_raw().await {
                    Ok(sent) => return Ok(sent),
                    Err(_)
                        if attempt < 4
                            && !self.acp_handle(id).is_some_and(|cur| {
                                cur.shares(&handle.shared()) && !cur.leaving() && !cur.retiring()
                            }) =>
                    {
                        // R3-B: Warm driver retired cleanly on idle before
                        // receiving this message (including mid-`leave_if_idle`
                        // before Step 3 removes the handle, or when a sibling
                        // send already replaced it); yield briefly if still
                        // removing its handle, then retry.
                        if self.acp_handle(id).is_some_and(|cur| cur.shares(&handle.shared()) && cur.leaving()) {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        continue;
                    }
                    Err(_) => {
                        return Err(InjectError::message(format!("{name} exited before it took the message")));
                    }
                }
            }
            // Cold reopen: restore persisted picks (including explicitly stored
            // Turbo and advertised dangerous modes), validating each against
            // the target model's own ladder and surfacing any skipped pick as a
            // user-visible transcript notice (#770 N7).
            let mut outcome = ColdPickOutcome::default();
            if apply_stored {
                outcome = apply_cold_picks(
                    &agent,
                    &offered,
                    &available,
                    modes.as_ref(),
                    known,
                    &options.picks,
                    options.chat,
                    &mut message,
                );
            } else {
                // Probe failed on a stored-only send: surface a notice for the
                // unverified stored picks and start with the agent's defaults.
                if has_cold_picks(&options.picks, options.chat) {
                    outcome.notices.push(format!(
                        "Could not verify saved settings for {} on resume; starting with the agent's defaults.",
                        agent.name
                    ));
                }
            }
            self.check_picks(&agent, &offered, &available, modes.as_ref(), known, &message)?;
            let (starting, delivery) = self.acp_starting(&agent, id, message);
            #[cfg(test)]
            self.host.step("agent placeholder", Source::Acp, Some(id));
            permit.ungate();
            // Written by this server when the session was created; a header
            // without the agent's id is from before this server minted its own,
            // when the two were the same.
            let header = read_header(&file).await.unwrap_or_default();
            let recorded = Recorded {
                file,
                agent_session: header.agent_session_id.unwrap_or_else(|| id.to_string()),
                cwd: header.cwd,
            };
            let open = self.acp_open(&permit, &agent, id, Some(recorded), None, &outcome.notices).await?;
            if outcome.skipped_model || outcome.skipped_effort || outcome.skipped_permission {
                if let Some(picks) = self.host.picks.get() {
                    picks.clear_stale_picks(
                        Source::Acp,
                        id,
                        outcome.skipped_model,
                        outcome.skipped_effort,
                        outcome.skipped_permission,
                    );
                }
            }
            self.acp_attach(starting, agent, id, open);
            return delivery.taken(&name).await;
        }
        Err(InjectError::message("ACP agent exited before it took the message"))
    }

    /// Put the handle of the session `id`, whose agent is about to start, in
    /// the map, with `message` on its way to it: the session reads as starting
    /// meanwhile, with its last turn as the handle it replaces left it, and
    /// its feed and the list are told at once rather than at their next poll.
    /// Under the spawn gate.
    fn acp_starting(&self, agent: &AcpAgent, id: &str, message: Message) -> (Starting<'_>, Delivery) {
        let (tx, rx) = mpsc::unbounded_channel();
        let key = self.host.key_of(Source::Acp, id);
        let mut servers = self.acp_servers.lock().unwrap_or_else(|e| e.into_inner());
        let handle = Handle::new(tx, &agent.id, servers.get(&key));
        // The first message of a process about to start: nothing is queued
        // ahead of it, and nothing is in flight to stop.
        let delivery = handle.deliver(message, Placement::default());
        let replaced = servers.insert(key, handle.clone());
        drop(servers);
        self.host.announce(Source::Acp, id);
        let starting = Starting {
            runs: self,
            id: id.to_string(),
            handle,
            rx: Some(rx),
            replaced,
        };
        (starting, delivery)
    }

    pub(crate) async fn acp_queue_action(&self, id: &str, qid: &str, steer: bool) -> QueueOutcome {
        match self.acp_handle(id).filter(Handle::alive) {
            Some(handle) => handle.queue_action(qid, steer).await,
            None => QueueOutcome::NoResident,
        }
    }

    pub(crate) async fn acp_respond_permission(&self, id: &str, request_id: &str, reply: PermissionReply, by: Option<String>) -> PermissionOutcome {
        match self.acp_handle(id).filter(Handle::alive) {
            Some(handle) => handle.respond_permission(request_id, reply, by).await,
            None => PermissionOutcome::NoResident,
        }
    }

    /// Put an ACP session away: its transcript leaves the list, and the
    /// agent's own record of it is left alone. A session of an agent that was
    /// removed can be put away too.
    ///
    /// Refused while a turn is running or a message is waiting, as the other
    /// archives are: the user is told rather than the work being dropped.
    pub(crate) async fn archive_acp(&self, gate: &SpawnGate, id: &str) -> Result<(), String> {
        let (agent_id, from) = acp_store(&self.host.paths).locate_agent(id)
            .await
            .ok_or_else(|| "cannot archive the ACP session: it is gone".to_string())?;
        let name = AcpAgentRegistry::of(&self.host.paths).get(&agent_id).map_or(agent_id.clone(), |agent| agent.name);
        let busy = || {
            format!(
                "{name} is running or has queued messages; stop it and clear the queue before archiving"
            )
        };
        // The stop is asked for under the gate and waited for outside it, as a
        // send is; the move is made under it again, with nothing running.
        let permit = gate.permit().await;
        let stopping = match self.acp_handle(id).filter(Handle::alive) {
            Some(handle) if handle.busy() => return Err(busy()),
            Some(handle) => handle.request_stop(),
            None => None,
        };
        drop(permit);
        #[cfg(test)]
        self.host.step("agent stopping", Source::Acp, Some(id));
        if let Some(stopping) = stopping {
            // No answer: the driver is gone, which is stopped too.
            if !stopping.await.unwrap_or(true) {
                return Err(busy());
            }
        }
        let _permit = gate.permit().await;
        if self.acp_handle(id).is_some_and(|handle| handle.alive()) {
            // A message started it again meanwhile.
            return Err(busy());
        }
        self.acp_servers.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.host.key_of(Source::Acp, id));
        self.mcp_noticed.clear(id);
        // M5: archiving clears dangerous permission modes (Turbo, `yolo`, etc.)
        // from both the transcript and stored composer picks while preserving
        // safe selections (`plan`, `accept-edits`, `default`, `model`, `effort`).
        self.clear_offline_dangerous_permission_at(&from).await;
        if let Some(picks) = self.host.picks.get() {
            picks.clear_permission(Source::Acp, id);
        }
        let moved = from.with_file_name("archived").join(format!("{id}.jsonl"));
        archive_file(&from, &moved)
            .await
            .map_err(|error| format!("cannot archive the ACP session: {error}"))?;
        Ok(())
    }

    /// Restore an archived ACP transcript back into its agent directory so it
    /// returns to the active session list.
    pub(crate) async fn unarchive_acp(&self, gate: &SpawnGate, id: &str) -> Result<(), String> {
        let _permit = gate.permit().await;
        let transcripts = acp_store(&self.host.paths);
        let (agent_id, archived_file) = transcripts
            .locate_agent_archived(id)
            .await
            .ok_or_else(|| "ACP session is not archived".to_string())?;
        let dest = transcripts.dir().join(&agent_id).join(format!("{id}.jsonl"));
        if tokio::fs::try_exists(&dest).await.unwrap_or(false) {
            return Err("ACP session is already active".to_string());
        }
        unarchive_file(&archived_file, &dest)
            .await
            .map_err(|error| format!("cannot unarchive the ACP session: {error}"))?;
        Ok(())
    }

    /// Clear a dangerous permission mode (`turbo`, `yolo`, etc.) from an
    /// archived ACP transcript while preserving safe permission selections.
    async fn clear_offline_dangerous_permission_at(&self, file: &Path) -> bool {
        let Some(choice) = crate::sessions::read_cli_choice(file).await else {
            return false;
        };
        if !choice
            .permission
            .0
            .as_deref()
            .is_some_and(droppen_provider::models::is_dangerous_permission)
        {
            return false;
        }
        self.record_offline_permission_change_at(file, None).await
    }

    /// If session `id`'s transcript currently records a different permission
    /// mode while no process is running, append an updated `config` record so
    /// the UI reflects the change immediately.
    async fn record_offline_permission_change(&self, id: &str, next_permission: Option<&str>) {
        if self.acp_handle(id).is_some_and(|handle| handle.alive()) {
            return;
        }
        let Some((_, file)) = acp_store(&self.host.paths).locate_agent(id).await else {
            return;
        };
        if self.record_offline_permission_change_at(&file, next_permission).await {
            self.host.poke_feed(Source::Acp, id);
        }
    }

    async fn record_offline_permission_change_at(&self, file: &Path, next_permission: Option<&str>) -> bool {
        let Some(choice) = crate::sessions::read_cli_choice(file).await else {
            return false;
        };
        let prev = choice.permission.0.as_deref();
        if prev == next_permission {
            return false;
        }
        let Ok(mut transcript) = Transcript::open(file).await else {
            return false;
        };
        transcript
            .append(&[Record::Config {
                model: choice.model.0.as_deref(),
                effort: choice.effort.0.as_deref(),
                permission: next_permission,
            }
            .stamped()])
            .await;
        true
    }

    /// Start `agent` for the session `id` and open it: a new one in `cwd`, or
    /// the `recorded` one, reopened where it ran with `session/load`. Not under
    /// the spawn gate: this is what can take as long as [`START_TIMEOUT`].
    async fn acp_open(
        &self,
        permit: &SpawnPermit<'_>,
        agent: &AcpAgent,
        id: &str,
        recorded: Option<Recorded>,
        cwd: Option<&str>,
        notices: &[String],
    ) -> Result<Open, InjectError> {
        // A session that exists ran somewhere; that is where it is reopened,
        // whatever directory the request names.
        let workdir = session_workdir(&self.host.paths, recorded.as_ref().and_then(|recorded| recorded.cwd.as_deref()).or(cwd));
        let reopen = recorded.as_ref().map(|recorded| recorded.agent_session.as_str());
        let (started, opened) = self.start_and_open(permit, agent, id, &workdir, reopen).await?;
        let file = match recorded {
            Some(recorded) => recorded.file,
            None => {
                // A new session's options say what a fresh one starts on — the
                // defaults the composer offers. A reopened one's say what *it*
                // was switched to, which is nobody else's default.
                self.remember_acp_options(&agent.id, &opened.options, &opened.available_models, opened.modes.as_ref());
                let dir = acp_store(&self.host.paths).agent_dir(&agent.id).ok_or_else(|| InjectError::Internal(format!("unusable agent id {}", agent.id)))?;
                tokio::fs::create_dir_all(&dir)
                    .await
                    .map_err(|error| InjectError::Internal(error.to_string()))?;
                dir.join(format!("{id}.jsonl"))
            }
        };

        let fresh = tokio::fs::metadata(&file).await.map(|metadata| metadata.len() == 0).unwrap_or(true);
        let mut transcript = Transcript::open(&file)
            .await
            .map_err(|error| InjectError::Internal(error.to_string()))?;
        if fresh {
            transcript
                .append(&[Record::Session {
                    id,
                    agent: &agent.id,
                    agent_session_id: &opened.id,
                    cwd: &workdir.to_string_lossy(),
                }
                .stamped()])
                .await;
        }
        // The agent's own history, for a transcript this server does not have:
        // the session is one the agent kept and this server lost, or never
        // wrote down.
        transcript.append_replay_if_empty(&opened.replay).await;
        let mut said = Vec::new();
        for notice in notices {
            let clean = self.redact_acp(agent, notice);
            said.push(Record::Notice { message: &clean }.stamped());
        }
        if let Some(notice) = self.mcp_notices(id, &opened.dropped) {
            said.push(Record::McpNotice(&notice).stamped());
        }
        transcript.append(&said).await;
        Ok(Open {
            agent_session: opened.id,
            started,
            transcript,
            options: opened.options,
            available_models: opened.available_models,
            modes: opened.modes,
            workdir,
            lease: opened.lease,
        })
    }

    /// Start `agent` for the session `id`, and open it: a new one in `workdir`,
    /// or `reopen`, reloaded.
    async fn start_and_open(
        &self,
        permit: &SpawnPermit<'_>,
        agent: &AcpAgent,
        id: &str,
        workdir: &Path,
        reopen: Option<&str>,
    ) -> Result<(StartedAcp, conn::Opened), InjectError> {
        let started = spawn::start(agent, workdir, &self.host.paths, permit).await?;
        #[cfg(test)]
        self.host.step("agent started", Source::Acp, Some(id));
        let request = self.open_request(id, agent, workdir, reopen).await;
        let restart = || spawn::start(agent, workdir, &self.host.paths, permit);
        self.open_in(agent, started, request, restart).await
    }

    /// Give the session `id`'s started agent its driver, on the handle
    /// `starting` put in the map. The messages on their way are in its channel
    /// already, so the driver takes them first; one whose agent was edited
    /// meanwhile is retiring, and ends once it has run them.
    fn acp_attach(self: &Arc<Self>, mut starting: Starting<'_>, agent: AcpAgent, id: &str, open: Open) {
        let rx = starting.rx.take().expect("a session is attached once");
        let (in_flight, retire) = starting.handle.counters();
        let Open {
            agent_session,
            started: StartedAcp { process, stderr, client, conn },
            transcript,
            options,
            available_models,
            modes,
            workdir,
            lease,
        } = open;
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        client.attach_permissions(perm_tx);
        let driver = Driver {
            runs: self.clone(),
            agent,
            id: id.to_string(),
            agent_session,
            process,
            conn,
            client,
            stderr,
            transcript,
            translator: Translator::default(),
            state: State::opened(options, modes, starting.handle.injection()).with_models(available_models),
            shared: starting.handle.shared(),
            rx,
            perm_rx,
            pending_permissions: droppen_acp::permissions::PermissionQueue::default(),
            in_flight,
            retire,
            interrupted: false,
            interrupt_since: None,
            recorded_choice: None,
            workdir,
            idle_guard: droppen_provider::idle_exit::IdleChildGuard::new(false),
            mcp_lease: lease,
            mcp_refresh: starting.handle.mcp_refresh(),
        };
        tokio::spawn(driver.run());
    }
}

#[cfg(test)]
mod tests;
