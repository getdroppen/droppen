//! The ACP agents this machine runs sessions on: a registry keyed by id.
//!
//! Any program that speaks the [Agent Client Protocol](https://agentclientprotocol.com)
//! over stdio can run Droppen sessions ([`crate`]). An agent is a
//! description — an id, the name it goes by, the command line that starts it in
//! ACP mode — plus the environment the user gives it. What it can do is not part
//! of the description: that is what it answers to `initialize` and publishes as
//! its sessions' configuration options.
//!
//! * **Built-in** descriptions are `acp-agents.json`, embedded in the build:
//!   the agents Droppen knows how to start ([`presets`]). They are offered when
//!   an agent is added and never run on their own. An agent is often installed
//!   into an environment of its own that the server's `PATH` knows nothing
//!   about, and its model settings often come from variables a shell profile or
//!   a project `.env` sets, so only the user can say how it runs here.
//! * **Configured** agents are rows in the machine-wide state database under
//!   this module's own kv scope, one per id, holding `name`, `command`, `args` and
//!   `env` as JSON. One with a built-in's id is that agent as the user set it
//!   up (a name left empty is the built-in's); any other id is the user's own.
//!   These are the agents sessions run on ([`AcpAgentRegistry::list`],
//!   [`AcpAgentRegistry::get`]).
//!
//! The id is a short slug ([`valid_agent_id`]): it names the directory an agent's
//! transcripts are kept in ([`crate::sessions`]) and is
//! recorded on every session, so a session is reopened by the agent it ran on
//! and no other. Removing an agent leaves its sessions alone: they stay listed
//! and readable, and cannot be continued until an agent with that id is
//! configured again. It is refused while a turn of the agent is running or a
//! message is waiting for one.
//!
//! A **check** ([`AcpCheck`], `POST /api/acp/agents/{id}/check`) starts the
//! agent with its environment, sends `initialize`, reads what it says it is and
//! can do, and stops it; nothing reaches a model. The last one is kept with the
//! agent and forgotten when its command line or environment changes, so the
//! settings page and the new-session picker can say an agent cannot start
//! before a session finds out.
//!
//! `env` is read through [`parse_env_block`], so an agent's block refuses what
//! an account's block refuses: `PATH`, the loader variables, and everything
//! else that would move where a child's state lives. The values are what an
//! API key looks like, so they are handled the way `droppen_drive::chats::provider`
//! handles its key: a client is told the names, never the values, and a write
//! replaces the whole block or leaves it alone.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, Schematic, State};
use serde::{Deserialize, Serialize};

use droppen_base::env_block::{parse_env_block, EnvVar};
use droppen_http::error::ApiError;
use droppen_http::extract::{ApiJson, ApiPath};
use droppen_http::SendResult;
use droppen_http::openapi_ext::Optional;
use droppen_instance::paths::Paths;
use droppen_base::process_env::{resolve_on_path, Env};
use crate::sessions::{valid_agent_id, MAX_AGENT_ID};
use droppen_sessions::{SessionSummary, Source};

/// The longest name a person needs.
const MAX_NAME: usize = 64;
/// The longest executable path a person can mean.
const MAX_COMMAND: usize = 4096;
/// The most arguments, and the longest one.
const MAX_ARGS: usize = 64;
const MAX_ARG: usize = 4096;
/// The most agents one machine configures.
const MAX_AGENTS: usize = 64;
/// Built-in provider agent ids reserved so custom ACP agents cannot collide
/// with them in MCP `agents` filters.
pub const RESERVED_AGENT_IDS: &[&str] = &["claude", "codex", "agy"];

/// One built-in agent description: how a known agent is started in ACP mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AcpAgentPreset {
    /// Its id, which a configured agent made from it keeps.
    pub id: String,
    /// What the agent is called.
    pub name: String,
    /// The executable, as found on the `PATH`.
    pub command: String,
    /// The arguments that put it into ACP mode over stdio.
    pub args: Vec<String>,
    /// Where its ACP setup is documented.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub homepage: Optional<String>,
    /// What it needs before it can run.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub note: Optional<String>,
    /// Whether its executable is on this server's `PATH`, as a lookup finds it
    /// (nothing is started). Filled in when the descriptions are listed.
    #[serde(default)]
    pub on_path: bool,
}

impl AcpAgentPreset {
    /// This description, with whether its executable is on `PATH` in `env`.
    fn looked_up(&self, env: &Env) -> Self {
        Self {
            on_path: resolve_on_path(&self.command, env).is_some(),
            ..self.clone()
        }
    }
}

static PRESETS: LazyLock<Vec<AcpAgentPreset>> =
    LazyLock::new(|| serde_json::from_str(include_str!("acp-agents.json")).expect("acp-agents.json is a list of agent descriptions"));

/// Every built-in description, in the order they are offered.
pub fn presets() -> &'static [AcpAgentPreset] {
    &PRESETS
}

fn preset(id: &str) -> Option<&'static AcpAgentPreset> {
    presets().iter().find(|preset| preset.id == id)
}

/// One configured agent, values included. Never serialized to a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpAgent {
    /// Its id ([`valid_agent_id`]).
    pub id: String,
    /// What the user calls it, in every message about it.
    pub name: String,
    /// The executable, absolute or looked up on the `PATH` in its environment.
    pub command: String,
    /// Its arguments: whatever puts it into ACP mode over stdio.
    pub args: Vec<String>,
    /// Extra environment, in the order it was typed.
    pub env: Vec<EnvVar>,
    /// What the last check of this command line and environment found.
    pub last_check: Option<AcpCheck>,
}

impl AcpAgent {
    /// The executable to run.
    pub fn program(&self) -> PathBuf {
        PathBuf::from(self.command.trim())
    }

    /// Whether `other` starts the same process: the same command line and the
    /// same environment.
    pub fn launches_like(&self, other: &AcpAgent) -> bool {
        self.command == other.command && self.args == other.args && self.env == other.env
    }

    /// `base` with the configured variables laid over it.
    pub fn environment(&self, mut base: Env) -> Env {
        for var in &self.env {
            base.insert(var.key.clone(), var.value.clone());
        }
        base
    }

    /// What a client may learn.
    pub fn info(&self) -> AcpAgentInfo {
        let preset = preset(&self.id);
        AcpAgentInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            command: self.command.clone(),
            args: self.args.clone(),
            env_names: self.env.iter().map(|var| var.key.clone()).collect(),
            homepage: preset.and_then(|preset| preset.homepage.0.clone()).into(),
            note: preset.and_then(|preset| preset.note.0.clone()).into(),
            last_check: self.last_check.clone().map(AcpCheck::without_error).into(),
        }
    }

    /// `text` with this agent's variables' values taken out
    /// ([`droppen_base::process_env::redact_values`]): they are what an API key looks
    /// like, and anything it says may repeat one.
    pub fn without_values(&self, text: &str) -> String {
        droppen_base::process_env::redact_values(text, self.env.iter().map(|var| var.value.as_str()))
    }

    /// Keep `check` as this agent's last, unless its command line or
    /// environment changed while it ran: then it describes nothing that is
    /// configured, and is dropped. `false` when it was not kept.
    ///
    /// The crate's own: the check route records the check it ran. A server's
    /// test records one with `crate::testing::record_check` (behind `test-support`).
    pub(crate) fn record_check(&self, agents: &AcpAgentRegistry, check: &AcpCheck) -> bool {
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&agents.0);
        let Some(mut stored) = db.kv_get(AGENTS_SCOPE, &self.id).and_then(|raw| serde_json::from_str::<Stored>(&raw).ok()) else {
            return false;
        };
        if !stored.launches_like(self) {
            return false;
        }
        stored.last_check = Some(check.clone());
        match serde_json::to_string(&stored) {
            Ok(raw) => {
                db.kv_set(AGENTS_SCOPE, &self.id, &raw);
                true
            }
            Err(_) => false,
        }
    }
}

/// Where the configured agents are kept in the state database's `kv` table,
/// one [`Stored`] row per id.
///
/// Private, as the accounts' and the users' scopes are to their stores
/// (`droppen_accounts::store`, `droppen_auth::users`): a write from anywhere
/// else would change an agent without the spawn gate, without renewing its
/// processes and without forgetting what it offered.
const AGENTS_SCOPE: &str = "acp-agents";

/// A row of [`AGENTS_SCOPE`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    name: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: Vec<EnvVar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_check: Option<AcpCheck>,
}

impl Stored {
    /// Whether this row starts the same process `agent` does: the same command
    /// line and the same environment.
    fn launches_like(&self, agent: &AcpAgent) -> bool {
        self.command == agent.command && self.args == agent.args && self.env == agent.env
    }

    /// What a new agent with this id starts from: its built-in's description, if
    /// it has one.
    fn fresh(id: &str) -> Self {
        preset(id).map_or_else(Stored::default, |preset| Stored {
            name: preset.name.clone(),
            command: preset.command.clone(),
            args: preset.args.clone(),
            env: Vec::new(),
            last_check: None,
        })
    }

    fn agent(self, id: &str) -> AcpAgent {
        let name = match self.name.trim() {
            "" => preset(id).map_or_else(|| id.to_string(), |preset| preset.name.clone()),
            name => name.to_string(),
        };
        AcpAgent {
            id: id.to_string(),
            name,
            command: self.command,
            args: self.args,
            env: self.env,
            last_check: self.last_check,
        }
    }
}

/// A stored row, or `None` for one this build cannot read or that names no
/// executable: an agent that cannot be started is no agent.
fn parse(id: &str, raw: &str) -> Option<AcpAgent> {
    let stored: Stored = serde_json::from_str(raw).ok()?;
    (!stored.command.trim().is_empty()).then(|| stored.agent(id))
}

/// What a message to a session of the removed agent `id` is told.
pub fn removed(id: &str) -> String {
    format!("the ACP agent \"{id}\" is no longer configured; add it again in Settings to continue this session")
}

/// One write at a time: an update reads the row it replaces.
static WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The configured agents, kept in the machine-wide state database
/// ([`Paths::config_db`]).
///
/// Its own type rather than methods on [`Paths`], so that every read and
/// write of an agent's launch settings goes through this module.
#[derive(Debug, Clone)]
pub struct AcpAgentRegistry(PathBuf);

impl AcpAgentRegistry {
    /// The agents of the machine `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self(paths.config_db())
    }
}

impl AcpAgentRegistry {
    /// Every configured agent, in id order.
    pub fn list(&self) -> Vec<AcpAgent> {
        droppen_instance::db::at(&self.0)
            .kv_scope(AGENTS_SCOPE)
            .into_iter()
            .filter(|(id, _)| valid_agent_id(id))
            .filter_map(|(id, raw)| parse(&id, &raw))
            .collect()
    }

    /// The configured agent `id`, or `None` when there is none.
    pub fn get(&self, id: &str) -> Option<AcpAgent> {
        if !valid_agent_id(id) {
            return None;
        }
        let raw = droppen_instance::db::at(&self.0).kv_get(AGENTS_SCOPE, id)?;
        parse(id, &raw)
    }

    /// Why no message can go to this session, when the reason is its agent: an ACP
    /// session whose agent is no longer configured. `None` for every other
    /// session.
    ///
    /// The session itself stays as it was — listed, readable, archivable — and an
    /// agent configured again under the same id picks it up where it stopped.
    pub fn send_block(&self, summary: &SessionSummary) -> Option<String> {
        if summary.source != Source::Acp {
            return None;
        }
        match summary.acp_agent.as_deref() {
            Some(id) if self.get(id).is_some() => None,
            Some(id) => Some(removed(id)),
            None => Some("this ACP session does not say which agent it ran on".into()),
        }
    }

    /// Apply a patch to the agent `id`, adding it when there is none, and persist
    /// it; or say why it was refused. A new agent with a built-in's id starts from
    /// that description.
    ///
    /// The crate's own: the routes change an agent under the spawn gate
    /// ([`AcpRuns::reconfigure_acp_agent`](crate::AcpRuns::reconfigure_acp_agent)),
    /// so that no session starts on it halfway. A server's test configures one
    /// with `crate::testing::configure` (behind `test-support`).
    pub(crate) fn update(&self, id: &str, patch: &AcpAgentUpdate) -> Result<AcpAgent, String> {
        if !valid_agent_id(id) {
            return Err(format!(
                "an agent id is at most {MAX_AGENT_ID} lowercase letters, digits and dashes, starting with a letter or digit"
            ));
        }
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        let rows = db.kv_scope(AGENTS_SCOPE);
        let existing = rows.get(id).and_then(|raw| serde_json::from_str::<Stored>(raw).ok());
        // Legacy custom ACP agents that already exist under a built-in provider
        // id remain editable and removable; only newly created entries are refused.
        if existing.is_none() && RESERVED_AGENT_IDS.contains(&id) {
            return Err(format!("agent id \"{id}\" is reserved for a built-in provider"));
        }
        let mut next = match existing {
            Some(stored) => stored,
            None if rows.len() >= MAX_AGENTS => return Err(format!("at most {MAX_AGENTS} ACP agents can be configured")),
            None => Stored::fresh(id),
        };
        let launch = (next.command.clone(), next.args.clone(), next.env.clone());
        if let Some(name) = patch.name.as_deref() {
            let name = name.trim();
            if name.len() > MAX_NAME || name.chars().any(char::is_control) {
                return Err(format!("the agent's name must be a single line of at most {MAX_NAME} bytes"));
            }
            next.name = name.to_string();
        }
        if let Some(command) = patch.command.as_deref() {
            let command = command.trim();
            if command.len() > MAX_COMMAND || command.contains(['\n', '\r', '\0']) {
                return Err("the agent's executable must be a single path or command name".into());
            }
            // A relative path would be found from whatever directory the agent is
            // started in, which is the session's.
            if command.contains('/') && !command.starts_with('/') {
                return Err("the agent's executable must be an absolute path, or a command name to look up on its PATH".into());
            }
            next.command = command.to_string();
        }
        if let Some(args) = patch.args.0.as_deref() {
            if args.len() > MAX_ARGS || args.iter().any(|arg| arg.len() > MAX_ARG || arg.contains(['\n', '\r', '\0'])) {
                return Err(format!("the agent's arguments must be at most {MAX_ARGS} single-line words"));
            }
            next.args = args.to_vec();
        }
        if let Some(block) = patch.env.as_deref() {
            next.env = parse_block(block)?;
        }
        if next.command.is_empty() {
            return Err("an agent needs an executable".into());
        }
        // Another command line or environment is another process: what the last
        // check found says nothing about it.
        if (&next.command, &next.args, &next.env) != (&launch.0, &launch.1, &launch.2) {
            next.last_check = None;
        }
        let raw = serde_json::to_string(&next).map_err(|error| error.to_string())?;
        db.kv_set(AGENTS_SCOPE, id, &raw);
        Ok(next.agent(id))
    }

    /// Forget the agent `id`; `false` when there was none. Its sessions stay.
    ///
    /// The crate's own: the route removes an agent under the spawn gate, and
    /// only when none of its sessions is busy
    /// ([`AcpRuns::remove_acp_agent`](crate::AcpRuns::remove_acp_agent)).
    pub(crate) fn remove(&self, id: &str) -> bool {
        if !valid_agent_id(id) {
            return false;
        }
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        if db.kv_get(AGENTS_SCOPE, id).is_none() {
            return false;
        }
        db.kv_remove(AGENTS_SCOPE, id);
        true
    }

    /// Seed a pre-existing legacy custom agent row directly (for testing
    /// upgrade compatibility with reserved built-in provider ids).
    #[cfg(test)]
    pub(crate) fn seed_legacy_for_test(&self, id: &str, raw_json: &str) {
        droppen_instance::db::at(&self.0).kv_set(AGENTS_SCOPE, id, raw_json);
    }
}

/// Whether a non-ACP `source` session running `agent` is shadowed by a
/// pre-existing legacy custom ACP agent using the same reserved id.
pub fn is_shadowed_by_custom_acp(paths: &Paths, source: Source, agent: &str) -> bool {
    source != Source::Acp && AcpAgentRegistry::of(paths).get(agent).is_some()
}

/// [`parse_env_block`], except that a block with nothing in it clears the
/// variables rather than being refused: an account needs a credential, an
/// agent may not.
fn parse_block(block: &str) -> Result<Vec<EnvVar>, String> {
    let empty = block
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .all(|line| line.is_empty() || line.starts_with('#'));
    if empty {
        return Ok(Vec::new());
    }
    parse_env_block(block).map_err(|error| error.to_string())
}

/// One configured agent, as a client sees it: the variables' names, not their
/// values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AcpAgentInfo {
    /// Its id: what sessions record, and what `presets/icons/<id>.svg` draws.
    pub id: String,
    /// What the user calls it.
    pub name: String,
    /// The configured executable.
    pub command: String,
    /// Its arguments, in order.
    pub args: Vec<String>,
    /// The names of the extra environment variables, in order.
    pub env_names: Vec<String>,
    /// Where its ACP setup is documented, for a built-in agent.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub homepage: Optional<String>,
    /// What a built-in agent needs before it can run.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub note: Optional<String>,
    /// What the last check of its command line and environment found, without
    /// its `error` (`GET /api/acp/agents/{id}/check` has it); absent until one
    /// ran.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub last_check: Optional<AcpCheck>,
}

/// How a check of an agent ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum AcpCheckState {
    /// It started and answered `initialize`.
    Ready,
    /// Its executable is not there: not on its `PATH`, or not an executable file.
    NotFound,
    /// It did not start, did not answer `initialize` in time, or answered it
    /// with an error.
    Failed,
}

/// What a check found (`POST /api/acp/agents/{id}/check`): the agent was
/// started with its environment, sent `initialize` and stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AcpCheck {
    /// When, ISO-8601.
    pub checked_at: String,
    /// How it ended.
    pub state: AcpCheckState,
    /// Where its executable was found.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub resolved_path: Optional<String>,
    /// The ACP version it agreed to.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub protocol_version: Optional<u64>,
    /// What it says it is.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub agent_info: Optional<AcpAgentIdentity>,
    /// What it says it can do.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub capabilities: Optional<AcpCapabilities>,
    /// The ways it can be signed in to, when it needs that first.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub auth_methods: Optional<Vec<AcpAuthMethod>>,
    /// Why it is not ready: the error, the end of what it wrote to stderr and
    /// the `PATH` it was looked up on, with the agent's variable values and
    /// anything that looks like a key taken out. Never in a list of the agents,
    /// which every device may read: only in a check's own answer.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub error: Optional<String>,
}

/// An agent's `agentInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AcpAgentIdentity {
    /// Its programmatic name.
    pub name: String,
    /// Its display name.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub title: Optional<String>,
    /// Its version.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub version: Optional<String>,
}

/// What an agent says it can do, as `initialize` answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AcpCapabilities {
    /// It can reopen a session (`session/load`).
    pub load_session: bool,
    /// A prompt may hold images.
    pub image: bool,
    /// A prompt may hold audio.
    pub audio: bool,
    /// A prompt may embed resources.
    pub embedded_context: bool,
    /// It can be given MCP servers over HTTP.
    pub mcp_http: bool,
    /// It can be given MCP servers over SSE.
    pub mcp_sse: bool,
}

/// One way an agent can be signed in to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AcpAuthMethod {
    /// Its id.
    pub id: String,
    /// What it is called.
    pub name: String,
    /// What it does.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub description: Optional<String>,
}

/// The longest error a check keeps, and what an agent says in a session's
/// error is cut to ([`crate::AcpRuns::redact_acp`]).
pub(crate) const MAX_CHECK_ERROR: usize = 4096;
/// The longest name, title, version or id of what an agent says it is, and
/// of a model or effort it offers, in characters; and the longest description
/// of a way to sign in.
pub(crate) const MAX_AGENT_WORD: usize = 256;
const MAX_CHECK_DESCRIPTION: usize = 1024;
/// The most ways to sign in a check keeps.
const MAX_AUTH_METHODS: usize = 16;

impl AcpCheck {
    /// An agent that started and answered `initialize` with `answer`. What it
    /// says of itself goes through `redact`, as its errors do, and is cut short
    /// where it is longer than any name: it is kept, and shown to whoever
    /// lists the agents.
    pub fn ready(resolved: PathBuf, answer: &crate::protocol::InitializeResponse, redact: impl Fn(&str) -> String) -> Self {
        let caps = &answer.agent_capabilities;
        let said = |text: &str, cap: usize| droppen_base::text::clip(&redact(text), cap);
        let word = |text: &str| said(text, MAX_AGENT_WORD);
        Self {
            resolved_path: Some(resolved.to_string_lossy().into_owned()).into(),
            protocol_version: answer.protocol_version.into(),
            agent_info: answer
                .agent_info
                .as_ref()
                .map(|info| AcpAgentIdentity {
                    name: word(&info.name),
                    title: info.title.as_deref().map(word).into(),
                    version: info.version.as_deref().map(word).into(),
                })
                .into(),
            capabilities: Some(AcpCapabilities {
                load_session: caps.load_session,
                image: caps.prompt_capabilities.image,
                audio: caps.prompt_capabilities.audio,
                embedded_context: caps.prompt_capabilities.embedded_context,
                mcp_http: caps.mcp_capabilities.http,
                mcp_sse: caps.mcp_capabilities.sse,
            })
            .into(),
            auth_methods: (!answer.auth_methods.is_empty())
                .then(|| {
                    answer
                        .auth_methods
                        .iter()
                        .take(MAX_AUTH_METHODS)
                        .map(|method| AcpAuthMethod {
                            id: word(&method.id),
                            name: word(&method.name),
                            description: method.description.as_deref().map(|text| said(text, MAX_CHECK_DESCRIPTION)).into(),
                        })
                        .collect()
                })
                .into(),
            ..Self::ended(AcpCheckState::Ready, None)
        }
    }

    /// A check that ended in `state`, with `error` saying why. The error is
    /// cut to [`MAX_CHECK_ERROR`] bytes; redacting it is the caller's.
    pub fn ended(state: AcpCheckState, error: Option<String>) -> Self {
        let error = error.map(|mut error| {
            if error.len() > MAX_CHECK_ERROR {
                let mut end = MAX_CHECK_ERROR;
                while !error.is_char_boundary(end) {
                    end -= 1;
                }
                error.truncate(end);
                error.push('\u{2026}');
            }
            error
        });
        Self {
            checked_at: droppen_base::time::iso8601(std::time::SystemTime::now()),
            state,
            resolved_path: None.into(),
            protocol_version: None.into(),
            agent_info: None.into(),
            capabilities: None.into(),
            auth_methods: None.into(),
            error: error.into(),
        }
    }

    /// Whether the agent cannot run, as far as this check knows.
    pub fn failed(&self) -> bool {
        self.state != AcpCheckState::Ready
    }

    /// This, without what the agent said: how it ended and what it is, as an
    /// agent's listing reports it.
    fn without_error(self) -> Self {
        Self {
            error: None.into(),
            ..self
        }
    }
}

/// `GET /api/acp/agents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
pub struct AcpAgentList {
    /// The agents sessions can run on, in id order.
    pub agents: Vec<AcpAgentInfo>,
    /// The built-in descriptions, to offer when an agent is added, each with
    /// whether its executable is on this server's `PATH`.
    pub presets: Vec<AcpAgentPreset>,
}

/// The body of `PUT /api/acp/agents/{id}`; every field is a patch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct AcpAgentUpdate {
    /// The name; `""` goes back to the built-in's or the id, absent leaves it alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub name: Optional<String>,
    /// The executable; required unless the agent exists or is a built-in.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub command: Optional<String>,
    /// The arguments; absent leaves them alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub args: Optional<Vec<String>>,
    /// A `KEY=VALUE`-per-line block that replaces every stored variable; `""`
    /// clears them, absent leaves them alone.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub env: Optional<String>,
}

/// What the ACP-agent routes use of the server's state.
#[derive(Clone)]
pub struct AcpAgentState {
    /// Where the agents' configuration lives: the runs' own, so the routes
    /// read the configuration the gated writes change.
    paths: Arc<droppen_instance::paths::Paths>,
    /// The live runs, which check an agent and stop its sessions when it goes:
    /// the ACP provider's own, in `providers`.
    acp: Arc<crate::AcpRuns>,
    /// The providers, whose spawn gate the runs do that under.
    providers: Arc<droppen_provider::ProviderRegistry>,
}
droppen_http::substate!(AcpAgentState);

impl AcpAgentState {
    /// The routes' state over the ACP provider `providers` holds: its runs,
    /// the spawn gate the registry lends them, and the paths they run on, so
    /// all three are one provider's. `None` when it holds no ACP provider.
    pub fn new(providers: Arc<droppen_provider::ProviderRegistry>) -> Option<Self> {
        let acp = providers.provider::<crate::Acp>()?.runs().clone();
        let paths = acp.host.paths.clone();
        Some(Self { paths, acp, providers })
    }
}

/// The ACP agents configured on this machine, and the built-in descriptions.
#[api(
    id = "acp_agents",
    group = "acp",
    summary = "ACP agents",
    responses(200 = "The configured ACP agents, with the names of their extra variables, and the built-in descriptions")
)]
pub async fn acp_agents(State(state): State<AcpAgentState>) -> Json<AcpAgentList> {
    let env = crate::acp_base_env(&state.paths.home);
    Json(AcpAgentList {
        agents: AcpAgentRegistry::of(&state.paths).list().iter().map(AcpAgent::info).collect(),
        presets: presets().iter().map(|preset| preset.looked_up(&env)).collect(),
    })
}

impl AcpAgentState {
    /// The spawn gate, as the provider registry lends it to the ACP provider:
    /// the one place outside the registry that names
    /// [`provider_with_gate`](droppen_provider::ProviderRegistry::provider_with_gate).
    fn gate(&self) -> Result<&droppen_provider::SpawnGate, ApiError> {
        let (_, gate) = self
            .providers
            .provider_with_gate::<crate::Acp>()
            .ok_or_else(|| ApiError::internal("no ACP provider is registered"))?;
        Ok(gate)
    }
}

/// Add an ACP agent or change how it is started. A changed command line or
/// environment renews the processes its sessions run in: one with nothing to
/// do ends now, one with a turn or messages waiting when they are done, and
/// each session's next message starts the agent as it is configured now.
#[api(
    id = "put_acp_agent",
    group = "acp",
    summary = "Add or update an ACP agent",
    responses(200 = "The agent as now configured"),
    errors(400 = "An unusable id, name, executable, argument or environment block")
)]
pub async fn put_acp_agent(
    State(state): State<AcpAgentState>,
    ApiPath(id): ApiPath<String>,
    ApiJson(body): ApiJson<AcpAgentUpdate>,
) -> Result<Json<AcpAgentInfo>, ApiError> {
    let agent = state.acp.reconfigure_acp_agent(state.gate()?, &id, &body).await.map_err(ApiError::bad_request)?;
    Ok(Json(agent.info()))
}

/// Remove an ACP agent. Its sessions stay listed and readable; they cannot be
/// continued until an agent with this id is configured again, which starts
/// their processes afresh: the ones they had, idle by then, are stopped.
/// Refused while a turn of the agent is running, or a message is waiting for
/// one.
#[api(
    id = "delete_acp_agent",
    group = "acp",
    summary = "Remove an ACP agent",
    responses(200 = "The agent is gone; its sessions stay"),
    errors(404 = "No such ACP agent", 409 = "A turn of the agent is running, or a message is waiting for one")
)]
pub async fn delete_acp_agent(State(state): State<AcpAgentState>, ApiPath(id): ApiPath<String>) -> Result<Json<SendResult>, ApiError> {
    let Some(agent) = AcpAgentRegistry::of(&state.paths).get(&id) else {
        return Err(ApiError::not_found("no such ACP agent"));
    };
    match state.acp.remove_acp_agent(state.gate()?, &agent).await {
        Ok(true) => Ok(Json(SendResult { accepted: true })),
        Ok(false) => Err(ApiError::not_found("no such ACP agent")),
        Err(busy) => Err(ApiError::conflict(busy)),
    }
}

/// Check an ACP agent: start it with its environment, send `initialize`, read
/// what it says it is and can do, and stop it. Nothing is sent to a model. The
/// answer is kept as the agent's `lastCheck`.
#[api(
    id = "check_acp_agent",
    group = "acp",
    summary = "Check an ACP agent",
    responses(200 = "What the check found: ready, or why the agent cannot start"),
    errors(404 = "No such ACP agent")
)]
pub async fn check_acp_agent(State(state): State<AcpAgentState>, ApiPath(id): ApiPath<String>) -> Result<Json<AcpCheck>, ApiError> {
    let agent = AcpAgentRegistry::of(&state.paths).get(&id).ok_or_else(|| ApiError::not_found("no such ACP agent"))?;
    let check = state.acp.check_acp_agent(&agent).await;
    agent.record_check(&AcpAgentRegistry::of(&state.paths), &check);
    Ok(Json(check))
}

/// An ACP agent's last check in full: the error it ended with included, which
/// is the agent's own words, the end of its stderr among them. A route of its
/// own so that the list, which every device reads, never carries it.
#[api(
    id = "last_acp_check",
    group = "acp",
    summary = "The last check of an ACP agent",
    responses(200 = "The agent's last check, its error included"),
    errors(404 = "No such ACP agent, or it has not been checked")
)]
pub async fn last_acp_check(State(state): State<AcpAgentState>, ApiPath(id): ApiPath<String>) -> Result<Json<AcpCheck>, ApiError> {
    let agent = AcpAgentRegistry::of(&state.paths).get(&id).ok_or_else(|| ApiError::not_found("no such ACP agent"))?;
    agent
        .last_check
        .map(Json)
        .ok_or_else(|| ApiError::not_found("this ACP agent has not been checked"))
}

impl AcpAgentState {
    /// Register this module's routes.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        AcpAgentState: FromRef<S>,
    {
        router
            .get("/api/acp/agents", acp_agents)
            .put("/api/acp/agents/{id}", put_acp_agent)
            .delete("/api/acp/agents/{id}", delete_acp_agent)
            .post("/api/acp/agents/{id}/check", check_acp_agent)
            .get("/api/acp/agents/{id}/check", last_acp_check)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether `text` names the agents' kv scope: its string, in any quotes
    /// or none, but for the built-in descriptions' file name.
    fn names_the_scope(text: &str) -> bool {
        text.match_indices(AGENTS_SCOPE).any(|(at, word)| !text[at + word.len()..].starts_with(".json"))
    }

    /// The agents' kv scope is named here and nowhere else: a raw write to it
    /// would change an agent without the spawn gate, without renewing its
    /// processes and without forgetting what it offered
    /// (`AcpRuns::reconfigure_acp_agent`, `remove_acp_agent`). Its constant is
    /// private, so the compiler keeps that to this module; this scan keeps its
    /// string here, in Rust or in SQL, in every crate of the server, tests
    /// included: a test seeds an agent through [`crate::testing`].
    #[test]
    fn only_the_registry_names_the_agents_kv_scope() {
        for (text, names) in [
            (r#"db.kv_set("acp-agents", id, &raw)"#, true),
            ("DELETE FROM kv WHERE scope = 'acp-agents'", true),
            (r#"include_str!("acp-agents.json")"#, false),
        ] {
            assert_eq!(names_the_scope(text), names, "{text}");
        }

        fn walk(dir: &std::path::Path, found: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|name| name != "target") {
                        walk(&path, found);
                    }
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    found.push(path);
                }
            }
        }
        let root = std::fs::canonicalize(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).expect("the repository root");
        let mut files = Vec::new();
        for dir in ["crates/droppen-server/src", "crates/droppen-server/tests", "crates"] {
            walk(&root.join(dir), &mut files);
        }
        assert!(files.len() > 100, "the scan reads the server's sources: {} files", files.len());
        let naming: Vec<String> = files
            .iter()
            .filter(|path| names_the_scope(&std::fs::read_to_string(path).expect("source")))
            .map(|path| path.strip_prefix(&root).expect("under the repository root").display().to_string())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        assert_eq!(naming, ["crates/droppen-provider-acp/src/agents.rs"]);
    }

    fn paths() -> (tempfile::TempDir, Paths) {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        (home, paths)
    }

    fn patch(command: Option<&str>, args: Option<&[&str]>, env: Option<&str>) -> AcpAgentUpdate {
        AcpAgentUpdate {
            name: None.into(),
            command: command.map(str::to_owned).into(),
            args: args.map(|args| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>()).into(),
            env: env.map(str::to_owned).into(),
        }
    }

    #[test]
    fn the_built_in_descriptions_are_usable() {
        assert!(!presets().is_empty());
        let mut ids: Vec<&str> = presets().iter().map(|preset| preset.id.as_str()).collect();
        for preset in presets() {
            assert!(valid_agent_id(&preset.id), "{}", preset.id);
            assert!(!preset.name.is_empty() && !preset.command.is_empty(), "{preset:?}");
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), presets().len(), "ids are unique");
    }

    #[test]
    fn nothing_stored_is_no_agent() {
        let (_home, paths) = paths();
        let agents = AcpAgentRegistry::of(&paths);
        assert!(agents.list().is_empty());
        assert!(agents.get("bub").is_none(), "a built-in is offered, not run");
    }

    #[test]
    fn values_are_kept_and_never_reported() {
        let (_home, paths) = paths();
        let agents = AcpAgentRegistry::of(&paths);
        agents
            .update(
                "mine",
                &AcpAgentUpdate {
                    name: Some(" My agent ".to_string()).into(),
                    ..patch(
                        Some(" /opt/agent/bin/agent "),
                        Some(&["acp", "--stdio"]),
                        Some("AGENT_MODEL=openai:gpt-5\nexport AGENT_API_KEY=\"sk-secret\""),
                    )
                },
            )
            .expect("saved");
        let stored = agents.get("mine").expect("configured");
        assert_eq!(stored.name, "My agent");
        assert_eq!(stored.program(), PathBuf::from("/opt/agent/bin/agent"));
        assert_eq!(stored.args, vec!["acp", "--stdio"]);
        let info = serde_json::to_string(&stored.info()).unwrap();
        assert!(info.contains("AGENT_API_KEY"), "{info}");
        assert!(!info.contains("sk-secret"), "a value never reaches a client: {info}");
        let env = stored.environment(Env::from([("HOME".to_string(), "/h".to_string())]));
        assert_eq!(env.get("AGENT_API_KEY").map(String::as_str), Some("sk-secret"));
        assert_eq!(env.get("HOME").map(String::as_str), Some("/h"));
    }

    #[test]
    fn two_agents_are_kept_apart() {
        let (_home, paths) = paths();
        let agents = AcpAgentRegistry::of(&paths);
        agents.update("one", &patch(Some("/x/one"), Some(&["acp"]), Some("A=1"))).expect("saved");
        agents.update("two", &patch(Some("/x/two"), None, Some("B=2"))).expect("saved");
        let listed: Vec<(String, String)> = agents.list().into_iter().map(|agent| (agent.id, agent.command)).collect();
        assert_eq!(listed, vec![("one".into(), "/x/one".into()), ("two".into(), "/x/two".into())]);
        assert_eq!(agents.get("one").unwrap().info().env_names, vec!["A"]);
        assert_eq!(agents.get("two").unwrap().info().env_names, vec!["B"]);
        assert_eq!(agents.get("two").unwrap().name, "two", "a name left empty is the id");
        assert!(agents.remove("one"));
        assert!(!agents.remove("one"), "gone already");
        assert!(agents.get("one").is_none());
        assert!(agents.get("two").is_some(), "the other stays");
    }

    #[test]
    fn a_built_in_is_added_from_its_description() {
        let (_home, paths) = paths();
        let agents = AcpAgentRegistry::of(&paths);
        let bub = presets().iter().find(|preset| preset.id == "bub").expect("bub is built in");
        let added = agents.update("bub", &patch(None, None, Some("BUB_MODEL=x"))).expect("saved");
        assert_eq!((added.name.as_str(), added.command.as_str()), (bub.name.as_str(), bub.command.as_str()));
        assert_eq!(added.args, bub.args);
        assert_eq!(added.info().homepage, bub.homepage);
        // Its own name and command line, once changed, are the user's.
        agents.update("bub", &patch(Some("/home/me/.venv/bin/bub"), None, None)).expect("saved");
        assert_eq!(agents.get("bub").unwrap().command, "/home/me/.venv/bin/bub");
        assert_eq!(agents.get("bub").unwrap().info().env_names, vec!["BUB_MODEL"]);
    }

    #[test]
    fn an_absent_field_is_left_alone_and_an_empty_one_clears() {
        let (_home, paths) = paths();
        let agents = AcpAgentRegistry::of(&paths);
        agents.update("x", &patch(Some("/x/agent"), Some(&["acp"]), Some("A=1"))).expect("saved");
        agents.update("x", &patch(None, None, None)).expect("saved");
        let stored = agents.get("x").unwrap();
        assert_eq!((stored.command.as_str(), stored.args.clone(), stored.info().env_names), ("/x/agent", vec!["acp".to_string()], vec!["A".to_string()]));
        agents.update("x", &patch(None, Some(&[]), Some("  \n# nothing\n"))).expect("saved");
        let stored = agents.get("x").unwrap();
        assert!(stored.args.is_empty() && stored.env.is_empty());
    }

    #[test]
    fn what_cannot_run_or_would_move_the_child_is_refused() {
        let (_home, paths) = paths();
        let agents = AcpAgentRegistry::of(&paths);
        assert!(agents.update("x", &patch(None, None, None)).is_err(), "a new agent needs an executable");
        assert!(agents.update("x", &patch(Some(" "), None, None)).is_err());
        assert!(agents.update("../x", &patch(Some("/x"), None, None)).is_err());
        assert!(agents.update("X", &patch(Some("/x"), None, None)).is_err());
        assert!(agents.update("x", &patch(Some("/x"), None, Some("PATH=/tmp"))).is_err());
        assert!(agents.update("x", &patch(Some("/x"), None, Some("not a pair"))).is_err());
        assert!(agents.update("x", &patch(Some("agent\nrm -rf /"), None, None)).is_err());
        assert!(agents.update("x", &patch(Some("/x"), Some(&["a\nb"]), None)).is_err());
        for relative in ["bin/agent", "./agent", "~/bin/agent"] {
            assert!(agents.update("x", &patch(Some(relative), None, None)).is_err(), "{relative}");
        }
        assert!(agents.list().is_empty(), "a refusal stores nothing");
        agents.update("y", &patch(Some("agent"), None, None)).expect("a command name is looked up on PATH");
        assert!(agents.remove("y"));
        agents.update("x", &patch(Some("/x"), None, None)).expect("saved");
        assert!(agents.update("x", &patch(Some(""), None, None)).is_err(), "removing is a delete, not an empty executable");
        assert_eq!(agents.get("x").unwrap().command, "/x");
    }

    #[test]
    fn a_check_is_kept_until_the_command_line_or_environment_changes() {
        let (_home, paths) = paths();
        let agents = AcpAgentRegistry::of(&paths);
        agents.update("x", &patch(Some("/x/agent"), Some(&["acp"]), Some("KEY=a-long-secret"))).expect("saved");
        let configured = agents.get("x").unwrap();
        assert!(configured.last_check.is_none(), "nothing checked yet");
        let found = AcpCheck::ended(AcpCheckState::NotFound, Some("gone".into()));
        assert!(configured.record_check(&agents, &found));
        assert_eq!(agent_check(&agents, "x"), Some(AcpCheckState::NotFound));
        assert_eq!(agents.get("x").unwrap().last_check.and_then(|check| check.error.0), Some("gone".into()));
        assert_eq!(agents.get("x").unwrap().info().last_check.0.map(|check| check.error.0), Some(None), "a listing leaves it out");

        // A new name is the same process: the check stands.
        agents.update("x", &AcpAgentUpdate { name: Some("Renamed".into()).into(), ..AcpAgentUpdate::default() }).expect("saved");
        assert_eq!(agent_check(&agents, "x"), Some(AcpCheckState::NotFound));
        // Another environment is another process: it is forgotten.
        agents.update("x", &patch(None, None, Some("KEY=other"))).expect("saved");
        assert_eq!(agent_check(&agents, "x"), None);

        // A check of what was configured before an edit is not kept after it.
        let before = agents.get("x").unwrap();
        agents.update("x", &patch(Some("/y/agent"), None, None)).expect("saved");
        assert!(!before.record_check(&agents, &found), "it describes a command line that is gone");
        assert_eq!(agent_check(&agents, "x"), None);
    }

    fn agent_check(agents: &AcpAgentRegistry, id: &str) -> Option<AcpCheckState> {
        agents.get(id).and_then(|agent| agent.last_check).map(|check| check.state)
    }

    #[test]
    fn a_check_error_is_bounded_and_says_nothing_of_the_values() {
        let long = AcpCheck::ended(AcpCheckState::Failed, Some("é".repeat(MAX_CHECK_ERROR)));
        assert!(long.failed());
        let error = long.error.0.expect("an error");
        assert!(error.len() <= MAX_CHECK_ERROR + '\u{2026}'.len_utf8(), "{}", error.len());
        let agent = AcpAgent {
            id: "x".into(),
            name: "X".into(),
            command: "/x".into(),
            args: vec![],
            env: vec![
                EnvVar { key: "SHORT".into(), value: "ab".into() },
                EnvVar { key: "KEY".into(), value: "secret-value".into() },
                EnvVar { key: "LONGER".into(), value: "secret-value-2".into() },
            ],
            last_check: None,
        };
        assert_eq!(
            agent.without_values("ab: secret-value-2, then secret-value"),
            "ab: [redacted], then [redacted]",
            "the longest first, the short ones left alone"
        );
    }

    /// What the agent says of itself is kept and listed: it is redacted as
    /// its errors are, and no longer than a name.
    #[test]
    fn what_a_ready_agent_says_of_itself_is_redacted_and_bounded() {
        let answer = crate::protocol::InitializeResponse::read(&serde_json::json!({
            "protocolVersion": 1,
            "agentInfo": {"name": "agent", "title": "for key-1234567890", "version": "x".repeat(MAX_AGENT_WORD * 2)},
            "authMethods": (0..MAX_AUTH_METHODS * 2).map(|i| serde_json::json!({"id": format!("m{i}"), "name": "key-1234567890"})).collect::<Vec<_>>(),
        }));
        let check = AcpCheck::ready(PathBuf::from("/x/agent"), &answer, |text| text.replace("key-1234567890", "[redacted]"));
        let info = check.agent_info.0.expect("what it is");
        assert_eq!(info.title.0.as_deref(), Some("for [redacted]"));
        assert_eq!(info.version.0.map(|version| version.chars().count()), Some(MAX_AGENT_WORD));
        let methods = check.auth_methods.0.expect("ways to sign in");
        assert_eq!(methods.len(), MAX_AUTH_METHODS);
        assert!(methods.iter().all(|method| method.name == "[redacted]"), "{methods:?}");
    }

    #[test]
    fn a_preset_says_whether_its_executable_is_on_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let preset = presets().first().expect("a built-in").clone();
        let env = Env::from([("PATH".to_string(), dir.path().to_string_lossy().into_owned())]);
        assert!(!preset.looked_up(&env).on_path);
        let program = dir.path().join(&preset.command);
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(preset.looked_up(&env).on_path);
    }
}
