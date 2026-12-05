//! Agents driven over the Agent Client Protocol: one agent process per
//! session, spoken to over stdio.
//!
//! [ACP](https://agentclientprotocol.com) is JSON-RPC 2.0, one message per
//! line. This server is its client half ([`conn`] for the wire, [`crate::protocol`]
//! for the messages), and uses the part of the protocol that holds a
//! conversation:
//!
//! * `initialize`, advertising the file and terminal methods: an agent may run
//!   its shell and file tools through the client, and [`client`] is that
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
mod client;
mod conn;
mod driver;
pub mod models;
pub mod protocol;
pub mod sessions;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
mod turbo;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_provider::common::{new_uuid, session_workdir, QueueOutcome, ResidentState};
use droppen_provider::{AccountChoice, Capabilities, DriverStatesBuilder, InjectError, InjectionRegistry, PermissionOutcome, PermissionReply, Placement, Provider, ProviderRuns, Run, RunHost, SendOptions, SendTo, Sent, SpawnDecoration, SpawnGate, SpawnPermit, StartAt, WrittenAt};
use futures_util::future::BoxFuture;
use crate::protocol::{category, option_for, ConfigOption, InitializeResponse, SessionModes};
use crate::agents::{AcpAgent, AcpAgentRegistry, AcpCheck, AcpCheckState};
use crate::sessions::{has_conversation, read_header, AcpTranscripts, Record, Translator};
use droppen_sessions::{Injection, SessionSummary, Source};
use droppen_http::error::ApiError;
use droppen_base::process_env::{clean_env_bare, resolve_on_path, Env};
use droppen_instance::paths::Paths;
use droppen_sessions::util::{McpNotice, McpNoticeReason};
use client::Client;
use conn::Conn;
pub(crate) use driver::Handle;
use driver::{Cmd, Delivery, Driver, Message, Process, State, StderrTail};
use serde_json::Value;
use tokio::sync::mpsc;

/// How long an agent may take to start and open a session.
///
/// Generous: `initialize` may import a whole framework and its plugins (an
/// agent may be a Python program), and `session/load` reads and replays the
/// whole history.
const START_TIMEOUT: Duration = Duration::from_secs(120);

/// How long opening a session with extra MCP servers may take in all: each of
/// its at most three tries has [`START_TIMEOUT`] ([`conn::Conn::open`]).
const OPEN_TIMEOUT: Duration = Duration::from_secs(4 * 120);

/// How long opening a session given the `extra` MCP servers may take.
fn open_timeout<T>(extra: &[T]) -> Duration {
    if extra.is_empty() {
        START_TIMEOUT
    } else {
        OPEN_TIMEOUT
    }
}

/// What to do when an agent cannot be started, said after the reason.
const INSTALL_HINT: &str = "Check its executable and arguments in Settings";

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
/// ([`AcpOffered::found_nothing`]): long enough that picks made of it in a row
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

/// The fallback prompt text formatting for attachments when an agent lacks
/// native multimodal / embedded-resource prompt capabilities.
#[cfg(test)]
fn prompt_text(text: &str, images: &[String], files: &[String]) -> String {
    let attached: Vec<&String> = images.iter().chain(files).collect();
    if attached.is_empty() {
        return text.to_string();
    }
    let list = attached.iter().map(|path| format!("- {path}")).collect::<Vec<_>>().join("\n");
    format!("{text}\n\n[{} attached file(s):]\n{list}", attached.len())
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
    // Turbo is not one of the agent's modes but a flag on the session's
    // process, offered only where that flag is known ([`turbo::skip`]).
    let permission = match permission {
        Some(wanted) if turbo::is(wanted) => {
            if turbo::skip(agent).is_none() {
                return Err(InjectError::message(format!(
                    "{} has no Turbo: no flag to skip its permission prompts is known for it",
                    agent.name
                )));
            }
            None
        }
        other => other,
    };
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
    let mode = permission.filter(|picked| !turbo::is(picked));
    check_choice(agent, offered, modes, model, effort, permission)
        .and_then(|()| {
            if !known || !offered.is_empty() || modes.is_some() {
                return Ok(());
            }
            let what = match (model, effort, mode) {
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
///
/// Turbo is validated against the static [`turbo::skip`] table rather than the
/// agent's option probe, so a stored-only Turbo pick does not require probing.
fn has_cold_picks(picks: &droppen_provider::Picks, chat: bool) -> bool {
    fn non_empty(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim).filter(|v| !v.is_empty())
    }
    let has_model = non_empty(&picks.model).is_some();
    let has_effort = non_empty(&picks.effort).is_some();
    let has_mode = !chat && non_empty(&picks.permission).is_some_and(|p| !turbo::is(p));
    has_model || has_effort || has_mode
}

/// Fill settings left open on a cold ACP reopen from the session's persisted
/// picks, validating every candidate against the target model's own ladder
/// ([`check_choice`] + [`check_switched_effort`], never clamping).
///
/// Restores explicitly persisted Turbo (when the agent supports [`turbo::skip`])
/// and explicitly persisted dangerous modes (such as `yolo`, when advertised by
/// the agent). Any stored pick that can no longer be applied is skipped and
/// returned as a user-visible notice for the session transcript (#770 N7).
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
            if turbo::is(permission) {
                if turbo::skip(agent).is_some() {
                    message.permission = Some(droppen_provider::models::TURBO_PERMISSION.to_owned());
                } else {
                    tracing::warn!(
                        agent = %agent.id,
                        permission,
                        "skipping stored Turbo permission on cold resume because this agent does not support Turbo"
                    );
                    outcome.skipped_permission = true;
                    outcome.notices.push(format!(
                        "Skipped saved Turbo mode on resume because {} does not support Turbo.",
                        agent.name
                    ));
                }
            } else {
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
    }
    outcome
}
/// Append the standard user and system tool directories (`~/.local/bin`,
/// Homebrew, etc.) after `current`, preserving `current`'s order and
/// deduplicating entries.
fn augment_path(current: &str, home: &Path) -> String {
    let mut dirs: Vec<String> = current.split(':').filter(|dir| !dir.is_empty()).map(str::to_string).collect();
    let mut seen: std::collections::HashSet<String> = dirs.iter().cloned().collect();
    for dir in droppen_search_path::base_dirs(home) {
        let dir = dir.to_string_lossy().into_owned();
        if seen.insert(dir.clone()) {
            dirs.push(dir);
        }
    }
    dirs.join(":")
}

/// The base environment for looking up, checking and launching an ACP agent:
/// [`clean_env_bare`] with standard user/system tool directories (such as
/// `~/.local/bin` and Homebrew) appended as fallback on `PATH` so CLIs
/// installed outside a minimal launchd/systemd `PATH` are still found.
pub(crate) fn acp_base_env(home: &Path) -> Env {
    let mut env = clean_env_bare();
    let current = env.get("PATH").map(String::as_str).unwrap_or("");
    let augmented = augment_path(current, home);
    if !augmented.is_empty() {
        env.insert("PATH".to_string(), augmented);
    }
    env
}

/// An agent process, started and connected, before any session is open.
struct Started {
    process: Process,
    stderr: StderrTail,
    client: Arc<Client>,
    conn: Conn,
}

/// Start `agent` in `workdir` for a session, and connect to it: only under a
/// permit, which a start takes under the spawn gate.
///
/// `extra` goes after the agent's own arguments, on this process only: Turbo's
/// skip-all flag ([`turbo::skip`]), never written into the agent's settings.
async fn start(agent: &AcpAgent, workdir: &Path, paths: &Paths, _permit: &SpawnPermit<'_>, extra: &[&str]) -> Result<Started, InjectError> {
    launch(agent, workdir, paths, extra).await
}

/// Start `agent` in a scratch directory, to ask it something: no session, so
/// no permit and no gate.
async fn start_scratch(agent: &AcpAgent, scratch: &ScratchDir, paths: &Paths) -> Result<Started, InjectError> {
    launch(agent, scratch.path(), paths, &[]).await
}

/// Start `agent` in `workdir` and connect to it: its command line, over stdio,
/// with its variables laid over the server's clean environment, in a process
/// group of its own ([`Process`]).
async fn launch(agent: &AcpAgent, workdir: &Path, paths: &Paths, extra: &[&str]) -> Result<Started, InjectError> {
    let home = &paths.home;
    let program = agent.program();
    if program.as_os_str().is_empty() {
        return Err(InjectError::message(format!("{} has no executable. {INSTALL_HINT}", agent.name)));
    }
    let base_env = agent.environment(clean_env_bare());
    // Keep the server's exact `clean_env_bare()` PATH whenever the executable is
    // already reachable there (explicit path or already on PATH), and only
    // append the `droppen-search-path` fallback directories (`~/.local/bin`,
    // Homebrew, …) when a bare command is found via that fallback.
    let (resolved, env) = match resolve_on_path(agent.command.trim(), &base_env) {
        Some(path) => (path, base_env),
        None => {
            let fallback_env = agent.environment(acp_base_env(home));
            match resolve_on_path(agent.command.trim(), &fallback_env) {
                Some(path) => (path, fallback_env),
                None => (program.clone(), base_env),
            }
        }
    };
    let mut child = tokio::process::Command::new(&resolved)
        .args(&agent.args)
        .args(extra)
        .current_dir(workdir)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            InjectError::message(format!(
                "cannot start {} ({}): {error}. {INSTALL_HINT}",
                agent.name,
                program.display(),
            ))
        })?;
    let stderr = StderrTail::follow(child.stderr.take().expect("piped stderr"));
    let client = Client::new(workdir.to_path_buf(), env, client::FsGuard::of(paths));
    let conn = Conn::start(
        child.stdin.take().expect("piped stdin"),
        child.stdout.take().expect("piped stdout"),
        client.clone(),
    )
    .await?;
    Ok(Started {
        process: Process::new(child),
        stderr,
        client,
        conn,
    })
}

impl Started {
    /// End a process that did not get as far as a driver, quietly.
    async fn end(mut self) {
        self.client.kill_all();
        self.process.kill().await;
    }

    /// End a process that did not get as far as a driver, and say why.
    async fn fail(mut self, runs: &AcpRuns, agent: &AcpAgent, reason: String) -> InjectError {
        self.client.kill_all();
        self.process.kill().await;
        let tail = self.stderr.settled().await;
        let said = if tail.is_empty() { reason } else { format!("{reason}\n{tail}") };
        InjectError::message(runs.redact_acp(agent, &format!("cannot start {}: {said}", agent.name)))
    }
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
        let mut servers = self.runs.acp_servers.lock().unwrap();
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
    started: Started,
    transcript: driver::Transcript,
    options: Vec<ConfigOption>,
    /// Its `models.availableModels`, for each model's own effort ladder.
    available_models: Vec<String>,
    modes: Option<SessionModes>,
    /// Where it runs, which a restart for Turbo reopens it in.
    workdir: PathBuf,
    /// Its process runs with Turbo's skip-all flag.
    turbo: bool,
    /// Turbo was asked for and its flag would not run: the process runs without.
    turbo_failed: bool,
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

/// What a fresh session of an ACP agent offered: its configuration options,
/// optional `models.availableModels` ids, and optional legacy `modes`.
#[derive(Debug, Clone, Default)]
pub(crate) struct AcpOffered {
    /// The session's configuration options (`model`, `thought_level`, `mode`, …).
    pub(crate) options: Vec<ConfigOption>,
    /// Optional `models.availableModels[].modelId` entries reported alongside
    /// `configOptions`, used to derive per-model effort ladders.
    pub(crate) available_models: Vec<String>,
    /// Optional legacy top-level `modes` block.
    pub(crate) modes: Option<SessionModes>,
    /// When a probe found it offers nothing: remembered for
    /// [`EMPTY_OFFER_TTL`] only, as an agent may offer nothing just for a while
    /// (signed out, say).
    pub(crate) found_nothing: Option<std::time::Instant>,
}

impl AcpOffered {
    /// Whether it offers nothing: no option, and no legacy mode.
    pub(crate) fn is_empty(&self) -> bool {
        self.options.is_empty() && self.modes.is_none()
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
    /// session id and [`McpNoticeReason`], so a session reopened as it was is
    /// not told again ([`AcpRuns::mcp_notices`]).
    mcp_noticed: Mutex<HashMap<(String, McpNoticeReason), Vec<String>>>,
    /// What each ACP agent last said it offers, by agent id: its model list
    /// and effort ladder, for the composer; see [`AcpRuns::acp_options`].
    acp_options: Mutex<HashMap<String, AcpOffered>>,
    /// Serializes each agent's probes, so a page asking twice starts one
    /// process, not two.
    acp_probes: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Explicit override for post-turn idle grace (`None` reads live
    /// `scope::PREFS`; `Some(None)` disables; `Some(Some(d))` overrides base grace).
    idle_exit_override: Mutex<Option<Option<Duration>>>,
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
        let runs = Arc::new(Self {
            host,
            decoration,
            acp_servers: Mutex::new(HashMap::new()),
            mcp_noticed: Mutex::new(HashMap::new()),
            acp_options: Mutex::new(HashMap::new()),
            acp_probes: Mutex::new(HashMap::new()),
            idle_exit_override: Mutex::new(droppen_provider::idle_exit::parse_env_idle_ms(
                droppen_base::env::var(droppen_provider::idle_exit::ENV_VAR).as_deref(),
            )),
            process_cache: droppen_provider::children::ProcessTableCache::default(),
            #[cfg(test)]
            child_block_cap_override: Mutex::new(None),
            #[cfg(test)]
            open_try_override: Mutex::new(None),
        });
        runs
    }

    /// How long one try at opening a session with its extra MCP servers may
    /// take ([`conn::Conn::open`]).
    fn open_try(&self) -> Duration {
        #[cfg(test)]
        {
            let limit = *self.open_try_override.lock().unwrap();
            if let Some(limit) = limit {
                return limit;
            }
        }
        START_TIMEOUT
    }

    /// Open the session in `started` (`reopen`, or a new one in `workdir`),
    /// given the host's `mcp_servers` and the `extra` ones. A try with the
    /// extra ones that ran out of time ends `started`, which may still be on
    /// it, and the session is opened without them in the process `restart`
    /// starts, the servers said to be left out.
    #[allow(clippy::too_many_arguments)]
    async fn open_in<F, Fut>(
        &self,
        mut started: Started,
        agent: &AcpAgent,
        workdir: &Path,
        reopen: Option<&str>,
        mcp_servers: Vec<droppen_provider::StdioMcpServer>,
        extra: droppen_provider::ExtraMcp,
        restart: F,
    ) -> Result<(Started, conn::Opened), InjectError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Started, InjectError>>,
    {
        let late = || {
            let doing = if reopen.is_some() { "reopen" } else { "open" };
            format!("{} did not {doing} the session in time", agent.name)
        };
        let names: Vec<String> = extra.servers.iter().map(|server| server.name.clone()).collect();
        let opening = started.conn.open(reopen, workdir, mcp_servers.clone(), extra.servers, self.open_try());
        match tokio::time::timeout(open_timeout(&names), opening).await {
            Ok(Ok(mut opened)) => {
                opened.unsupported = extra.unsupported;
                opened.lease = extra.lease;
                Ok((started, opened))
            }
            Ok(Err(error)) if conn::timed_out(&error) => {
                tracing::warn!(agent = %agent.id, servers = %names.join(","), "acp: the agent took too long to open the session with its extra MCP servers; starting it again without them");
                started.end().await;
                let mut started = restart().await?;
                match tokio::time::timeout(START_TIMEOUT, started.conn.open(reopen, workdir, mcp_servers, Vec::new(), START_TIMEOUT)).await {
                    Ok(Ok(mut opened)) => {
                        opened.dropped = names;
                        opened.unsupported = extra.unsupported;
                        Ok((started, opened))
                    }
                    failed => {
                        let reason = match failed {
                            Ok(Err(error)) => error.to_string(),
                            _ => late(),
                        };
                        Err(started.fail(self, agent, reason).await)
                    }
                }
            }
            failed => {
                let reason = match failed {
                    Ok(Err(error)) => error.to_string(),
                    _ => late(),
                };
                Err(started.fail(self, agent, reason).await)
            }
        }
    }

    /// Current effective post-turn idle grace for ACP session `id`.
    pub(crate) fn effective_idle_grace(&self, id: &str) -> Option<Duration> {
        let env_override = *self.idle_exit_override.lock().expect("idle_exit_override poisoned");
        droppen_provider::idle_exit::effective_grace(&self.host.paths, env_override, Source::Acp, id)
    }

    /// Whether `DROPPEN_RESIDENT_IDLE_MS=0` explicitly disabled idle exit process-wide.
    pub(crate) fn is_idle_disabled_by_env(&self) -> bool {
        *self.idle_exit_override.lock().expect("idle_exit_override poisoned") == Some(None)
    }

    /// Whether an explicit `DROPPEN_RESIDENT_IDLE_MS` override is active.
    pub(crate) fn has_idle_env_override(&self) -> bool {
        self.idle_exit_override.lock().expect("idle_exit_override poisoned").is_some()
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
        *self.idle_exit_override.lock().expect("idle_exit_override poisoned") = value;
        droppen_provider::idle_exit::notify_changed();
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

    fn readable(&self, _record: &droppen_provider::runs::RunRecord) -> bool {
        true
    }

    // No ACP run names a shim: an agent is not started behind one.
    fn attach(self: Arc<Self>, record: droppen_provider::runs::RunRecord, _sidecars: droppen_provider::shim::Sidecars, _link: droppen_provider::shim::Link, _lease: droppen_provider::gate::SessionLease) {
        tracing::warn!(session = %record.session_id, "an ACP run names a shim; it is let go");
    }

    fn was_cut_short<'a>(&'a self, _record: &'a droppen_provider::runs::RunRecord) -> BoxFuture<'a, bool> {
        Box::pin(std::future::ready(false))
    }

    fn last_write<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Option<std::time::Instant>> {
        Box::pin(async move { AcpTranscripts::of(&self.host.paths).locate(id).await?.1.written_at().await })
    }

    fn permission_holders(&self) -> Vec<String> {
        self.acp_servers
            .lock()
            .unwrap()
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

    // An agent runs on its own configuration and takes no account.
    fn continue_on_account<'a>(&'a self, _id: &'a str, _new_id: &'a str) -> BoxFuture<'a, Result<std::path::PathBuf, droppen_provider::ContinueError>> {
        Box::pin(std::future::ready(Err(droppen_provider::ContinueError::Unsupported)))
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
    // (`AcpTranscripts::agent_dir`), so it is held to `valid_agent_id` before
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

    /// A pick into or out of Turbo restarts the session's running process
    /// with or without the agent's skip-all flag, once no turn is in flight
    /// ([`Handle::pick`]); a pick of Turbo also tries the flag again after it
    /// failed. When no process is running and the user explicitly picks a
    /// non-Turbo mode, records the change in the transcript so the UI reflects
    /// the current mode immediately (including leaving Turbo or `yolo`).
    fn permission_picked(&self, id: &str, permission: &str) {
        if let Some(handle) = self.runs.acp_handle(id).filter(Handle::alive) {
            handle.pick(permission, true);
            return;
        }
        if !turbo::is(permission) {
            let runs = self.runs.clone();
            let id = id.to_string();
            let permission = permission.to_string();
            tokio::spawn(async move {
                runs.record_offline_permission_change(&id, Some(&permission)).await;
            });
        }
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
    // anew: an idle one's process ends now, and its next message starts one;
    // a busy one's is started anew between turns, its session reloaded, as a
    // switch of Turbo does. No message is refused for it.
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
        let acp: Vec<(String, Handle)> = self.acp_servers.lock().unwrap().iter().map(|(key, h)| (key.clone(), h.clone())).collect();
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
    pub(crate) async fn acp_options(self: &Arc<Self>, agent: &AcpAgent) -> Result<AcpOffered, InjectError> {
        if let Some(offered) = self.remembered(&agent.id) {
            return Ok(offered);
        }
        // One probe per agent at a time: a page that asks twice gets the first
        // answer, and a slow agent does not hold up another's list.
        let gate = self.acp_probes.lock().unwrap().entry(agent.id.clone()).or_default().clone();
        let _probing = gate.lock().await;
        if let Some(offered) = self.remembered(&agent.id) {
            return Ok(offered);
        }
        let scratch = scratch("probe").map_err(|error| InjectError::Internal(error.to_string()))?;
        let mut offered = self.probe(agent, &scratch).await?;
        // An agent that offers nothing is remembered as such too, rather than
        // asked again for every pick made of it — for a while.
        if offered.is_empty() {
            offered.found_nothing = Some(std::time::Instant::now());
        }
        self.acp_options.lock().unwrap().insert(agent.id.clone(), offered.clone());
        Ok(offered)
    }

    /// What the agent `agent` is remembered to offer: nothing remembered, or a
    /// probe's word that it offers nothing once [`EMPTY_OFFER_TTL`] is over,
    /// is `None`.
    fn remembered(&self, agent: &str) -> Option<AcpOffered> {
        self.acp_options
            .lock()
            .unwrap()
            .get(agent)
            .filter(|offered| offered.found_nothing.is_none_or(|at| at.elapsed() < EMPTY_OFFER_TTL))
            .cloned()
    }

    async fn probe(&self, agent: &AcpAgent, scratch: &ScratchDir) -> Result<AcpOffered, InjectError> {
        let mut started = start_scratch(agent, scratch, &self.host.paths).await?;
        #[cfg(test)]
        self.host.step("agent probed", Source::Acp, None);
        // Only answers are read: what else the agent says is dropped as it
        // arrives rather than kept.
        started.conn.events.close();
        let opened = tokio::time::timeout(START_TIMEOUT, started.conn.open(None, scratch.path(), Vec::new(), Vec::new(), START_TIMEOUT)).await;
        let opened = match opened {
            Ok(Ok(opened)) => opened,
            failed => {
                let reason = match failed {
                    Ok(Err(error)) => error.to_string(),
                    _ => format!("{} did not open a session in time", agent.name),
                };
                return Err(started.fail(self, agent, reason).await);
            }
        };
        // Within a bound: an agent that never answers it is closed regardless.
        let _ = tokio::time::timeout(Duration::from_secs(10), started.conn.close_session(&opened.id)).await;
        started.conn.close().await;
        started.process.end(Duration::from_secs(10)).await;
        Ok(AcpOffered {
            options: opened.options,
            available_models: opened.available_models,
            modes: opened.modes,
            found_nothing: None,
        })
    }

    /// What the agent `agent` offers, as a fresh session reports it.
    pub(crate) fn remember_acp_options(
        &self,
        agent: &str,
        options: &[ConfigOption],
        available_models: &[String],
        modes: Option<&SessionModes>,
    ) {
        if !options.is_empty() || modes.is_some() {
            self.acp_options.lock().unwrap().insert(
                agent.to_string(),
                AcpOffered {
                    options: options.to_vec(),
                    available_models: available_models.to_vec(),
                    modes: modes.cloned(),
                    found_nothing: None,
                },
            );
        }
    }

    /// Forget what the agent `agent` offers: its settings changed, so the next
    /// start may run a different configuration.
    pub(crate) fn forget_acp_options(&self, agent: &str) {
        self.acp_options.lock().unwrap().remove(agent);
    }

    /// What the agent `agent` last offered: its options, its models' own
    /// ladders and its legacy modes; `None` when that is not known.
    fn offered(&self, agent: &str) -> Option<AcpOffered> {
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
        // Turbo alone is checked against a flag, not against what the agent offers.
        let mode = message.permission.as_deref().is_some_and(|picked| !turbo::is(picked));
        let explicit_picks = message.model.is_some() || message.effort.is_some() || mode;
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
        self.acp_servers.lock().unwrap().values().any(|handle| handle.runs_on(agent) && handle.busy())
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

    /// The instance's extra MCP servers session `id` of `agent` is given, as
    /// bridges ([`droppen_provider::SpawnDecoration::extra_mcp_servers`]). How
    /// many and which goes to the log; nothing of what they reach does.
    pub(crate) async fn extra_mcp_servers(&self, id: &str, agent: &AcpAgent) -> droppen_provider::ExtraMcp {
        let extra = self.decoration.extra_mcp_servers(Source::Acp, id, &agent.id).await;
        if !extra.servers.is_empty() {
            let names: Vec<&str> = extra.servers.iter().map(|server| server.name.as_str()).collect();
            tracing::info!(session = %id, agent = %agent.id, count = names.len(), servers = %names.join(","), "acp: attaching extra MCP servers");
        }
        extra
    }

    /// What session `id` is to be told about the extra MCP servers it runs
    /// without: the agent refused `dropped`, and `unsupported` run a local
    /// command, which sessions are not given yet. Each reason is said once
    /// for as long as its servers stay the same, so a session reopened as it
    /// was is not told again; the `stdio` ones also go to the log, by name.
    pub(crate) fn mcp_notices(&self, id: &str, dropped: &[String], unsupported: &[String]) -> Vec<McpNotice> {
        let mut noticed = self.mcp_noticed.lock().unwrap();
        let mut notices = Vec::new();
        for (reason, servers) in [(McpNoticeReason::AgentRefused, dropped), (McpNoticeReason::StdioUnsupported, unsupported)] {
            let said = noticed.entry((id.to_string(), reason)).or_default();
            if said.as_slice() == servers {
                continue;
            }
            *said = servers.to_vec();
            if servers.is_empty() {
                continue;
            }
            if reason == McpNoticeReason::StdioUnsupported {
                tracing::info!(session = %id, servers = %servers.join(","), reason = "stdio extra MCP servers are not given to sessions yet", "acp: extra MCP servers left out");
            }
            notices.push(McpNotice { reason, servers: servers.to_vec() });
        }
        notices
    }

    /// End the processes `agent`'s sessions run in, so each one's next message
    /// starts the agent as it is configured now. One with nothing to do is
    /// stopped now; one with a turn running, or messages waiting, ends when
    /// they are done. Under the spawn gate, so no message is handed to a
    /// process in between ([`Handle::takes_messages`]).
    fn renew_acp_processes(&self, agent: &str) {
        self.renew_processes_of(|handle| handle.runs_on(agent));
    }

    /// Give the sessions `which` picks their extra MCP servers anew
    /// ([`Handle::refresh_mcp`]): one with nothing to do, and no terminal
    /// running, ends now; any other is started anew before its next turn.
    /// Under the spawn gate, so a process starting meanwhile is among them.
    fn refresh_mcp_of(&self, which: impl Fn(&Handle) -> bool) {
        for handle in self.acp_servers.lock().unwrap().values() {
            if which(handle) && handle.alive() {
                handle.refresh_mcp();
            }
        }
    }

    /// [`AcpRuns::renew_acp_processes`], for the sessions `which` picks.
    fn renew_processes_of(&self, which: impl Fn(&Handle) -> bool) {
        for handle in self.acp_servers.lock().unwrap().values() {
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
        let mut started = match start_scratch(agent, &scratch, &self.host.paths).await {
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
        self.acp_servers.lock().unwrap().get(&self.host.key_of(Source::Acp, id)).cloned()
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
        let AcpOffered { options: offered, available_models: available, modes, .. } = last.unwrap_or_default();
        self.check_picks(&agent, &offered, &available, modes.as_ref(), known, &message)?;
        let name = agent.name.clone();
        let id = new_uuid();
        let (starting, delivery) = self.acp_starting(&agent, &id, message);
        let turbo = starting.handle.wants_turbo();
        #[cfg(test)]
        self.host.step("agent placeholder", Source::Acp, Some(&id));
        permit.ungate();
        let open = self.acp_open(&permit, &agent, &id, None, Some(cwd), turbo, &[]).await?;
        self.acp_attach(starting, agent, &id, open);
        delivery.taken(&name).await?;
        Ok(id)
    }

    /// Hand a message to the session `id`, starting its own agent if needed:
    /// the one its transcript is kept under, whatever else is configured now.
    /// Under the gate as [`AcpRuns::acp_start`] is.
    pub(crate) async fn acp_send(self: &Arc<Self>, gate: &SpawnGate, id: &str, text: &str, options: &SendOptions) -> Result<Sent, InjectError> {
        let (agent_id, file) = AcpTranscripts::of(&self.host.paths).locate(id)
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
                // Its pick of a mode is the session's latest word on Turbo, from
                // now: a message queued behind a turn changes Turbo before any
                // message queued ahead of it runs.
                if let Some(permission) = message.permission.as_deref() {
                    handle.pick(permission, false);
                }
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
                // Probe failed on a stored-only send: still restore Turbo when
                // the agent supports it (validated statically via `turbo::skip`)
                // and surface a notice for the unverified non-Turbo stored picks.
                if !options.chat && message.permission.is_none() {
                    if let Some(permission) = options.picks.permission.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                        if turbo::is(permission) {
                            if turbo::skip(&agent).is_some() {
                                message.permission = Some(droppen_provider::models::TURBO_PERMISSION.to_owned());
                            } else {
                                outcome.skipped_permission = true;
                                outcome.notices.push(format!(
                                    "Skipped saved Turbo mode on resume because {} does not support Turbo.",
                                    agent.name
                                ));
                            }
                        }
                    }
                }
                if has_cold_picks(&options.picks, options.chat) {
                    outcome.notices.push(format!(
                        "Could not verify saved settings for {} on resume; starting with the agent's defaults.",
                        agent.name
                    ));
                }
            }
            self.check_picks(&agent, &offered, &available, modes.as_ref(), known, &message)?;
            let (starting, delivery) = self.acp_starting(&agent, id, message);
            let turbo = starting.handle.wants_turbo();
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
            let open = self.acp_open(&permit, &agent, id, Some(recorded), None, turbo, &outcome.notices).await?;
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
        let mut servers = self.acp_servers.lock().unwrap();
        let handle = Handle::new(tx, &agent.id, servers.get(&key));
        // The message's pick of a mode decides whether the process starts in
        // Turbo; a session reopened with no pick starts without it.
        if let Some(permission) = message.permission.as_deref() {
            handle.pick(permission, false);
        }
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
    pub(crate) async fn archive_acp(&self, gate: &SpawnGate, id: &str) -> Result<(), droppen_sessions::archive::ArchiveError> {
        use droppen_sessions::archive::ArchiveError;
        let (agent_id, from) = AcpTranscripts::of(&self.host.paths).locate(id)
            .await
            .ok_or_else(|| ArchiveError("cannot archive the ACP session: it is gone".to_string()))?;
        let name = AcpAgentRegistry::of(&self.host.paths).get(&agent_id).map_or(agent_id.clone(), |agent| agent.name);
        let busy = || {
            ArchiveError(format!(
                "{name} is running or has queued messages; stop it and clear the queue before archiving"
            ))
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
        self.acp_servers.lock().unwrap().remove(&self.host.key_of(Source::Acp, id));
        self.mcp_noticed.lock().unwrap().retain(|(session, _), _| session != id);
        // M5: archiving clears dangerous permission modes (Turbo, `yolo`, etc.)
        // from both the transcript and stored composer picks while preserving
        // safe selections (`plan`, `accept-edits`, `default`, `model`, `effort`).
        self.clear_offline_dangerous_permission_at(&agent_id, &from).await;
        if let Some(picks) = self.host.picks.get() {
            picks.clear_permission(Source::Acp, id);
        }
        let archived = from.with_file_name("archived");
        tokio::fs::create_dir_all(&archived)
            .await
            .and(tokio::fs::rename(&from, archived.join(format!("{id}.jsonl"))).await)
            .map_err(|error| ArchiveError(format!("cannot archive the ACP session: {error}")))?;
        // The file's mtime is the archive instant the retention purge reads.
        // Best effort: a file that will not stamp is dated by whenever it was
        // last written, which is close enough to keep it another pass.
        let moved = archived.join(format!("{id}.jsonl"));
        if let Ok(file) = std::fs::File::open(&moved) {
            let _ = file.set_modified(std::time::SystemTime::now());
        }
        Ok(())
    }

    /// Restore an archived ACP transcript back into its agent directory so it
    /// returns to the active session list.
    pub(crate) async fn unarchive_acp(&self, gate: &SpawnGate, id: &str) -> Result<(), droppen_sessions::archive::ArchiveError> {
        use droppen_sessions::archive::ArchiveError;
        let _permit = gate.permit().await;
        let transcripts = AcpTranscripts::of(&self.host.paths);
        let (agent_id, archived_file) = transcripts
            .locate_archived(id)
            .await
            .ok_or_else(|| ArchiveError("ACP session is not archived".to_string()))?;
        let dest = transcripts.dir().join(&agent_id).join(format!("{id}.jsonl"));
        if tokio::fs::try_exists(&dest).await.unwrap_or(false) {
            return Err(ArchiveError("ACP session is already active".to_string()));
        }
        tokio::fs::rename(&archived_file, &dest)
            .await
            .map_err(|error| ArchiveError(format!("cannot unarchive the ACP session: {error}")))?;
        Ok(())
    }

    /// Clear a dangerous permission mode (`turbo`, `yolo`, etc.) from an
    /// archived ACP transcript while preserving safe permission selections.
    async fn clear_offline_dangerous_permission_at(&self, agent_id: &str, file: &Path) -> bool {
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
        self.record_offline_permission_change_at(agent_id, file, None).await
    }

    /// If session `id`'s transcript currently records a different permission
    /// mode while no process is running, append an updated `config` record (and
    /// a Turbo-off record when leaving Turbo) so the UI reflects the change
    /// immediately.
    async fn record_offline_permission_change(&self, id: &str, next_permission: Option<&str>) {
        if self.acp_handle(id).is_some_and(|handle| handle.alive()) {
            return;
        }
        let Some((agent_id, file)) = AcpTranscripts::of(&self.host.paths).locate(id).await else {
            return;
        };
        if self.record_offline_permission_change_at(&agent_id, &file, next_permission).await {
            self.host.poke_feed(Source::Acp, id);
        }
    }

    async fn record_offline_permission_change_at(&self, agent_id: &str, file: &Path, next_permission: Option<&str>) -> bool {
        let Some(choice) = crate::sessions::read_cli_choice(file).await else {
            return false;
        };
        let prev = choice.permission.0.as_deref();
        if prev == next_permission {
            return false;
        }
        let leaving_turbo = prev == Some(turbo::ID) && next_permission != Some(turbo::ID);
        let flag = if leaving_turbo {
            AcpAgentRegistry::of(&self.host.paths)
                .get(agent_id)
                .and_then(|agent| turbo::skip(&agent))
                .map(|skip| skip.args.join(" "))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let Ok(mut transcript) = driver::Transcript::open(file).await else {
            return false;
        };
        let mut records = Vec::new();
        if !flag.is_empty() {
            records.push(Record::Turbo { on: false, flag: &flag, mode: None }.stamped());
        }
        records.push(
            Record::Config {
                model: choice.model.0.as_deref(),
                effort: choice.effort.0.as_deref(),
                permission: next_permission,
            }
            .stamped(),
        );
        transcript.append(&records).await;
        true
    }

    /// Start `agent` for the session `id` and open it: a new one in `cwd`, or
    /// the `recorded` one, reopened where it ran with `session/load`. Not under
    /// the spawn gate: this is what can take as long as [`START_TIMEOUT`].
    ///
    /// With `turbo`, and a skip-all flag known for the agent, its process runs
    /// with that flag; one that will not start with it is started without, and
    /// the transcript says so ([`crate::turbo`]).
    #[allow(clippy::too_many_arguments)]
    async fn acp_open(
        &self,
        permit: &SpawnPermit<'_>,
        agent: &AcpAgent,
        id: &str,
        recorded: Option<Recorded>,
        cwd: Option<&str>,
        turbo: bool,
        notices: &[String],
    ) -> Result<Open, InjectError> {
        // A session that exists ran somewhere; that is where it is reopened,
        // whatever directory the request names.
        let workdir = session_workdir(&self.host.paths, recorded.as_ref().and_then(|recorded| recorded.cwd.as_deref()).or(cwd));
        let reopen = recorded.as_ref().map(|recorded| recorded.agent_session.as_str());
        let skip = turbo.then(|| turbo::skip(agent)).flatten();
        let (started, opened, turbo_failed) = match skip {
            Some(skip) => match self.start_and_open(permit, agent, id, &workdir, reopen, skip.args).await {
                Ok((started, opened)) => (started, opened, None),
                Err(error) => {
                    let (started, opened) = self.start_and_open(permit, agent, id, &workdir, reopen, &[]).await?;
                    (started, opened, Some(error.to_string()))
                }
            },
            None => {
                let (started, opened) = self.start_and_open(permit, agent, id, &workdir, reopen, &[]).await?;
                (started, opened, None)
            }
        };
        let is_reopen = recorded.is_some();
        let file = match recorded {
            Some(recorded) => recorded.file,
            None => {
                // A new session's options say what a fresh one starts on — the
                // defaults the composer offers. A reopened one's say what *it*
                // was switched to, which is nobody else's default.
                self.remember_acp_options(&agent.id, &opened.options, &opened.available_models, opened.modes.as_ref());
                let dir = AcpTranscripts::of(&self.host.paths).agent_dir(&agent.id).ok_or_else(|| InjectError::Internal(format!("unusable agent id {}", agent.id)))?;
                tokio::fs::create_dir_all(&dir)
                    .await
                    .map_err(|error| InjectError::Internal(error.to_string()))?;
                dir.join(format!("{id}.jsonl"))
            }
        };

        let fresh = tokio::fs::metadata(&file).await.map(|metadata| metadata.len() == 0).unwrap_or(true);
        let prev_choice = if is_reopen && !fresh {
            crate::sessions::read_cli_choice(&file).await
        } else {
            None
        };
        let already_turbo = prev_choice
            .as_ref()
            .and_then(|choice| choice.permission.0.as_deref())
            == Some(turbo::ID);
        let mut transcript = driver::Transcript::open(&file)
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
        if !has_conversation(&file).await {
            let mut translator = Translator::default();
            let mut records: Vec<Value> = opened.replay.iter().flat_map(|update| translator.replayed(update)).collect();
            records.extend(translator.flush());
            transcript.append(&records).await;
        }
        let on = skip.is_some() && turbo_failed.is_none();
        let mut said = Vec::new();
        for notice in notices {
            let clean = self.redact_acp(agent, notice);
            said.push(Record::Notice { message: &clean }.stamped());
        }
        for notice in self.mcp_notices(id, &opened.dropped, &opened.unsupported) {
            said.push(Record::McpNotice { reason: notice.reason, servers: &notice.servers }.stamped());
        }
        if let Some(skip) = skip {
            let flag = skip.args.join(" ");
            if let Some(error) = &turbo_failed {
                said.push(Record::Error { message: &driver::turbo_failed(&self.redact_acp(agent, error), &flag) }.stamped());
                said.push(Record::Turbo { on: false, flag: &flag, mode: None }.stamped());
            } else if !already_turbo {
                // Turbo's mode is set once the first message is taken ([`Driver::configure`]).
                // Suppress a duplicate banner when seamlessly resuming a session
                // whose transcript already shows Turbo active.
                said.push(Record::Turbo { on, flag: &flag, mode: on.then_some(skip.mode) }.stamped());
            }
        } else if already_turbo && !on {
            // L1: the transcript still showed Turbo active, but this cold
            // reopen started without Turbo (agent reconfigured, manual off
            // during exit window, or explicit non-Turbo message). Record
            // Turbo-off and clear `permission` in Config so `cliChoice` never
            // stays stuck on `"turbo"`.
            let flag = turbo::skip(agent)
                .map(|s| s.args.join(" "))
                .unwrap_or_else(|| "--dangerously-skip-permissions".to_string());
            said.push(Record::Turbo { on: false, flag: &flag, mode: None }.stamped());
            said.push(
                Record::Config {
                    model: prev_choice.as_ref().and_then(|c| c.model.0.as_deref()),
                    effort: prev_choice.as_ref().and_then(|c| c.effort.0.as_deref()),
                    permission: None,
                }
                .stamped(),
            );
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
            turbo: on,
            turbo_failed: turbo_failed.is_some(),
            lease: opened.lease,
        })
    }

    /// Start `agent` for the session `id` with `extra` arguments, and open it:
    /// a new one in `workdir`, or `reopen`, reloaded.
    async fn start_and_open(
        &self,
        permit: &SpawnPermit<'_>,
        agent: &AcpAgent,
        id: &str,
        workdir: &Path,
        reopen: Option<&str>,
        extra: &[&str],
    ) -> Result<(Started, conn::Opened), InjectError> {
        let started = start(agent, workdir, &self.host.paths, permit, extra).await?;
        #[cfg(test)]
        self.host.step("agent started", Source::Acp, Some(id));
        let mcp_servers = self.decoration.mcp_servers(Source::Acp, id).await;
        let extra_mcp = self.extra_mcp_servers(id, agent).await;
        let restart = || start(agent, workdir, &self.host.paths, permit, extra);
        self.open_in(started, agent, workdir, reopen, mcp_servers, extra_mcp, restart).await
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
            started: Started { process, stderr, client, conn },
            transcript,
            options,
            available_models,
            modes,
            workdir,
            turbo,
            turbo_failed,
            lease,
        } = open;
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        client.attach_permissions(perm_tx);
        let offered = turbo::skip(&agent).is_some();
        let mut driver = Driver {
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
            state: State::opened(options, modes, starting.handle.injection()).with_turbo(turbo, offered).with_models(available_models),
            shared: starting.handle.shared(),
            rx,
            perm_rx,
            pending_permissions: Vec::new(),
            in_flight,
            retire,
            interrupted: false,
            interrupt_since: None,
            recorded_choice: None,
            workdir,
            word: starting.handle.turbo_word(),
            was_blocked_by_async_guard: false,
            last_child_block_pids: None,
            child_block_since: None,
            startup_children: None,
            startup_children_captured: false,
            idle_retire_backoff: None,
            mcp_lease: lease,
            mcp_refresh: starting.handle.mcp_refresh(),
        };
        if turbo_failed {
            driver.turbo_unavailable();
        }
        tokio::spawn(driver.run());
    }
}

/// The working directory as ACP wants it: absolute.
fn absolute(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// What a session's replay is made of, for the caller to translate.
pub(crate) type Replay = Vec<crate::protocol::SessionUpdate>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::tests::unstamped;
    use droppen_instance::paths::Paths;
    use serde_json::json;

    #[test]
    fn attachments_reach_the_agent_as_paths() {
        assert_eq!(prompt_text("hi", &[], &[]), "hi");
        let prompt = prompt_text("look", &["/u/a.png".into()], &["/u/b.txt".into()]);
        assert_eq!(prompt, "look\n\n[2 attached file(s):]\n- /u/a.png\n- /u/b.txt");
    }

    /// The ACP provider and no other, on the base's own injection registry
    /// at a home ([`droppen_provider::testing::injection_registry`]: stand-in
    /// logins, spawns decorated with nothing). No server is built.
    struct AcpAlone {
        /// The home's paths, where the agents' settings and transcripts are.
        paths: Arc<Paths>,
        /// The registry ACP is registered in, which lends its spawn gate.
        providers: Arc<droppen_provider::ProviderRegistry>,
    }

    /// The ACP provider, registered alone.
    fn acp_only(providers: &mut droppen_provider::ProviderRegistry, registry: &Arc<InjectionRegistry>) {
        providers.register(Arc::new(Acp::new(registry.clone())));
    }

    /// [`AcpAlone`] at `home`.
    fn acp_alone(home: &Path) -> AcpAlone {
        let injections = droppen_provider::testing::injection_registry(home);
        let paths = injections.host.paths.clone();
        let providers = droppen_provider::ProviderRegistry::new(injections, acp_only);
        AcpAlone { paths, providers }
    }

    /// The ACP runs of `state`'s provider.
    fn acp_of(state: &AcpAlone) -> Arc<AcpRuns> {
        state.providers.provider::<Acp>().expect("the ACP provider").runs().clone()
    }

    fn agent() -> AcpAgent {
        AcpAgent {
            id: "fake".into(),
            name: "Fake agent".into(),
            command: "/x/fake".into(),
            args: vec![],
            env: vec![],
            last_check: None,
        }
    }

    #[test]
    fn options_an_acp_agent_cannot_honour_are_refused() {
        let agent = &agent();
        assert!(check_options(agent, &SendOptions::default()).is_ok());
        assert!(check_options(
            agent,
            &SendOptions {
                account: AccountChoice::Local,
                ..SendOptions::default()
            }
        )
        .is_ok());
        assert!(check_options(
            agent,
            &SendOptions {
                permission: Some("auto".into()),
                ..SendOptions::default()
            }
        )
        .is_ok());
        for refused in [
            SendOptions {
                account: AccountChoice::Account("a".into()),
                ..SendOptions::default()
            },
            SendOptions {
                chat: true,
                ..SendOptions::default()
            },
        ] {
            let error = check_options(agent, &refused).expect_err("refused");
            assert!(error.to_string().contains("Fake agent"), "the refusal names the agent: {error}");
        }
    }

    #[test]
    fn a_model_or_effort_is_checked_against_what_the_agent_offers() {
        let agent = &agent();
        let offered = crate::protocol::config_options(&json!({"configOptions": [
            {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "a:x",
             "options": [{"value": "a:x", "name": "X"}, {"value": "a:y", "name": "Y"}]},
            {"id": "reasoning_effort", "name": "Effort", "category": "thought_level", "type": "select", "currentValue": "auto",
             "options": [{"value": "auto", "name": "Auto"}, {"value": "high", "name": "High"}]},
            {"id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "default",
             "options": [{"value": "default", "name": "Default"}, {"value": "accept-edits", "name": "Accept edits"}]},
        ]}));
        assert!(check_choice(agent, &offered, None, Some("a:y"), Some("high"), Some("accept-edits")).is_ok());
        assert!(check_choice(agent, &offered, None, None, None, None).is_ok());
        // A refusal names what the agent offers instead.
        let said = |refused: Result<(), InjectError>| refused.expect_err("refused").to_string();
        assert_eq!(
            said(check_choice(agent, &offered, None, Some("a:z"), None, None)),
            r#"Fake agent has no model "a:z"; it offers "a:x", "a:y""#
        );
        assert_eq!(
            said(check_choice(agent, &offered, None, None, Some("ultra"), None)),
            r#"Fake agent has no effort "ultra" for "a:x"; it offers "auto", "high""#
        );
        assert_eq!(
            said(check_choice(agent, &offered, None, None, None, Some("nope"))),
            r#"Fake agent has no permission mode "nope"; it offers "default", "accept-edits""#
        );
        assert!(
            check_choice(agent, &[], None, Some("anything"), Some("goes"), Some("anything")).is_ok(),
            "unknown yet: the agent answers"
        );
        let model_only = &offered[..1];
        let refused = check_choice(agent, model_only, None, None, Some("high"), None).expect_err("no effort to choose");
        assert!(refused.to_string().contains("offers no effort"), "{refused}");
        let refused_mode = check_choice(agent, model_only, None, None, None, Some("auto")).expect_err("no mode to choose");
        assert!(refused_mode.to_string().contains("offers no permission mode"), "{refused_mode}");
        // Legacy `modes` fallback works when `configOptions` has no `mode`.
        let legacy = crate::protocol::session_modes(&json!({
            "modes": {"currentModeId": "default", "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}]}
        }));
        assert!(check_choice(agent, model_only, legacy.as_ref(), None, None, Some("plan")).is_ok());
        let refused_legacy = check_choice(agent, model_only, legacy.as_ref(), None, None, Some("auto")).expect_err("not in legacy modes");
        assert_eq!(refused_legacy.to_string(), r#"Fake agent has no permission mode "auto"; it offers "default", "plan""#);
        assert!(check_choice(agent, &[], legacy.as_ref(), None, None, Some("plan")).is_ok());
        assert!(check_choice(agent, &[], legacy.as_ref(), None, None, Some("bad")).is_err());
        // Turbo only where a skip-all flag is known for the agent, whatever it
        // publishes, and asked before anything is known.
        let no_turbo = check_choice(agent, &offered, None, None, None, Some("turbo")).expect_err("no flag known for it");
        assert!(no_turbo.to_string().contains("has no Turbo"), "{no_turbo}");
        assert!(check_choice(agent, &[], None, None, None, Some("turbo")).is_err());
        let agy = &AcpAgent { id: "agy".into(), command: "agy".into(), ..agent.clone() };
        assert!(check_choice(agy, &offered, None, None, None, Some("turbo")).is_ok());
        assert!(check_choice(agy, &[], None, None, None, Some("turbo")).is_ok());
        // Switching away from a model with no effort ladder to another model
        // defers effort validation until `Driver::configure` receives the new
        // model's updated `configOptions`.
        assert!(
            check_choice(agent, model_only, None, Some("a:y"), Some("high"), None).is_ok(),
            "switching model may unlock thought_level"
        );
        // Switching to another model with an effort not on the *previous*
        // model's ladder is also deferred to `Driver::configure`.
        assert!(check_choice(agent, &offered, None, Some("a:y"), Some("xhigh"), None).is_ok());
        // Keeping the current model still rejects unknown efforts upfront.
        assert!(check_choice(agent, &offered, None, Some("a:x"), Some("xhigh"), None).is_err());
    }

    /// The options an agent that publishes each model's own ladder answers a
    /// fresh session with, as Antigravity does: a session-level ladder for
    /// the model it starts on, and `{model}-{effort}` variants for every model.
    fn per_model_ladders() -> (Vec<ConfigOption>, Vec<String>) {
        let answer = json!({
            "configOptions": [
                {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "m:neon",
                 "options": [{"value": "m:neon", "name": "Neon"}, {"value": "m:carbon", "name": "Carbon"}, {"value": "m:fixed", "name": "Fixed"}]},
                {"id": "thought_level", "name": "Thinking", "category": "thought_level", "type": "select", "currentValue": "high",
                 "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}, {"value": "xhigh", "name": "Extra"}]},
            ],
            "models": {"availableModels": [
                {"modelId": "m:neon-low"}, {"modelId": "m:neon-high"}, {"modelId": "m:neon-xhigh"},
                {"modelId": "m:carbon-low"}, {"modelId": "m:carbon-high"},
                {"modelId": "m:fixed"},
            ]}
        });
        (crate::protocol::config_options(&answer), crate::protocol::available_model_ids(&answer))
    }

    /// The effort of a message that switches models is checked against the
    /// ladder of the model it switches to, where the agent publishes one, and
    /// refused before anything starts with that model's rungs — never clamped
    /// to another rung.
    #[test]
    fn an_effort_is_checked_against_the_ladder_of_the_model_switched_to() {
        let agent = &agent();
        let (offered, available) = per_model_ladders();
        let check = |model: Option<&str>, effort: Option<&str>| check_switched_effort(agent, &offered, &available, model, effort);
        assert!(check(Some("m:carbon"), Some("high")).is_ok());
        assert_eq!(
            check(Some("m:carbon"), Some("xhigh")).expect_err("carbon tops out at high").to_string(),
            r#"Fake agent has no effort "xhigh" for "m:carbon"; it offers "low", "high""#
        );
        assert_eq!(
            check(Some("m:fixed"), Some("low")).expect_err("no ladder at all").to_string(),
            r#"Fake agent has no effort "low" for "m:fixed": that model takes no effort"#
        );
        // The model it runs already is checked against the session's ladder
        // ([`check_choice`]), and a model or effort left out is no switch.
        assert!(check(Some("m:neon"), Some("xhigh")).is_ok());
        assert!(check(Some("m:carbon"), None).is_ok());
        assert!(check(None, Some("xhigh")).is_ok());
        // With no ladder of its own published, the model's is learnt once
        // switched to ([`Driver::configure`]).
        assert!(check_switched_effort(agent, &offered, &[], Some("m:carbon"), Some("xhigh")).is_ok());

        // A session running a narrower model offers only that model's rungs;
        // the model it switches to is held to its own, not to those.
        let on_carbon = crate::protocol::config_options(&json!({"configOptions": [
            {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "m:carbon",
             "options": [{"value": "m:neon", "name": "Neon"}, {"value": "m:carbon", "name": "Carbon"}, {"value": "m:fixed", "name": "Fixed"}]},
            {"id": "thought_level", "name": "Thinking", "category": "thought_level", "type": "select", "currentValue": "high",
             "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]},
        ]}));
        assert!(check_switched_effort(agent, &on_carbon, &available, Some("m:neon"), Some("xhigh")).is_ok(), "neon's own rung");
        assert_eq!(
            check_switched_effort(agent, &on_carbon, &available, Some("m:neon"), Some("ultra")).expect_err("not neon's").to_string(),
            r#"Fake agent has no effort "ultra" for "m:neon"; it offers "low", "high", "xhigh""#
        );
    }

    /// What a session started with or without a model and an effort runs on,
    /// as the agent says it: the picks, and its own defaults for the rest —
    /// the model a fresh session runs, and the rung that model starts on.
    #[tokio::test]
    async fn a_start_runs_on_the_picks_and_else_on_the_agents_defaults() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state);
        let (offered, available) = per_model_ladders();
        runs.remember_acp_options("fake", &offered, &available, None);
        let agent = &agent();
        // No process runs it: what the agent offers says.
        let on = |model: Option<&'static str>, effort: Option<&'static str>| {
            let runs = runs.clone();
            async move { runs.acp_started_on(agent, "no-such-session", model, effort).await }
        };
        let owned = droppen_provider::models::StartedOn::picked;
        assert_eq!(on(None, None).await, owned(Some("m:neon"), Some("high")));
        assert_eq!(on(Some("m:carbon"), None).await, owned(Some("m:carbon"), Some("high")), "carbon takes the rung neon starts on");
        assert_eq!(on(Some("m:fixed"), None).await, owned(Some("m:fixed"), None), "no effort for a model with none");
        assert_eq!(on(Some("m:carbon"), Some("low")).await, owned(Some("m:carbon"), Some("low")));
        assert_eq!(on(None, Some("xhigh")).await, owned(Some("m:neon"), Some("xhigh")));
    }

    /// Once its first message set them, a session runs on what it reports: a
    /// rung the agent moved to itself on a switch included.
    #[tokio::test]
    async fn a_started_session_runs_on_what_it_reports() {
        let home = tempfile::tempdir().expect("tempdir");
        let picked = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            ..SendOptions::default()
        };
        let (state, id, _) = one_turn(home.path(), "FAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high", "hi", &picked).await;
        let agent = AcpAgentRegistry::of(&state.paths).get("fake").expect("configured");
        assert_eq!(
            acp_of(&state).acp_started_on(&agent, &id, Some("openrouter:vendor/big"), None).await,
            droppen_provider::models::StartedOn::reported(Some("openrouter:vendor/big".to_owned()), Some("low".to_owned())),
            "not the rung it stood on, which big does not take"
        );
    }

    /// A session whose first message has not set its model and effort by the
    /// time a start stops waiting runs on what it was started with, as far as
    /// the answer can say — and the answer says it is not confirmed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_start_that_waits_too_long_says_its_choice_is_unconfirmed() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state);
        configure_fake(&state.paths, home.path(), "fake", "FAKE_AGENT_SLOW=session/set_config_option=2");
        let dir = workdirs(home.path(), &["work"]).remove(0);
        let picked = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            ..SendOptions::default()
        };
        let id = runs.acp_start(state.providers.gate(), "fake", &dir.to_string_lossy(), "hi", &picked).await.expect("started");
        let agent = AcpAgentRegistry::of(&state.paths).get("fake").expect("configured");
        let started = runs.acp_started_on(&agent, &id, Some("openrouter:vendor/big"), None).await;
        assert_eq!(
            started,
            droppen_provider::models::StartedOn::picked(Some("openrouter:vendor/big"), Some("auto"))
        );
        until("the turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
    }

    /// A handle that keeps the last turn's end on view but knows no options —
    /// another process's, starting — is not the session's word on what it
    /// runs: a start that finds it answers unconfirmed.
    #[tokio::test]
    async fn a_handle_that_knows_no_options_is_not_the_sessions_word() {
        let home = tempfile::tempdir().expect("tempdir");
        let (state, id, _) = one_turn(home.path(), "", "hi", &SendOptions::default()).await;
        let runs = acp_of(&state);
        let ended = runs.acp_handle(&id).expect("its handle");
        let (tx, _rx) = mpsc::unbounded_channel();
        let starting = Handle::new(tx, "fake", Some(&ended));
        assert!(starting.injection().is_some() && !starting.knows_options(), "the last turn's end, and no options");
        runs.acp_servers.lock().unwrap().insert(runs.host.key_of(Source::Acp, &id), starting.clone());
        assert_eq!(runs.acp_running_on(&id).await, None);
        let agent = AcpAgentRegistry::of(&state.paths).get("fake").expect("configured");
        assert!(!runs.acp_started_on(&agent, &id, None, None).await.confirmed);

        // Nor once it knows its options, before a turn of its own set them.
        *starting.shared().lock().unwrap() = State::opened(ended.options(), ended.modes(), ended.injection());
        assert!(starting.knows_options() && starting.injection().is_some() && starting.turns() == 0);
        assert_eq!(runs.acp_running_on(&id).await, None);
    }

    /// A start answers within its bound: with nothing remembered of what the
    /// agent offers, it does not ask the agent, and answers with the picks.
    #[tokio::test]
    async fn a_start_does_not_ask_the_agent_to_say_what_it_runs_on() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state);
        configure_fake(&state.paths, home.path(), "fake", "");
        let agent = AcpAgentRegistry::of(&state.paths).get("fake").expect("configured");
        assert_eq!(
            runs.acp_started_on(&agent, "no-such-session", Some("fake:small"), None).await,
            droppen_provider::models::StartedOn::picked(Some("fake:small"), None)
        );
        assert!(runs.offered("fake").is_none(), "the agent was not asked");
    }

    /// A running session's own list says each model's ladder when what the
    /// agent offers is not remembered (after a restart, say): a message that
    /// switches models is held to it before it is taken, and the agent is not
    /// asked again for it.
    #[tokio::test]
    async fn a_running_session_checks_a_switch_against_its_own_list() {
        let home = tempfile::tempdir().expect("tempdir");
        let env = "FAKE_AGENT_VARIANTS=1\nFAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high";
        let (state, id, _) = one_turn(home.path(), env, "hi", &SendOptions::default()).await;
        let runs = acp_of(&state);
        runs.forget_acp_options("fake");
        let picked = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            effort: Some("auto".into()),
            ..SendOptions::default()
        };
        let refused = runs.acp_send(state.providers.gate(), &id, "x", &picked).await.expect_err("refused");
        assert_eq!(refused.to_string(), r#"fake has no effort "auto" for "openrouter:vendor/big"; it offers "low", "high""#);
        assert!(runs.offered("fake").is_none(), "the agent was not asked again");
    }

    /// An agent known to offer nothing refuses every pick before anything
    /// starts — what it offers is asked once, and believed for a while — and
    /// runs a session that picks nothing.
    #[tokio::test]
    async fn an_agent_that_offers_nothing_refuses_every_pick() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state);
        let gate = state.providers.gate();
        let log = home.path().join("calls.jsonl");
        configure_fake(&state.paths, home.path(), "fake", &format!("FAKE_AGENT_OFFERS_NOTHING=1\nFAKE_AGENT_LOG={}", log.display()));
        let dir = workdirs(home.path(), &["work"]).remove(0);
        let cwd = dir.to_string_lossy();
        let probes = || std::fs::read_to_string(&log).unwrap_or_default().matches("\"initialize\"").count();
        let model = SendOptions {
            model: Some("m".into()),
            ..SendOptions::default()
        };
        for (picked, said) in [
            (model.clone(), "fake offers no model to choose"),
            (
                SendOptions {
                    effort: Some("high".into()),
                    ..SendOptions::default()
                },
                "fake offers no effort to choose",
            ),
            (
                SendOptions {
                    permission: Some("auto".into()),
                    ..SendOptions::default()
                },
                "fake offers no permission mode to choose",
            ),
        ] {
            let refused = runs.acp_start(gate, "fake", &cwd, "hi", &picked).await.expect_err("refused");
            assert_eq!(refused.to_string(), said);
        }
        assert_eq!(probes(), 1, "asked once, and remembered");
        tokio::time::sleep(EMPTY_OFFER_TTL).await;
        runs.acp_start(gate, "fake", &cwd, "hi", &model).await.expect_err("still refused");
        assert_eq!(probes(), 2, "asked again once that is old");
        assert!(runs.acp_servers.lock().unwrap().is_empty(), "nothing was started");

        let id = runs.acp_start(gate, "fake", &cwd, "hi", &SendOptions::default()).await.expect("started");
        until("the turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
        assert_eq!(runs.acp_handle(&id).and_then(|handle| handle.injection()).map(|turn| turn.state), Some(droppen_sessions::InjectionRunState::Ok));
    }

    /// A message sent while the session's process is still starting is checked
    /// as one to a session no process runs: against what the agent offers,
    /// before it is taken — the starting process has said nothing yet.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_to_a_starting_session_is_checked_before_it_is_taken() {
        let home = tempfile::tempdir().expect("tempdir");
        let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
        let runs = acp_of(&state);
        let slow = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: None.into(),
            args: None.into(),
            env: Some("FAKE_AGENT_SLOW=session/load=3".to_string()).into(),
        };
        runs.reconfigure_acp_agent(state.providers.gate(), "fake", &slow).await.expect("reconfigured");
        until("the process to go", || runs.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
        let reopening = {
            let (runs, providers, id) = (runs.clone(), state.providers.clone(), id.clone());
            tokio::spawn(async move { runs.acp_send(providers.gate(), &id, "again", &SendOptions::default()).await })
        };
        until("session/load", || was_sent(&dir, "session/load")).await;
        assert!(runs.acp_handle(&id).is_some_and(|handle| handle.alive() && !handle.knows_options()), "still starting");
        let picked = SendOptions {
            model: Some("not-a-model".into()),
            ..SendOptions::default()
        };
        let refused = runs.acp_send(state.providers.gate(), &id, "x", &picked).await.expect_err("refused");
        assert_eq!(refused.to_string(), r#"fake has no model "not-a-model"; it offers "fake:small", "openrouter:vendor/big""#);
        reopening.await.expect("joined").expect("taken");
        until("the reopened turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
    }

    #[test]
    fn augment_path_preserves_order_and_appends_user_and_system_dirs() {
        let home = Path::new("/Users/ada");
        let augmented = augment_path("/custom/bin:/usr/bin", home);
        let dirs: Vec<&str> = augmented.split(':').collect();
        assert_eq!(dirs[0], "/custom/bin", "existing PATH order comes first");
        assert_eq!(dirs[1], "/usr/bin");
        assert!(dirs.contains(&"/Users/ada/.local/bin"), "{augmented}");
        assert!(dirs.contains(&"/opt/homebrew/bin"), "{augmented}");
        assert_eq!(dirs.iter().filter(|d| **d == "/usr/bin").count(), 1, "deduplicated");
    }

    /// A stand-in that never answers and is deaf to its input: it writes down
    /// where it runs and the pid of a helper it forks into `record`, then
    /// sleeps. Each record is written aside and moved into place, so a check
    /// that ends the stand-in mid-way leaves it whole or absent, never empty.
    fn deaf_agent(record: &Path) -> AcpAgent {
        use std::os::unix::fs::PermissionsExt;
        let program = record.join("deaf-agent");
        std::fs::write(
            &program,
            "#!/bin/sh\n\
             pwd > \"$RECORD/cwd.tmp\" && mv \"$RECORD/cwd.tmp\" \"$RECORD/cwd\"\n\
             sleep 300 &\n\
             echo $! > \"$RECORD/helper.tmp\" && mv \"$RECORD/helper.tmp\" \"$RECORD/helper\"\n\
             exec sleep 300\n",
        )
        .expect("agent");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        AcpAgent {
            command: program.to_string_lossy().into_owned(),
            env: vec![droppen_base::env_block::EnvVar {
                key: "RECORD".into(),
                value: record.to_string_lossy().into_owned(),
            }],
            ..agent()
        }
    }

    /// Where the stand-in ran, and its helper's pid.
    fn recorded(record: &Path) -> (PathBuf, u32) {
        let read = |name: &str| std::fs::read_to_string(record.join(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
        (PathBuf::from(read("cwd").trim()), read("helper").trim().parse().expect("a pid"))
    }

    /// Wait for `pid` to be gone: killed. A zombie counts: the process it was
    /// left to may never reap it, as a container's pid 1 need not.
    async fn gone(pid: u32) {
        let zombie = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| stat.rsplit_once(')').map(|(_, rest)| rest.trim_start().starts_with('Z')))
                .unwrap_or(false)
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while droppen_base::procs::alive(pid) && !zombie() {
            assert!(std::time::Instant::now() < deadline, "the helper {pid} is still running");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait for `what` to hold, polling.
    async fn until(what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !condition() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn an_agent_that_exits_on_its_own_takes_what_it_started_with_it() {
        let record = tempfile::tempdir().expect("tempdir");
        let helper = record.path().join("helper");
        let mut child = tokio::process::Command::new("/bin/sh")
            .args(["-c", "sleep 300 & echo $! > \"$1\"; exec cat >/dev/null", "sh"])
            .arg(&helper)
            .stdin(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .expect("spawn");
        let stdin = child.stdin.take();
        let mut process = Process::new(child);
        until("the helper", || std::fs::read_to_string(&helper).is_ok_and(|pid| pid.ends_with('\n'))).await;
        let pid: u32 = std::fs::read_to_string(&helper).unwrap().trim().parse().expect("a pid");
        // Its input closes, and it exits: what it left running goes too.
        drop(stdin);
        let ending = std::time::Instant::now();
        process.end(Duration::from_secs(10)).await;
        assert!(ending.elapsed() < Duration::from_secs(5), "its exit is seen, not waited out");
        gone(pid).await;
    }

    #[test]
    fn a_message_on_its_way_to_the_driver_keeps_the_session_busy() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = Handle::new(tx, "a", None);
        assert!(!handle.busy());
        let delivery = handle.deliver(message("hi", &SendOptions::default()), Placement::default());
        assert!(handle.busy(), "sent, not taken yet");
        drop(delivery);
        assert!(handle.busy(), "its sender gave up waiting; the message is still on its way");
        let taken = rx.try_recv();
        assert!(matches!(taken, Ok(driver::Cmd::Deliver(..))));
        drop(taken);
        assert!(!handle.busy(), "taken, or dropped with the driver");
    }

    /// A spawn decoration giving every ACP session one extra MCP server, a
    /// bridge the stand-in is not asked to start.
    struct OneExtraServer;

    impl SpawnDecoration for OneExtraServer {
        fn decorate<'a>(&'a self, _source: Source, _id: &'a str, _env: &'a mut droppen_base::process_env::Env) -> BoxFuture<'a, ()> {
            Box::pin(std::future::ready(()))
        }

        fn extra_mcp_servers<'a>(&'a self, _source: Source, _id: &'a str, _agent: &'a str) -> BoxFuture<'a, droppen_provider::ExtraMcp> {
            Box::pin(async {
                droppen_provider::ExtraMcp {
                    servers: vec![droppen_provider::StdioMcpServer {
                        name: "example-slow".into(),
                        command: "/bin/true".into(),
                        args: vec!["mcp-bridge".into()],
                        env: Vec::new(),
                    }],
                    ..droppen_provider::ExtraMcp::default()
                }
            })
        }
    }

    /// r2 N6: a try with the extra MCP servers that runs out of time is not
    /// followed by another on the same process, which may still be on it: a
    /// new process opens the session without them, and the session says so.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_try_that_runs_out_of_time_is_made_again_in_a_new_process_without_the_servers() {
        let home = tempfile::tempdir().expect("tempdir");
        let base = droppen_provider::testing::injection_registry(home.path());
        let paths = base.host.paths.clone();
        let injections = droppen_provider::testing::injection_registry_on(base.host.clone(), base.instance.clone(), Arc::new(OneExtraServer));
        let providers = droppen_provider::ProviderRegistry::new(injections, acp_only);
        let runs = providers.provider::<Acp>().expect("the ACP provider").runs().clone();
        *runs.open_try_override.lock().unwrap() = Some(Duration::from_millis(500));
        configure_fake(&paths, home.path(), "fake", "FAKE_AGENT_MCP_HANG=1");
        let dir = workdirs(home.path(), &["work"]).remove(0);

        let id = tokio::time::timeout(
            Duration::from_secs(30),
            runs.acp_start(providers.gate(), "fake", &dir.to_string_lossy(), "hello", &SendOptions::default()),
        )
        .await
        .expect("in time")
        .expect("started");
        until("the turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
        let calls: Vec<serde_json::Value> = std::fs::read_to_string(dir.join("agent-calls.jsonl"))
            .expect("calls")
            .lines()
            .map(|line| serde_json::from_str(line).expect("json"))
            .collect();
        let opened: Vec<&serde_json::Value> = calls.iter().filter(|call| call["method"] == "session/new").collect();
        assert_eq!(opened.len(), 2, "{calls:#?}");
        assert_ne!(opened[0]["pid"], opened[1]["pid"], "the second in a new process");
        // r3 L-d (S14): the first process was ended before the second was
        // asked to open the session, not merely given up on.
        assert_eq!(opened[1]["othersAlive"], serde_json::json!([]), "{calls:#?}");
        assert_eq!(opened[0]["params"]["mcpServers"].as_array().map(Vec::len), Some(1));
        assert_eq!(opened[1]["params"]["mcpServers"].as_array().map(Vec::len), Some(0));
        let (_, file) = AcpTranscripts::of(&paths).locate(&id).await.expect("transcript");
        let items = crate::sessions::parse_transcript(&file).await.expect("items");
        assert!(
            items.iter().any(|item| item.mcp_notice.as_ref().is_some_and(|notice| notice.servers == ["example-slow"])),
            "{items:#?}"
        );
    }

    /// Configure the stand-in ACP agent the integration tests run as `id`,
    /// with the variables `env`.
    fn configure_fake(paths: &Paths, home: &Path, id: &str, env: &str) {
        use std::os::unix::fs::PermissionsExt;
        let program = home.join("fake-agent");
        std::fs::write(&program, include_str!("../../droppen-server/tests/support/fake_acp_agent.py")).expect("agent");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(program.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".to_string(), "--stdio".to_string()]).into(),
            env: Some(env.to_string()).into(),
        };
        AcpAgentRegistry::of(paths).update(id, &patch).expect("configured");
    }

    /// Whether the stand-in in `workdir` was sent `method`.
    fn was_sent(workdir: &Path, method: &str) -> bool {
        std::fs::read_to_string(workdir.join("agent-calls.jsonl")).is_ok_and(|calls| calls.contains(&format!("\"method\": \"{method}\"")))
    }

    /// Workdirs under `home`, one per name.
    fn workdirs(home: &Path, names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| {
                let dir = home.join(name);
                std::fs::create_dir_all(&dir).expect("workdir");
                dir
            })
            .collect()
    }

    /// An agent that never answers a model switch holds up its own session
    /// only: a message sent to it waits outside the spawn gate, so another
    /// agent's session starts meanwhile. The switch is given up on after its
    /// timeout: its message fails, the process goes, and so do the message
    /// queued behind it and the one on its way — with the error written down
    /// once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_agent_that_never_answers_a_model_switch_holds_up_no_other_send() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let injections = acp_of(&state);
        let gate = state.providers.gate();
        configure_fake(&state.paths, home.path(), "stuck", "FAKE_AGENT_SLOW=session/set_config_option=600");
        configure_fake(&state.paths, home.path(), "other", "");
        let dirs = workdirs(home.path(), &["stuck", "other"]);
        let (stuck_dir, other_dir) = (&dirs[0], &dirs[1]);
        let plain = SendOptions::default();

        let id = injections.acp_start(gate, "stuck", &stuck_dir.to_string_lossy(), "hello", &plain).await.expect("started");
        until("the first turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
        // A turn that waits, with the switch and one more message queued behind it.
        injections.acp_send(gate, &id, "wait for me", &plain).await.expect("handed over");
        let running = || {
            injections
                .acp_handle(&id)
                .and_then(|handle| handle.injection())
                .is_some_and(|injection| injection.state == droppen_sessions::InjectionRunState::Running)
        };
        until("the long turn", running).await;
        let switch = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            ..SendOptions::default()
        };
        assert!(injections.acp_send(gate, &id, "switch", &switch).await.expect("handed over").queued);
        assert!(injections.acp_send(gate, &id, "queued behind", &plain).await.expect("handed over").queued);
        assert!(injections.acp_handle(&id).expect("a handle").interrupt());
        until("the switch", || was_sent(stuck_dir, "session/set_config_option")).await;

        // The driver is stuck on the switch, so the next message waits for it…
        let behind = tokio::spawn({
            let (injections, providers, id) = (injections.clone(), state.providers.clone(), id.clone());
            async move { injections.acp_send(providers.gate(), &id, "behind it", &SendOptions::default()).await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!behind.is_finished(), "it waits for the driver");
        // …and nobody else does.
        let other = injections.acp_start(gate, "other", &other_dir.to_string_lossy(), "hi", &plain).await;
        assert!(other.is_ok(), "{:?}", other.err());
        assert!(!behind.is_finished(), "another agent's session started while the switch was still unanswered");

        // Given up on: the message fails, the process goes, and so does what
        // was waiting for it.
        let behind = tokio::time::timeout(Duration::from_secs(20), behind).await.expect("answered").expect("joined");
        assert!(behind.is_err(), "the process went before it took the message");
        until("the process to go", || injections.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
        let (_, file) = AcpTranscripts::of(&state.paths).locate(&id).await.expect("its transcript");
        let transcript = std::fs::read_to_string(file).expect("transcript");
        assert_eq!(transcript.matches("did not answer a switch of its model").count(), 1, "{transcript}");
        let said = transcript.lines().find(|line| line.contains("did not answer a switch")).expect("the error");
        assert_eq!(
            unstamped(said),
            r#"{"message":"stuck did not answer a switch of its model to openrouter:vendor/big within 5s; it was stopped","type":"error","timestamp":"<timestamp>"}"#
        );
    }

    /// An agent that hangs while it starts holds up nothing but its own
    /// session: the spawn gate, which every Claude and Codex send takes too, is
    /// free meanwhile, another agent's session starts and is sent to, and the
    /// starting agent is not removed under it. Given up on, the start leaves
    /// nothing behind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_agent_that_hangs_while_it_starts_holds_up_no_other_send() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let injections = acp_of(&state);
        let gate = state.providers.gate();
        configure_fake(&state.paths, home.path(), "hangs", "FAKE_AGENT_SLOW=initialize=600");
        configure_fake(&state.paths, home.path(), "other", "");
        let dirs = workdirs(home.path(), &["hangs", "other"]);
        let plain = SendOptions::default();

        let starting = tokio::spawn({
            let (injections, providers, dir) = (injections.clone(), state.providers.clone(), dirs[0].to_string_lossy().into_owned());
            async move { injections.acp_start(providers.gate(), "hangs", &dir, "hello", &SendOptions::default()).await }
        });
        until("initialize", || was_sent(&dirs[0], "initialize")).await;

        let quickly = Duration::from_secs(10);
        let permit = tokio::time::timeout(Duration::from_secs(1), gate.permit()).await;
        assert!(permit.is_ok(), "the spawn gate is held while an agent starts");
        drop(permit);
        let other = tokio::time::timeout(quickly, injections.acp_start(gate, "other", &dirs[1].to_string_lossy(), "hi", &plain))
            .await
            .expect("not held up")
            .expect("started");
        until("the other turn", || injections.acp_handle(&other).is_some_and(|handle| !handle.busy())).await;
        tokio::time::timeout(quickly, injections.acp_send(gate, &other, "again", &plain))
            .await
            .expect("not held up")
            .expect("sent");

        let hangs = AcpAgentRegistry::of(&state.paths).get("hangs").expect("configured");
        let refused = injections.remove_acp_agent(gate, &hangs).await.expect_err("it is starting");
        assert!(refused.contains("running a turn or has a message waiting"), "{refused}");
        assert!(!starting.is_finished());

        starting.abort();
        let _ = starting.await;
        assert!(!injections.acp_agent_busy("hangs"), "nothing of the start is left");
        assert_eq!(injections.remove_acp_agent(gate, &hangs).await, Ok(true));
    }

    /// A stop asked for while a message is on its way to the driver is
    /// refused, and the message is taken: an archive racing a send loses.
    #[tokio::test]
    async fn a_stop_does_not_drop_a_message_on_its_way() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let injections = acp_of(&state);
        let gate = state.providers.gate();
        configure_fake(&state.paths, home.path(), "fake", "");
        let dir = workdirs(home.path(), &["work"]).remove(0);
        let id = injections
            .acp_start(gate, "fake", &dir.to_string_lossy(), "hello", &SendOptions::default())
            .await
            .expect("started");
        until("the first turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;

        // One thread: the driver reads both only once this test waits.
        let handle = injections.acp_handle(&id).expect("a handle");
        let stopping = handle.request_stop().expect("a driver");
        let delivery = handle.deliver(message("after", &SendOptions::default()), Placement::default());
        assert!(!stopping.await.expect("answered"), "a message was on its way");
        assert!(delivery.taken("Fake").await.is_ok(), "and it was taken");
    }

    /// The prompts the stand-in in `workdir` was sent, in order.
    fn prompts(workdir: &Path) -> Vec<String> {
        std::fs::read_to_string(workdir.join("agent-calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|call| call["method"] == "session/prompt")
            .map(|call| call["params"]["prompt"][0]["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// A message sent to the head of the queue goes ahead of the ones waiting
    /// and says where it landed. One that also stops the turn cancels the turn
    /// it lands behind, in the same step, and runs next; what it jumped then
    /// runs in the order it was sent. The cancelled turn's alert says it was
    /// stopped, with no error text, and with the messages still waiting.
    #[tokio::test]
    async fn a_message_sent_to_the_head_runs_next_and_its_stop_ends_the_turn_it_lands_behind() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let injections = acp_of(&state);
        let alerts = Arc::new(droppen_provider::testing::TurnAlerts::default());
        injections.host.attach_alerts(alerts.clone());
        let gate = state.providers.gate();
        configure_fake(&state.paths, home.path(), "fake", "");
        let dir = workdirs(home.path(), &["work"]).remove(0);
        let id = injections
            .acp_start(gate, "fake", &dir.to_string_lossy(), "hello", &SendOptions::default())
            .await
            .expect("started");
        until("the first turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
        let handle = injections.acp_handle(&id).expect("a handle");
        let tail = SendOptions::default();
        let head = SendOptions {
            queue_at: droppen_provider::QueueAt::Head,
            ..SendOptions::default()
        };
        let stop = SendOptions {
            interrupt: true,
            ..head.clone()
        };

        // A turn only a stop ends; nothing is in flight to stop as it starts.
        let long = injections.acp_send(gate, &id, "wait for me", &stop).await.expect("sent");
        assert_eq!((long.queued, long.position, long.interrupted), (false, None, false));
        until("the long turn", || handle.state().phase == droppen_provider::Phase::Working).await;

        let first = injections.acp_send(gate, &id, "first queued", &tail).await.expect("sent");
        let second = injections.acp_send(gate, &id, "second queued", &tail).await.expect("sent");
        assert_eq!((first.queued, first.position, second.position), (true, Some(1), Some(2)), "the tail by default");
        let jumped = injections.acp_send(gate, &id, "jumped", &head).await.expect("sent");
        assert_eq!((jumped.position, jumped.interrupted), (Some(1), false));
        let texts = || handle.state().queued_messages.into_iter().map(|queued| queued.text).collect::<Vec<_>>();
        assert_eq!(texts(), ["jumped", "first queued", "second queued"]);

        let urgent = injections.acp_send(gate, &id, "urgent", &stop).await.expect("sent");
        assert_eq!((urgent.queued, urgent.position, urgent.interrupted), (true, Some(1), true));
        until("every message to run", || prompts(&dir).len() == 6 && !handle.busy()).await;
        assert_eq!(prompts(&dir), ["hello", "wait for me", "urgent", "jumped", "first queued", "second queued"]);
        assert!(was_sent(&dir, "session/cancel"), "the long turn was cancelled");
        until("every turn's alert", || alerts.ends().len() == 6).await;
        assert_eq!(alerts.ends()[1], (droppen_sessions::InjectionRunState::Failed, None, true), "stopped, and it says so");
        let waiting = alerts.seen()[1].2.as_ref().map(|resident| resident.queued);
        assert_eq!(waiting, Some(4), "with the messages it was stopped for still queued");
        assert!(alerts.ends()[2..].iter().all(|end| end.0 == droppen_sessions::InjectionRunState::Ok && !end.2));
    }

    /// Every line of the session `id`'s transcript, unstamped: the bytes this
    /// and other versions read back.
    async fn transcript_lines(paths: &Paths, id: &str) -> Vec<String> {
        let (_, file) = AcpTranscripts::of(paths).locate(id).await.expect("its transcript");
        let text = std::fs::read_to_string(file).expect("transcript");
        assert!(text.ends_with('\n'), "every line is ended: {text}");
        text.lines().map(unstamped).collect()
    }

    /// A session's agent process is in the snapshot its driver hands a turn's
    /// alert ([`RunHost::driver_states_of`]), idle as the turn left it, as
    /// well as in the one the session list asks the providers for.
    #[tokio::test]
    async fn an_acp_session_is_in_its_turn_alert_s_snapshot() {
        let home = tempfile::tempdir().expect("tempdir");
        let registry = droppen_provider::testing::injection_registry(home.path());
        let paths = registry.host.paths.clone();
        let alerts = Arc::new(droppen_provider::testing::TurnAlerts::default());
        registry.host.attach_alerts(alerts.clone());
        let providers = droppen_provider::ProviderRegistry::new(registry, acp_only);
        configure_fake(&paths, home.path(), "fake", "");
        let dir = workdirs(home.path(), &["work"]).remove(0);
        let runs = providers.provider::<Acp>().expect("the ACP provider").runs().clone();
        let id = runs.acp_start(providers.gate(), "fake", &dir.to_string_lossy(), "hi", &SendOptions::default()).await.expect("started");
        until("the turn's alert", || !alerts.seen().is_empty()).await;
        let (source, alerted, resident) = alerts.seen().remove(0);
        assert_eq!((source, alerted.as_str()), (Source::Acp, id.as_str()));
        assert_eq!(resident.map(|resident| resident.phase), Some(droppen_sessions::ResidentPhase::Idle), "its agent process, as the turn left it");
        let listed = providers.driver_states().resident(Source::Acp, &id).expect("in the providers' snapshot");
        assert_eq!(listed.phase, droppen_sessions::ResidentPhase::Idle);
    }

    /// What the sessions' feeds and the session list were told, in order: a
    /// feed's poke by its key, and a list's refresh by the session it names.
    #[derive(Default)]
    struct Told(Mutex<Vec<String>>);

    impl Told {
        /// Everything told since the last call.
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut self.0.lock().unwrap())
        }
    }

    impl droppen_provider::SessionFeeds for Told {
        fn poke(&self, key: &str) {
            self.0.lock().unwrap().push(format!("feed {key}"));
        }
    }

    impl droppen_http::refresh::RefreshSink for Told {
        fn request_refresh(&self, expected: Option<(&dyn std::fmt::Display, &str)>) {
            let named = expected.map(|(source, id)| format!(" {source}/{id}")).unwrap_or_default();
            self.0.lock().unwrap().push(format!("list{named}"));
        }

        fn publish(&self, _frame: String) {}
    }

    /// A session whose agent process is gone reads as working while the agent
    /// starts again for its next message: the process, then `session/load`,
    /// held here. Its feed and the list are told at once, not at their next
    /// poll. Meanwhile the session still says how its last turn ended, as it
    /// did before the message was sent; a start given up on puts that back as
    /// it was, and says so too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_reads_as_working_while_its_agent_restarts_for_a_message() {
        let home = tempfile::tempdir().expect("tempdir");
        let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
        let injections = acp_of(&state);
        let gate = state.providers.gate();
        let told = Arc::new(Told::default());
        injections
            .host
            .attach_listeners(told.clone(), droppen_http::refresh::Refresh::new(told.clone()));
        let announced = [
            format!("feed {}", injections.host.key_of(Source::Acp, &id)),
            format!("list {}/{id}", Source::Acp),
        ];
        let shown = |injection: Option<Injection>| injection.map(|injection| (injection.state, injection.started_at, injection.finished_at.0));
        let last = shown(state.providers.injection_for(Source::Acp, &id));
        assert_eq!(
            last.as_ref().map(|last| last.0),
            Some(droppen_sessions::InjectionRunState::Ok),
            "the first turn ended"
        );

        // A changed environment ends the idle process, so the next message
        // starts the agent again: one that holds `session/load`.
        let slow = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: None.into(),
            args: None.into(),
            env: Some("FAKE_AGENT_SLOW=session/load=600".to_string()).into(),
        };
        injections.reconfigure_acp_agent(gate, "fake", &slow).await.expect("reconfigured");
        until("the process to go", || injections.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
        told.take();
        let sending = tokio::spawn({
            let (injections, providers, id) = (injections.clone(), state.providers.clone(), id.clone());
            async move { injections.acp_send(providers.gate(), &id, "again", &SendOptions::default()).await }
        });
        until("session/load", || was_sent(&dir, "session/load")).await;
        assert_eq!(told.take(), announced, "the starting agent is announced");

        let resident = state.providers.resident_info(Source::Acp, &id).expect("the starting agent is on view");
        assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Starting);
        assert_eq!(
            resident.activity(),
            droppen_sessions::SessionActivity::Working,
            "at work on the message, not idle"
        );
        assert_eq!(
            shown(state.providers.injection_for(Source::Acp, &id)),
            last,
            "the last turn stays on view"
        );
        let listed = state
            .providers
            .driver_states()
            .resident(Source::Acp, &id)
            .expect("in the providers' snapshot");
        assert_eq!(listed.phase, droppen_sessions::ResidentPhase::Starting);
        assert!(!sending.is_finished(), "the message waits for the agent");

        sending.abort();
        let _ = sending.await;
        assert_eq!(told.take(), announced, "so is the start given up on");
        assert!(state.providers.resident_info(Source::Acp, &id).is_none(), "no agent process is left");
        assert_eq!(
            shown(state.providers.injection_for(Source::Acp, &id)),
            last,
            "the session is as the start found it"
        );
    }

    /// The last turn stays on view until the next one starts, on an agent
    /// started again for the message as on one that was running: the driver
    /// opens with what its handle showed. Held here at the switch to the model
    /// the message asks for, after the driver took it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_restarted_agent_keeps_the_last_turn_on_view_until_it_runs_the_next() {
        let home = tempfile::tempdir().expect("tempdir");
        let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
        let injections = acp_of(&state);
        let gate = state.providers.gate();
        let shown = |injection: Option<Injection>| injection.map(|injection| (injection.state, injection.started_at, injection.finished_at.0));
        let last = shown(state.providers.injection_for(Source::Acp, &id));
        assert!(last.is_some(), "the first turn ended");

        let slow = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: None.into(),
            args: None.into(),
            env: Some("FAKE_AGENT_SLOW=session/set_config_option=600".to_string()).into(),
        };
        injections.reconfigure_acp_agent(gate, "fake", &slow).await.expect("reconfigured");
        until("the process to go", || injections.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
        let switch = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            ..SendOptions::default()
        };
        injections.acp_send(gate, &id, "again", &switch).await.expect("taken");
        until("the switch", || was_sent(&dir, "session/set_config_option")).await;

        assert_eq!(
            shown(state.providers.injection_for(Source::Acp, &id)),
            last,
            "the last turn stays on view"
        );
    }

    /// A Stop while a session's agent starts again for a message is taken,
    /// not refused: it waits behind the message, and the driver cancels the
    /// turn the message starts as soon as it starts it. The message is one
    /// the stand-in holds open until it is cancelled.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_while_the_agent_restarts_ends_the_turn_it_starts() {
        let home = tempfile::tempdir().expect("tempdir");
        let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
        let injections = acp_of(&state);
        let gate = state.providers.gate();
        let first = state.providers.injection_for(Source::Acp, &id).expect("the first turn's").started_at;

        // Held at `session/load` long enough to be stopped meanwhile.
        let slow = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: None.into(),
            args: None.into(),
            env: Some("FAKE_AGENT_SLOW=session/load=3".to_string()).into(),
        };
        injections.reconfigure_acp_agent(gate, "fake", &slow).await.expect("reconfigured");
        until("the process to go", || injections.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
        let sending = tokio::spawn({
            let (injections, providers, id) = (injections.clone(), state.providers.clone(), id.clone());
            async move { injections.acp_send(providers.gate(), &id, "wait for me", &SendOptions::default()).await }
        });
        until("session/load", || was_sent(&dir, "session/load")).await;
        let resident = state.providers.resident_info(Source::Acp, &id).expect("the starting agent is on view");
        assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Starting);
        assert!(
            state.providers.interrupt(Source::Acp, &id),
            "a Stop during the start is taken, not refused"
        );

        sending.await.expect("joined").expect("the message is taken");
        let ended = || {
            state
                .providers
                .injection_for(Source::Acp, &id)
                .filter(|injection| injection.started_at != first && injection.state != droppen_sessions::InjectionRunState::Running)
        };
        until("the turn to end", || ended().is_some()).await;
        let ended = ended().expect("ended");
        assert!(ended.interrupted, "the turn ends as stopped: {ended:?}");
        assert!(was_sent(&dir, "session/cancel"), "the agent was told to cancel it");
    }

    /// A Stop names the turn it means, and stops no other. Two messages are
    /// sent while the agent starts, then a Stop, then a third. The first turn
    /// is over before the driver reads the Stop: the agent no longer has the
    /// model it asks for — which it offered when it was last asked — so it
    /// ends at once. The Stop then leaves the
    /// second turn running. The third message is taken only once the driver
    /// has read the Stop. A Stop sent now names the second turn, and stops it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_does_not_cancel_the_turn_after_the_one_it_meant() {
        let home = tempfile::tempdir().expect("tempdir");
        let (state, id, dir) = one_turn(home.path(), "", "hello", &SendOptions::default()).await;
        let injections = acp_of(&state);
        let gate = state.providers.gate();
        let slow = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: None.into(),
            args: None.into(),
            env: Some("FAKE_AGENT_SLOW=session/load=3".to_string()).into(),
        };
        injections.reconfigure_acp_agent(gate, "fake", &slow).await.expect("reconfigured");
        until("the process to go", || injections.acp_handle(&id).is_some_and(|handle| !handle.alive())).await;
        let stale = crate::protocol::config_options(&json!({"configOptions": [
            {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "fake:small",
             "options": [{"value": "fake:small", "name": "Small"}, {"value": "no-such-model", "name": "Gone"}]},
        ]}));
        injections.remember_acp_options("fake", &stale, &[], None);
        let send = |text: &'static str, model: Option<&'static str>| {
            let (injections, providers, id) = (injections.clone(), state.providers.clone(), id.clone());
            tokio::spawn(async move {
                let options = SendOptions {
                    model: model.map(str::to_owned),
                    ..SendOptions::default()
                };
                injections.acp_send(providers.gate(), &id, text, &options).await
            })
        };
        let refused = send("first", Some("no-such-model"));
        until("session/load", || was_sent(&dir, "session/load")).await;
        let held = send("wait for me", None);
        let on_their_way = || {
            injections
                .acp_handle(&id)
                .map_or(0, |handle| handle.counters().0.load(std::sync::atomic::Ordering::Acquire))
        };
        until("the second message on its way", || on_their_way() == 2).await;
        let resident = state.providers.resident_info(Source::Acp, &id).expect("the starting agent is on view");
        assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Starting);
        assert!(state.providers.interrupt(Source::Acp, &id), "a Stop during the start is taken");
        let after = send("after the stop", None);

        refused.await.expect("joined").expect("taken");
        held.await.expect("joined").expect("taken");
        assert!(after.await.expect("joined").expect("taken").queued, "behind the second turn");
        let second = state.providers.injection_for(Source::Acp, &id).expect("the second turn's");
        assert_eq!(second.state, droppen_sessions::InjectionRunState::Running, "the second turn runs");
        // A cancel the driver sent is in the agent's call log within a
        // moment; a second is far longer than that.
        let quiet = std::time::Instant::now() + Duration::from_secs(1);
        while std::time::Instant::now() < quiet {
            assert!(!was_sent(&dir, "session/cancel"), "the Stop meant the first turn, not the second");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let still = state.providers.injection_for(Source::Acp, &id).expect("the second turn's");
        assert_eq!((still.state, still.started_at), (second.state, second.started_at), "it runs on");

        assert!(state.providers.interrupt(Source::Acp, &id), "a Stop now names the second turn");
        until("the second turn's cancel", || was_sent(&dir, "session/cancel")).await;
    }

    /// A message whose model the agent is switched to first reads as starting
    /// while the switch runs: the driver has taken it off the queue, so it is
    /// neither queued nor idle, and the session stays busy. A Stop meanwhile is
    /// taken, not refused, and stops the turn the message starts. Held here at
    /// `session/set_config_option`, for a message the stand-in holds open until
    /// it is cancelled.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_reads_as_starting_while_its_model_is_switched() {
        let home = tempfile::tempdir().expect("tempdir");
        let (state, id, dir) = one_turn(
            home.path(),
            "FAKE_AGENT_SLOW=session/set_config_option=3",
            "hello",
            &SendOptions::default(),
        )
        .await;
        let injections = acp_of(&state);
        let switch = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            ..SendOptions::default()
        };
        injections
            .acp_send(state.providers.gate(), &id, "wait for me", &switch)
            .await
            .expect("taken");
        until("the switch", || was_sent(&dir, "session/set_config_option")).await;

        let resident = state.providers.resident_info(Source::Acp, &id).expect("its agent process");
        assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Starting);
        assert_eq!(
            resident.activity(),
            droppen_sessions::SessionActivity::Working,
            "at work on the message, not idle"
        );
        assert_eq!(resident.queued, 0, "the message is off the queue");
        assert!(injections.acp_handle(&id).expect("its handle").busy(), "the session is busy");
        assert!(
            state.providers.interrupt(Source::Acp, &id),
            "a Stop during the switch is taken, not refused"
        );

        until("the turn's cancel", || was_sent(&dir, "session/cancel")).await;
        let ended = || {
            state
                .providers
                .injection_for(Source::Acp, &id)
                .filter(|injection| injection.state != droppen_sessions::InjectionRunState::Running && injection.interrupted)
        };
        until("the turn to end as stopped", || ended().is_some()).await;
        let resident = state.providers.resident_info(Source::Acp, &id).expect("its agent process");
        assert_eq!(resident.phase, droppen_sessions::ResidentPhase::Idle, "and then the session is idle");
    }

    /// A message whose `session/prompt` cannot reach the agent once its model
    /// was switched fails, and says so, as one whose switch the agent never
    /// answers does: an error in the transcript, its receipt failed, and the
    /// session's last turn failed. Here the agent stops reading once it has
    /// switched, and the message is longer than a pipe holds, so its prompt is
    /// never written, and the error says the agent stopped reading.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_whose_prompt_cannot_be_written_after_its_switch_fails() {
        use droppen_provider::receipts::{now_ms, Claim, Kind};
        let home = tempfile::tempdir().expect("tempdir");
        let (state, id, _dir) = one_turn(
            home.path(),
            "FAKE_AGENT_DEAF=session/set_config_option=600",
            "hello",
            &SendOptions::default(),
        )
        .await;
        let injections = acp_of(&state);
        let receipts = injections.host.receipts().clone();
        let Claim::Owned { qid } = receipts
            .claim("client-1", Kind::Message, Source::Acp, Some(&id), now_ms())
            .expect("claimed")
        else {
            panic!("a new claim");
        };
        receipts.complete("client-1", "{}", None, now_ms());
        let options = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            message_id: Some(qid),
            ..SendOptions::default()
        };
        injections
            .acp_send(state.providers.gate(), &id, &"x".repeat(1 << 20), &options)
            .await
            .expect("taken");
        until("the agent process to go", || {
            injections.acp_handle(&id).is_some_and(|handle| !handle.alive())
        })
        .await;

        let receipt = receipts
            .for_session(Source::Acp, &id, now_ms())
            .into_iter()
            .find(|receipt| receipt.client_message_id == "client-1")
            .expect("its receipt");
        assert_eq!(receipt.status, droppen_sessions::delivery::ReceiptStatus::Failed, "the message failed");
        let lines = transcript_lines(&state.paths, &id).await;
        assert_eq!(
            lines.last().map(String::as_str),
            Some(r#"{"message":"the agent did not read its input within 5s","type":"error","timestamp":"<timestamp>"}"#),
            "the transcript says why: the agent is there, and stopped reading"
        );
        let injection = injections
            .acp_handle(&id)
            .and_then(|handle| handle.injection())
            .expect("the session's last turn");
        assert_eq!(
            injection.state,
            droppen_sessions::InjectionRunState::Failed,
            "and so does the session's row"
        );
    }

    /// Start a session on the stand-in, configured with `env`, with one
    /// message, and wait for its turn to end; its id and working directory.
    async fn one_turn(home: &Path, env: &str, text: &str, options: &SendOptions) -> (AcpAlone, String, PathBuf) {
        let state = acp_alone(home);
        let injections = acp_of(&state);
        let gate = state.providers.gate();
        configure_fake(&state.paths, home, "fake", env);
        let dir = workdirs(home, &["work"]).remove(0);
        let id = injections.acp_start(gate, "fake", &dir.to_string_lossy(), text, options).await.expect("started");
        until("the turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
        (state, id, dir)
    }

    /// A session's first turn: its header, the message, the model and effort
    /// it runs on, then the turn as it streamed, each run of deltas followed
    /// by the record that closes it.
    #[tokio::test]
    async fn a_turn_is_written_down_line_for_line() {
        let home = tempfile::tempdir().expect("tempdir");
        let (state, id, dir) = one_turn(home.path(), "", "hi there", &SendOptions::default()).await;
        let lines = transcript_lines(&state.paths, &id).await;
        let cwd = json!(dir.to_string_lossy()).to_string();
        assert_eq!(
            lines[0],
            format!(r#"{{"id":"{id}","agent":"fake","agentSessionId":"f00dfeed0123456789abcdef01234567","cwd":{cwd},"type":"session","timestamp":"<timestamp>"}}"#)
        );
        assert_eq!(
            lines[1..],
            [
                r#"{"text":"hi there","images":[],"files":[],"type":"user","timestamp":"<timestamp>"}"#,
                r#"{"model":"fake:small","effort":"auto","permission":"default","type":"config","timestamp":"<timestamp>"}"#,
                r#"{"kind":"thinking","text":"Thinking about ","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"kind":"thinking","text":"hi there","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"text":"Thinking about hi there","type":"thinking","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","title":"echo hi","kind":"execute","input":{"cmd":"echo hi"},"type":"tool_call","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","status":"completed","output":"hi","type":"tool_result","timestamp":"<timestamp>"}"#,
                r#"{"kind":"text","text":"Hello ","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"kind":"text","text":"from the agent","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"used":4020,"size":128000,"type":"usage","timestamp":"<timestamp>"}"#,
                r#"{"text":"Hello from the agent","type":"assistant","timestamp":"<timestamp>"}"#,
                r#"{"stopReason":"end_turn","type":"turn_end","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    /// A message's attachments are written down with it, and a model the
    /// model list would leave out is written down as `null`, not left out.
    #[tokio::test]
    async fn attachments_and_a_hidden_model_are_written_down_as_they_are() {
        let home = tempfile::tempdir().expect("tempdir");
        let options = SendOptions {
            images: vec!["/u/a.png".into()],
            files: vec!["/u/notes.txt".into(), "/u/b c.md".into()],
            ..SendOptions::default()
        };
        let (state, id, _) = one_turn(home.path(), "FAKE_AGENT_FIRST_MODEL=sk-ant-model-like-a-key", "see these", &options).await;
        assert_eq!(
            transcript_lines(&state.paths, &id).await[1..3],
            [
                r#"{"text":"see these","images":["/u/a.png"],"files":["/u/notes.txt","/u/b c.md"],"type":"user","timestamp":"<timestamp>"}"#,
                r#"{"model":null,"effort":"auto","permission":"default","type":"config","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    /// A model the agent does not have is refused before the session exists,
    /// with the ones it has — asked of the agent first when nobody had. One it
    /// no longer has since it was asked fails the message before its turn: the
    /// message is written down, then why, and nothing of a turn.
    #[tokio::test]
    async fn a_model_the_agent_does_not_have_is_refused_or_written_down_as_an_error() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state);
        let gate = state.providers.gate();
        configure_fake(&state.paths, home.path(), "fake", "");
        let dir = workdirs(home.path(), &["work"]).remove(0);
        let picked = SendOptions {
            model: Some("not-a-model".into()),
            ..SendOptions::default()
        };
        let refused = runs.acp_start(gate, "fake", &dir.to_string_lossy(), "hi", &picked).await.expect_err("refused");
        assert_eq!(refused.to_string(), r#"fake has no model "not-a-model"; it offers "fake:small", "openrouter:vendor/big""#);
        assert!(!was_sent(&dir, "session/new"), "no session was opened for it");
        assert!(runs.acp_servers.lock().unwrap().is_empty(), "and none is left behind");

        // What the agent offered when it was asked, which it no longer does.
        let stale = crate::protocol::config_options(&json!({"configOptions": [
            {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "fake:small",
             "options": [{"value": "fake:small", "name": "Small"}, {"value": "not-a-model", "name": "Gone"}]},
        ]}));
        runs.remember_acp_options("fake", &stale, &[], None);
        let id = runs.acp_start(gate, "fake", &dir.to_string_lossy(), "hi", &picked).await.expect("started");
        until("the turn", || runs.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
        assert_eq!(
            transcript_lines(&state.paths, &id).await[1..],
            [
                r#"{"text":"hi","images":[],"files":[],"type":"user","timestamp":"<timestamp>"}"#,
                r#"{"message":"fake has no model \"not-a-model\"; it offers \"fake:small\", \"openrouter:vendor/big\"","type":"error","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    /// An effort the model a message switches to does not take, where the
    /// agent says so only once switched, fails the message before its turn
    /// with that model's rungs: never another rung than the one asked for.
    /// What the session was switched to is written down, as it runs on it.
    #[tokio::test]
    async fn an_effort_the_switched_model_does_not_take_is_written_down_as_an_error() {
        let home = tempfile::tempdir().expect("tempdir");
        let picked = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            effort: Some("auto".into()),
            ..SendOptions::default()
        };
        let (state, id, _) = one_turn(home.path(), "FAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high", "hi", &picked).await;
        assert_eq!(
            transcript_lines(&state.paths, &id).await[1..],
            [
                r#"{"text":"hi","images":[],"files":[],"type":"user","timestamp":"<timestamp>"}"#,
                r#"{"model":"openrouter:vendor/big","effort":"low","permission":"default","type":"config","timestamp":"<timestamp>"}"#,
                r#"{"message":"fake has no effort \"auto\" for \"openrouter:vendor/big\"; it offers \"low\", \"high\"","type":"error","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    /// A turn the agent answers with an error ends with what it streamed,
    /// closed, then the error in place of a `turn_end`.
    #[tokio::test]
    async fn a_turn_the_agent_fails_is_written_down_as_an_error() {
        let home = tempfile::tempdir().expect("tempdir");
        let (state, id, _) = one_turn(home.path(), "", "fail", &SendOptions::default()).await;
        assert_eq!(
            transcript_lines(&state.paths, &id).await[1..],
            [
                r#"{"text":"fail","images":[],"files":[],"type":"user","timestamp":"<timestamp>"}"#,
                r#"{"model":"fake:small","effort":"auto","permission":"default","type":"config","timestamp":"<timestamp>"}"#,
                r#"{"kind":"text","text":"Trying","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"text":"Trying","type":"assistant","timestamp":"<timestamp>"}"#,
                r#"{"message":"the model is unavailable","type":"error","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[tokio::test]
    async fn a_check_that_gets_no_answer_leaves_nothing_running_and_no_scratch_directory() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let record = tempfile::tempdir().expect("tempdir");
        let agent = deaf_agent(record.path());
        let check = acp_of(&state).check_acp_agent_within(&agent, Duration::from_secs(2)).await;
        assert_eq!(check.state, AcpCheckState::Failed);
        assert!(
            check.error.0.as_deref().is_some_and(|error| error.contains("did not answer initialize")),
            "{check:?}"
        );
        let (scratch, helper) = recorded(record.path());
        assert!(
            scratch.file_name().is_some_and(|name| name.to_string_lossy().starts_with("droppen-acp-check-")),
            "{}",
            scratch.display()
        );
        assert!(!scratch.exists(), "{} is left behind", scratch.display());
        gone(helper).await;
    }

    #[tokio::test]
    async fn a_check_whose_request_is_cancelled_leaves_nothing_running_and_no_scratch_directory() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let record = tempfile::tempdir().expect("tempdir");
        let agent = deaf_agent(record.path());
        // The stand-in never answers, so the check cannot come back on its
        // own; wait until it has started and recorded itself, and drop it
        // there — the cancellation under test, made while it waits for
        // `initialize`. A wall-clock deadline cancels a request the machine
        // has not begun, and what the test then reads is a record that does
        // not exist yet. The wait is bounded, and ends as soon as the
        // stand-in is up.
        let runs = acp_of(&state);
        let check = runs.check_acp_agent(&agent);
        tokio::select! {
            answered = check => panic!("the check ended without being cancelled: {answered:?}"),
            _ = until("the stand-in to record where it runs and its helper", || {
                // Written, not merely created: the drop below would end a
                // shell between the two if only the file's existence counted.
                std::fs::read_to_string(record.path().join("cwd"))
                    .is_ok_and(|cwd| cwd.contains("droppen-acp-check-"))
                    && std::fs::read_to_string(record.path().join("helper"))
                        .is_ok_and(|helper| helper.trim().parse::<u32>().is_ok())
            }) => {}
        }
        let (scratch, helper) = recorded(record.path());
        assert!(!scratch.exists(), "{} is left behind", scratch.display());
        gone(helper).await;
    }
    /// A step of a spawn, as [`droppen_provider::testing::Step`] records it.
    fn step(what: &'static str, gate: bool, claim: Option<bool>) -> droppen_provider::testing::Step {
        droppen_provider::testing::Step { what, gate, claim }
    }

    /// An ACP start holds the spawn gate only to put the session's placeholder
    /// in the map, and starts its agent outside it; a send that reopens a
    /// session does the same. An archive asks for the stop under the gate and
    /// waits for it outside. No ACP session is claimed.
    #[tokio::test]
    async fn acp_starts_and_archives_hold_the_gate_only_around_the_map() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let injections = acp_of(&state);
        let gate = state.providers.gate();
        configure_fake(&state.paths, home.path(), "fake", "");
        let dir = workdirs(home.path(), &["work"]).remove(0);
        let plain = SendOptions::default();

        let id = injections.acp_start(gate, "fake", &dir.to_string_lossy(), "hello", &plain).await.expect("started");
        assert_eq!(
            injections.host.steps(),
            [step("agent placeholder", true, Some(false)), step("agent started", false, Some(false))]
        );
        until("the first turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;

        if let Some(stopping) = injections.acp_handle(&id).expect("a handle").request_stop() {
            let _ = stopping.await;
        }
        until("the process to go", || injections.acp_handle(&id).is_none_or(|handle| !handle.alive())).await;
        injections.acp_send(gate, &id, "again", &plain).await.expect("reopened");
        assert_eq!(
            injections.host.steps()[2..],
            [step("agent placeholder", true, Some(false)), step("agent started", false, Some(false))]
        );
        until("the second turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;

        tokio::time::timeout(Duration::from_secs(10), injections.archive_acp(gate, &id))
            .await
            .expect("the archive waits for its agent's stop outside the gate")
            .expect("archived");
        assert_eq!(injections.host.steps()[4..], [step("agent stopping", false, Some(false))]);
    }

    /// The provider registry lends its own spawn gate, the one its routes take
    /// too: a start and a send through it hold that gate around the map, and
    /// an archive through it waits for as long as that gate is held.
    #[tokio::test]
    async fn the_provider_registry_lends_its_own_gate() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let (providers, injections) = (state.providers.clone(), acp_of(&state));
        configure_fake(&state.paths, home.path(), "fake", "");
        let dir = workdirs(home.path(), &["work"]).remove(0).to_string_lossy().into_owned();
        let options = SendOptions {
            acp_agent: Some("fake".into()),
            ..SendOptions::default()
        };

        let id = providers.start_new_session(Source::Acp, &dir, "hello", &options).await.expect("started");
        assert_eq!(injections.host.steps()[0], step("agent placeholder", true, Some(false)));
        until("the first turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;
        if let Some(stopping) = injections.acp_handle(&id).expect("a handle").request_stop() {
            let _ = stopping.await;
        }
        until("the process to go", || injections.acp_handle(&id).is_none_or(|handle| !handle.alive())).await;
        providers.send_to_session(Source::Acp, &id, None, "again", &SendOptions::default()).await.expect("reopened");
        assert_eq!(injections.host.steps()[2], step("agent placeholder", true, Some(false)));
        until("the second turn", || injections.acp_handle(&id).is_some_and(|handle| !handle.busy())).await;

        let held = providers.gate().permit().await;
        let archive = tokio::spawn({
            let (providers, id) = (providers.clone(), id.clone());
            async move { providers.archive(Source::Acp, &id).await }
        });
        // Among the registry's gate's waiters: an archive lent another gate
        // never would be.
        until("the archive to wait for the registry's gate", || providers.gate().waiting() == 1).await;
        drop(held);
        tokio::time::timeout(Duration::from_secs(10), archive)
            .await
            .expect("the archive ends once the registry's gate is free: it waits for its agent's stop outside it")
            .expect("joined")
            .expect("archived");
    }
    /// Asking an agent what it offers, or checking that it answers, starts it
    /// in a scratch directory and outside the spawn gate: neither runs a
    /// session, and a slow agent must not hold up every send.
    #[tokio::test]
    async fn a_probe_and_a_check_start_their_agent_outside_the_gate() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let injections = acp_of(&state);
        configure_fake(&state.paths, home.path(), "fake", "");
        let agent = AcpAgentRegistry::of(&state.paths).get("fake").expect("configured");

        injections.acp_options(&agent).await.expect("its options");
        let check = injections.check_acp_agent(&agent).await;
        assert_eq!(check.state, AcpCheckState::Ready, "{check:?}");
        assert_eq!(
            injections.host.steps(),
            [step("agent probed", false, None), step("agent checked", false, None)]
        );
    }

    #[test]
    fn apply_cold_picks_fills_valid_open_settings_skips_stale_and_omits_chat_permission() {
        let agent = AcpAgent {
            id: "fake".into(),
            name: "Fake".into(),
            command: "fake".into(),
            args: Vec::new(),
            env: Vec::new(),
            last_check: None,
        };
        let offered: Vec<ConfigOption> = serde_json::from_value(serde_json::json!([
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "default-m",
                "options": [
                    { "value": "default-m", "name": "Default" },
                    { "value": "fast-m", "name": "Fast" }
                ]
            },
            {
                "id": "thought",
                "name": "Effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": "medium",
                "options": [
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High" }
                ]
            },
            {
                "id": "mode",
                "name": "Mode",
                "category": "mode",
                "type": "select",
                "currentValue": "ask",
                "options": [
                    { "value": "ask", "name": "Ask" },
                    { "value": "auto", "name": "Auto" }
                ]
            }
        ]))
        .expect("offered");

        // 1. Valid persisted picks fill open fields without overriding explicit ones.
        let picks = droppen_provider::Picks {
            model: Some("fast-m".into()),
            effort: Some("high".into()),
            permission: Some("auto".into()),
        };
        let mut msg = message("hello", &SendOptions::default());
        apply_cold_picks(&agent, &offered, &[], None, true, &picks, false, &mut msg);
        assert_eq!(msg.model.as_deref(), Some("fast-m"));
        assert_eq!(msg.effort.as_deref(), Some("high"));
        assert_eq!(msg.permission.as_deref(), Some("auto"));

        // 2. Chats never adopt a persisted permission mode.
        let mut chat_msg = message("hello", &SendOptions::default());
        apply_cold_picks(&agent, &offered, &[], None, true, &picks, true, &mut chat_msg);
        assert_eq!(chat_msg.model.as_deref(), Some("fast-m"));
        assert_eq!(chat_msg.effort.as_deref(), Some("high"));
        assert_eq!(chat_msg.permission, None);

        // 3. Stale values the agent no longer offers are skipped.
        let stale = droppen_provider::Picks {
            model: Some("removed-model".into()),
            effort: Some("removed-effort".into()),
            permission: Some("removed-mode".into()),
        };
        let mut stale_msg = message("hello", &SendOptions::default());
        apply_cold_picks(&agent, &offered, &[], None, true, &stale, false, &mut stale_msg);
        assert_eq!(stale_msg.model, None);
        assert_eq!(stale_msg.effort, None);
        assert_eq!(stale_msg.permission, None);

        // 3b. Per-model effort ladders: effort unique to target model is restored,
        //     while effort absent from target model's ladder is skipped (never clamped).
        let available = vec![
            "default-m-medium".to_string(),
            "default-m-high".to_string(),
            "fast-m-high".to_string(),
            "fast-m-max".to_string(),
        ];
        let wide_picks = droppen_provider::Picks {
            model: Some("fast-m".into()),
            effort: Some("max".into()),
            permission: None,
        };
        let mut wide_msg = message("hello", &SendOptions::default());
        apply_cold_picks(&agent, &offered, &available, None, true, &wide_picks, false, &mut wide_msg);
        assert_eq!(wide_msg.model.as_deref(), Some("fast-m"));
        assert_eq!(wide_msg.effort.as_deref(), Some("max"));

        let bad_effort_picks = droppen_provider::Picks {
            model: Some("fast-m".into()),
            effort: Some("medium".into()),
            permission: None,
        };
        let mut bad_effort_msg = message("hello", &SendOptions::default());
        apply_cold_picks(&agent, &offered, &available, None, true, &bad_effort_picks, false, &mut bad_effort_msg);
        assert_eq!(bad_effort_msg.model.as_deref(), Some("fast-m"));
        assert_eq!(
            bad_effort_msg.effort, None,
            "stored effort unsupported by target model must be skipped, never clamped"
        );

        // 3c. An agent known to offer nothing skips all stored picks so
        //     `check_picks` does not reject a flag-less cold follow-up.
        let mut empty_agent_msg = message("hello", &SendOptions::default());
        apply_cold_picks(&agent, &[], &[], None, true, &picks, false, &mut empty_agent_msg);
        assert_eq!(empty_agent_msg.model, None);
        assert_eq!(empty_agent_msg.effort, None);
        assert_eq!(empty_agent_msg.permission, None);

        // 4. Explicitly stored Turbo (on a Turbo-capable agent) and explicitly
        //    stored advertised dangerous modes (`yolo`) ARE restored on cold
        //    reopen, while unsupported ones are skipped with a user-visible notice.
        let turbo_agent = AcpAgent {
            id: "agy".into(),
            name: "Antigravity".into(),
            command: "agy".into(),
            args: vec!["acp".into()],
            env: Vec::new(),
            last_check: None,
        };
        let mut offered_with_yolo: Vec<ConfigOption> = offered
            .iter()
            .filter(|opt| !opt.is(category::MODE))
            .cloned()
            .collect();
        offered_with_yolo.push(
            serde_json::from_value(serde_json::json!({
                "id": "mode-yolo",
                "name": "Mode",
                "category": "mode",
                "type": "select",
                "currentValue": "ask",
                "options": [
                    { "value": "ask", "name": "Ask" },
                    { "value": "yolo", "name": "YOLO" }
                ]
            }))
            .expect("yolo mode"),
        );
        for (stored, expected) in [("turbo", Some("turbo")), ("TURBO", None), ("yolo", Some("yolo")), ("YOLO", None)] {
            let dangerous_picks = droppen_provider::Picks {
                model: Some("fast-m".into()),
                effort: Some("high".into()),
                permission: Some(stored.into()),
            };
            let mut msg = message("hello", &SendOptions::default());
            let notices = apply_cold_picks(&turbo_agent, &offered_with_yolo, &[], None, true, &dangerous_picks, false, &mut msg).notices;
            assert_eq!(msg.model.as_deref(), Some("fast-m"), "safe model still restored for {stored}");
            assert_eq!(msg.effort.as_deref(), Some("high"), "safe effort still restored for {stored}");
            assert_eq!(msg.permission.as_deref(), expected, "cold reopen permission for {stored}");
            if expected.is_none() {
                assert_eq!(notices.len(), 1, "skipped permission {stored} must emit user-visible notice");
            } else {
                assert!(notices.is_empty(), "restored permission {stored} emits no skip notice");
            }
        }
        // Turbo on an agent without `turbo::skip` is skipped with a notice.
        let turbo_picks = droppen_provider::Picks {
            permission: Some("turbo".into()),
            ..Default::default()
        };
        let mut unsupported_turbo_msg = message("hello", &SendOptions::default());
        let notices = apply_cold_picks(&agent, &offered, &[], None, true, &turbo_picks, false, &mut unsupported_turbo_msg).notices;
        assert_eq!(unsupported_turbo_msg.permission, None);
        assert_eq!(notices.len(), 1, "unsupported Turbo skip emits a notice");
    }

    /// Cross-process ACP cold reopen: a session that previously ran with Turbo
    /// and exited idle restores `--dangerously-skip-permissions` seamlessly on
    /// the next message (including a bus message with `picks.permission = Some("turbo")`),
    /// and archiving turns Turbo off cleanly.
    #[tokio::test]
    async fn cold_acp_reopen_restores_turbo_flag() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let injections = acp_of(&state);
        let gate = state.providers.gate();
        let dir = workdirs(home.path(), &["work"]).remove(0);
        let argv_log = dir.join("argv.log");

        // Build a fake `agy` binary (matching `turbo::skip`'s id+program) that
        // logs its argv on every spawn and execs the repository's stand-in ACP agent.
        let bin_dir = home.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let fake_agent = bin_dir.join("fake-agent");
        std::fs::write(&fake_agent, include_str!("../../droppen-server/tests/support/fake_acp_agent.py")).expect("fake agent");
        let agy_bin = bin_dir.join("agy");
        let wrapper = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
            argv_log.display(),
            fake_agent.display(),
        );
        std::fs::write(&agy_bin, wrapper).expect("write fake agy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).expect("chmod fake");
            std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755)).expect("chmod agy");
        }
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(agy_bin.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some(String::new()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("agy", &patch).expect("configure agy");

        // 1. Explicit start with Turbo ON passes `--dangerously-skip-permissions`.
        let start_opts = SendOptions {
            permission: Some("turbo".into()),
            ..SendOptions::default()
        };
        let id = injections
            .acp_start(gate, "agy", &dir.to_string_lossy(), "start in turbo", &start_opts)
            .await
            .expect("start with turbo");
        until("first turn idle", || injections.acp_handle(&id).is_some_and(|h| !h.busy())).await;
        if let Some(stopping) = injections.acp_handle(&id).expect("handle").request_stop() {
            let _ = stopping.await;
        }
        until("process stopped", || injections.acp_handle(&id).is_none_or(|h| !h.alive())).await;

        // 2. Cold reopen carrying persisted `picks.permission = Some("turbo")`
        //    restores `--dangerously-skip-permissions` and keeps Turbo active.
        let cold_opts = SendOptions {
            picks: droppen_provider::Picks {
                permission: Some("turbo".into()),
                ..Default::default()
            },
            ..SendOptions::default()
        };
        injections
            .acp_send(gate, &id, "cold follow-up", &cold_opts)
            .await
            .expect("cold reopen succeeds with turbo");
        until("second turn idle", || injections.acp_handle(&id).is_some_and(|h| !h.busy())).await;

        let spawns: Vec<String> = std::fs::read_to_string(&argv_log)
            .expect("argv log")
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(spawns.len(), 2, "expected initial start + cold reopen: {spawns:?}");
        assert!(
            spawns[0].contains("--dangerously-skip-permissions"),
            "explicit Turbo start must pass skip flag: {}",
            spawns[0]
        );
        assert!(
            spawns[1].contains("--dangerously-skip-permissions"),
            "cold reopen must restore Turbo skip flag: {}",
            spawns[1]
        );
        let live = injections.acp_handle(&id).expect("reopened handle");
        assert!(live.wants_turbo(), "reopened resident must have Turbo on");
        if let Some(stopping) = live.request_stop() {
            let _ = stopping.await;
        }
    }

    /// M3 (#772 + #770): on a cold ACP reopen, effort validation must run
    /// against the restored target model's own ladder (never the default
    /// model's ladder) — rejecting unsupported explicit efforts synchronously
    /// without clamping, and skipping stale stored efforts so a flag-less
    /// follow-up does not fail mid-turn.
    #[tokio::test]
    async fn cold_acp_reopen_validates_efforts_against_target_model_ladder_without_clamping() {
        let home = tempfile::tempdir().expect("tempdir");
        // Default `fake:small` accepts low/auto/high; `openrouter:vendor/big` accepts ONLY low/high.
        let env = "FAKE_AGENT_VARIANTS=1\nFAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high";
        let start_opts = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            effort: Some("high".into()),
            ..SendOptions::default()
        };
        let (state, id, _) = one_turn(home.path(), env, "start on big", &start_opts).await;
        let runs = acp_of(&state);
        let gate = state.providers.gate();

        // Shut down the resident and clear cached options so `learn_offer` must
        // probe from stored cold picks on the next send.
        if let Some(stopping) = runs.acp_handle(&id).expect("handle").request_stop() {
            let _ = stopping.await;
        }
        until("resident gone", || runs.acp_handle(&id).is_none_or(|h| !h.alive())).await;
        runs.forget_acp_options("fake");

        // 1. Caller sends explicit `effort = "auto"` (valid on default `fake:small`,
        //    INVALID on restored `openrouter:vendor/big`) with `model = None`:
        //    must be rejected synchronously naming `openrouter:vendor/big`'s ladder,
        //    without spawning a process or clamping.
        let bad_explicit = SendOptions {
            effort: Some("auto".into()),
            picks: droppen_provider::Picks {
                model: Some("openrouter:vendor/big".into()),
                effort: Some("high".into()),
                permission: None,
            },
            ..SendOptions::default()
        };
        let err = runs
            .acp_send(gate, &id, "try unsupported effort on cold big", &bad_explicit)
            .await
            .expect_err("effort unsupported by restored target model must be refused");
        let msg = err.to_string();
        assert!(
            msg.contains("openrouter:vendor/big") && msg.contains("\"low\"") && msg.contains("\"high\""),
            "refusal must name target model and its own ladder, got: {msg}"
        );
        assert!(
            runs.acp_handle(&id).is_none_or(|h| !h.alive()),
            "refused cold send must not spawn a process"
        );

        // 2. Flag-less follow-up whose stored `picks.effort` ("auto") is no longer
        //    supported by `openrouter:vendor/big`: `apply_cold_picks` drops the
        //    stale effort against `big`'s ladder (never clamping it) and reopens
        //    cleanly on `openrouter:vendor/big`.
        let stale_stored = SendOptions {
            picks: droppen_provider::Picks {
                model: Some("openrouter:vendor/big".into()),
                effort: Some("auto".into()),
                permission: None,
            },
            ..SendOptions::default()
        };
        runs.acp_send(gate, &id, "flagless with stale effort", &stale_stored)
            .await
            .expect("flag-less cold reopen must succeed after skipping stale effort");
        until("reopened turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
        let live = runs.acp_handle(&id).expect("live handle");
        let opts = live.options();
        assert_eq!(
            option_for(&opts, category::MODEL).and_then(|o| o.current_value.as_deref()),
            Some("openrouter:vendor/big"),
            "stored model must still be restored"
        );
        if let Some(stopping) = live.request_stop() {
            let _ = stopping.await;
        }
    }

    /// M3 (#772 + #770): explicit `model` + `effort` restored from persisted
    /// picks on cold reopen (where `effort` is valid on the restored wider model
    /// even though the agent's default model does not offer it) must pass #772's
    /// validation cleanly — both on flag-less follow-ups and effort-only sends.
    #[tokio::test]
    async fn cold_acp_reopen_accepts_explicit_effort_unique_to_restored_wide_model() {
        let home = tempfile::tempdir().expect("tempdir");
        // Default `fake:small` has only low/high; `openrouter:vendor/big` adds `max`.
        let env = "FAKE_AGENT_VARIANTS=1\nFAKE_AGENT_EFFORTS=fake:small=low/high,openrouter:vendor/big=low/high/max";
        let start_opts = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            effort: Some("max".into()),
            ..SendOptions::default()
        };
        let (state, id, _) = one_turn(home.path(), env, "start on big max", &start_opts).await;
        let runs = acp_of(&state);
        let gate = state.providers.gate();

        // Stop resident & clear offer cache so `learn_offer` probes on cold reopen.
        if let Some(stopping) = runs.acp_handle(&id).expect("handle").request_stop() {
            let _ = stopping.await;
        }
        until("resident gone", || runs.acp_handle(&id).is_none_or(|h| !h.alive())).await;
        runs.forget_acp_options("fake");

        // 1. Flag-less cold reopen with persisted `big` + `max`: must NOT be
        //    falsely rejected against default `fake:small` (`low`/`high`).
        let flagless = SendOptions {
            picks: droppen_provider::Picks {
                model: Some("openrouter:vendor/big".into()),
                effort: Some("max".into()),
                permission: None,
            },
            ..SendOptions::default()
        };
        runs.acp_send(gate, &id, "cold flagless restore big max", &flagless)
            .await
            .expect("explicit restored model+effort must pass #772 validation");
        until("flagless turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
        let live = runs.acp_handle(&id).expect("reopened handle");
        let opts = live.options();
        assert_eq!(
            option_for(&opts, category::MODEL).and_then(|o| o.current_value.as_deref()),
            Some("openrouter:vendor/big")
        );
        assert_eq!(
            option_for(&opts, category::THOUGHT_LEVEL).and_then(|o| o.current_value.as_deref()),
            Some("max")
        );
        if let Some(stopping) = live.request_stop() {
            let _ = stopping.await;
        }
        until("resident gone again", || runs.acp_handle(&id).is_none_or(|h| !h.alive())).await;

        // 2. Effort-only cold reopen (`model = None, effort = Some("max")`) with
        //    persisted `picks.model = Some("openrouter:vendor/big")`: must be
        //    checked against restored `openrouter:vendor/big` and accepted.
        let effort_only = SendOptions {
            effort: Some("max".into()),
            picks: droppen_provider::Picks {
                model: Some("openrouter:vendor/big".into()),
                effort: None,
                permission: None,
            },
            ..SendOptions::default()
        };
        runs.acp_send(gate, &id, "cold effort-only max on restored big", &effort_only)
            .await
            .expect("effort-only cold send valid for restored model must not be falsely rejected");
        until("effort-only turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
        let live2 = runs.acp_handle(&id).expect("reopened handle 2");
        let opts2 = live2.options();
        assert_eq!(
            option_for(&opts2, category::MODEL).and_then(|o| o.current_value.as_deref()),
            Some("openrouter:vendor/big")
        );
        assert_eq!(
            option_for(&opts2, category::THOUGHT_LEVEL).and_then(|o| o.current_value.as_deref()),
            Some("max")
        );
        if let Some(stopping) = live2.request_stop() {
            let _ = stopping.await;
        }
    }

    /// When a cold ACP send carries NO explicit picks and `learn_offer` probes
    /// only because persisted cold picks exist, a probe failure must log a
    /// warning, skip the unchecked stored picks, and still start the session
    /// normally — while a send with explicit picks still fails loudly on probe
    /// failure.
    #[tokio::test]
    async fn cold_acp_reopen_with_stored_only_picks_proceeds_when_probe_fails() {
        let home = tempfile::tempdir().expect("tempdir");
        let dir = home.path().join("workspace");
        std::fs::create_dir_all(&dir).expect("workspace");
        let state = acp_alone(home.path());
        let runs = acp_of(&state);
        let gate = state.providers.gate();

        let bin_dir = home.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let fail_once = home.path().join("fail-next-probe");
        let fake_agent = bin_dir.join("fake-agent");
        std::fs::write(&fake_agent, include_str!("../../droppen-server/tests/support/fake_acp_agent.py"))
            .expect("fake agent");
        let wrapper_bin = bin_dir.join("flaky-acp");
        let wrapper = format!(
            "#!/bin/sh\nif [ -f \"{}\" ]; then rm -f \"{}\"; echo 'probe failed intentionally' >&2; exit 1; fi\nexec \"{}\" \"$@\"\n",
            fail_once.display(),
            fail_once.display(),
            fake_agent.display(),
        );
        std::fs::write(&wrapper_bin, wrapper).expect("write wrapper");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).expect("chmod fake");
            std::fs::set_permissions(&wrapper_bin, std::fs::Permissions::from_mode(0o755)).expect("chmod wrapper");
        }
        let patch = crate::agents::AcpAgentUpdate {
            name: Some("Flaky".into()).into(),
            command: Some(wrapper_bin.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some("FAKE_AGENT_VARIANTS=1\nFAKE_AGENT_EFFORTS=openrouter:vendor/big=low/high".into()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("flaky", &patch).expect("configure flaky");

        // 1. Start session normally on `openrouter:vendor/big`, then stop resident and clear cache.
        let start_opts = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            ..SendOptions::default()
        };
        let id = runs
            .acp_start(gate, "flaky", &dir.to_string_lossy(), "hello", &start_opts)
            .await
            .expect("initial start");
        until("first turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
        if let Some(stopping) = runs.acp_handle(&id).expect("handle").request_stop() {
            let _ = stopping.await;
        }
        until("resident gone", || runs.acp_handle(&id).is_none_or(|h| !h.alive())).await;
        runs.forget_acp_options("flaky");

        // 2. Arm a 1-shot probe failure and send a flag-less message carrying ONLY stored picks:
        //    probe fails, stored picks are skipped, and the message still delivers cleanly!
        std::fs::write(&fail_once, "1").expect("arm fail_once");
        let stored_only = SendOptions {
            picks: droppen_provider::Picks {
                model: Some("openrouter:vendor/big".into()),
                effort: Some("high".into()),
                permission: None,
            },
            ..SendOptions::default()
        };
        runs.acp_send(gate, &id, "stored-only follow-up", &stored_only)
            .await
            .expect("stored-only cold send must still succeed when probe fails");
        until("reopened turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;
        let live = runs.acp_handle(&id).expect("live handle");
        assert_eq!(
            option_for(&live.options(), category::MODEL).and_then(|o| o.current_value.as_deref()),
            Some("fake:small"),
            "skipped stored picks must leave session on agent default rather than applying unchecked picks"
        );
        if let Some(stopping) = live.request_stop() {
            let _ = stopping.await;
        }
        until("resident gone again", || runs.acp_handle(&id).is_none_or(|h| !h.alive())).await;
        runs.forget_acp_options("flaky");

        // 3. Arm a 1-shot probe failure and send an EXPLICIT pick: must still fail loudly.
        std::fs::write(&fail_once, "1").expect("arm fail_once");
        let explicit = SendOptions {
            model: Some("openrouter:vendor/big".into()),
            ..SendOptions::default()
        };
        let err = runs
            .acp_send(gate, &id, "explicit pick with failing probe", &explicit)
            .await
            .expect_err("explicit pick must still fail when probe fails");
        assert!(
            err.to_string().contains("probe failed intentionally") || err.to_string().contains("Flaky"),
            "unexpected probe failure error: {err}"
        );
    }

    /// Unified ACP idle exit, pinned-session exemption, seamless Turbo cold
    /// resume (no duplicate banner + UI parity while offline), offline manual
    /// Turbo-off, archive clearing Turbo, and #770 N7 user-visible notice when
    /// a stale stored pick is skipped.
    #[tokio::test]
    async fn acp_idle_exit_pinned_exemption_turbo_ui_parity_archive_and_n7_notice() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state);
        let gate = state.providers.gate();
        let dir = workdirs(home.path(), &["work"]).remove(0);
        let argv_log = dir.join("argv.log");

        // Spy PermissionPicks to observe `clear_permission` on archive.
        struct SpyPicks(std::sync::Mutex<Vec<(Source, String)>>);
        impl droppen_provider::PermissionPicks for SpyPicks {
            fn fell_back(&self, _source: Source, _id: &str, _permission: &str) {}
            fn clear_permission(&self, source: Source, id: &str) {
                self.0.lock().unwrap().push((source, id.to_string()));
            }
        }
        let spy = Arc::new(SpyPicks(std::sync::Mutex::new(Vec::new())));
        runs.host.attach_picks(spy.clone());

        let bin_dir = home.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let fake_agent = bin_dir.join("fake-agent");
        std::fs::write(&fake_agent, include_str!("../../droppen-server/tests/support/fake_acp_agent.py"))
            .expect("fake agent");
        let agy_bin = bin_dir.join("agy");
        let wrapper = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
            argv_log.display(),
            fake_agent.display(),
        );
        std::fs::write(&agy_bin, wrapper).expect("write fake agy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).expect("chmod fake");
            std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755)).expect("chmod agy");
        }
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(agy_bin.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some(String::new()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("agy", &patch).expect("configure agy");

        // 1. Short grace (200ms) + keepPinnedAlive = on.
        runs.set_idle_override(Some(Some(Duration::from_millis(200))));
        droppen_instance::db::at(state.paths.config_db())
            .write(|tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO kv (scope, key, value) VALUES (?1, ?2, ?3)",
                    (droppen_instance::db::scope::PREFS, "keepPinnedAlive", "on"),
                )?;
                Ok(())
            })
            .expect("set keepPinnedAlive");
        droppen_provider::idle_exit::notify_changed();

        let start_opts = SendOptions {
            permission: Some("turbo".into()),
            ..SendOptions::default()
        };
        let id = runs
            .acp_start(gate, "agy", &dir.to_string_lossy(), "start in turbo", &start_opts)
            .await
            .expect("start with turbo");
        droppen_sessions::pins::set(&state.paths, Source::Acp, &id, true).expect("pin");
        until("first turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;

        // Pinned session must remain alive past 3x grace.
        tokio::time::sleep(Duration::from_millis(650)).await;
        assert!(
            runs.acp_handle(&id).is_some_and(|h| h.alive()),
            "pinned ACP session must stay warm while keepPinnedAlive=on"
        );

        // Unpinning allows idle retirement to proceed cleanly.
        droppen_sessions::pins::set(&state.paths, Source::Acp, &id, false).expect("unpin");
        until("idle ACP retired", || runs.acp_handle(&id).is_none()).await;

        // 2. While idle-exited, transcript STILL shows `cli_choice.permission == Some("turbo")` (UI parity).
        let (_, transcript_file) = AcpTranscripts::of(&state.paths).locate(&id).await.expect("transcript");
        let offline_choice = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice");
        assert_eq!(
            offline_choice.permission.0.as_deref(),
            Some("turbo"),
            "idle exit must preserve Turbo in transcript for consistent offline UI"
        );

        // 3. Cold reopen with stored Turbo + stale model emits N7 notice and NO duplicate Turbo banner.
        let cold_opts = SendOptions {
            picks: droppen_provider::Picks {
                model: Some("removed-stale-model".into()),
                effort: None,
                permission: Some("turbo".into()),
            },
            ..SendOptions::default()
        };
        runs.acp_send(gate, &id, "cold resume with stale model", &cold_opts)
            .await
            .expect("cold reopen");
        until("second turn retired again", || runs.acp_handle(&id).is_none()).await;

        let spawns: Vec<String> = std::fs::read_to_string(&argv_log)
            .expect("argv log")
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(spawns.len(), 2, "initial + cold reopen: {spawns:?}");
        assert!(spawns[1].contains("--dangerously-skip-permissions"));

        let items = crate::sessions::parse_transcript(&transcript_file).await.expect("parse transcript");
        let turbo_on_banners = items
            .iter()
            .filter(|item| item.turbo.as_ref().is_some_and(|t| t.on))
            .count();
        assert_eq!(turbo_on_banners, 1, "seamless Turbo cold resume must not duplicate Turbo-on banner");
        assert!(
            items.iter().any(|item| item.role == droppen_sessions::util::Role::System
                && item.text.contains("removed-stale-model")),
            "N7: skipped stale stored model must surface as a visible System notice in transcript: {items:?}"
        );

        // 4. Offline manual switch out of Turbo updates transcript immediately.
        runs.record_offline_permission_change(&id, Some("default")).await;
        let after_off = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice after off");
        assert_eq!(after_off.permission.0.as_deref(), Some("default"));

        // 5. Turn Turbo back on, idle-exit, then archive -> clears Turbo in transcript & stored picks.
        let re_turbo = SendOptions {
            permission: Some("turbo".into()),
            ..SendOptions::default()
        };
        runs.acp_send(gate, &id, "back in turbo", &re_turbo).await.expect("re-turbo");
        until("third turn retired", || runs.acp_handle(&id).is_none()).await;
        // What the session was told of its extra MCP servers goes with it (r1 L6).
        assert_eq!(runs.mcp_notices(&id, &["example-memory".to_string()], &[]).len(), 1);
        runs.archive_acp(gate, &id).await.expect("archive");
        assert!(runs.mcp_noticed.lock().unwrap().keys().all(|(session, _)| session != &id), "forgotten on archive");
        assert_eq!(
            spy.0.lock().unwrap().as_slice(),
            &[(Source::Acp, id.clone())],
            "archiving ACP session must clear stored permission pick so unarchive never restores Turbo"
        );
        let (_, archived_file) = AcpTranscripts::of(&state.paths).locate_archived(&id).await.expect("archived");
        let archived_choice = crate::sessions::read_cli_choice(&archived_file).await.expect("archived choice");
        assert_ne!(
            archived_choice.permission.0.as_deref(),
            Some("turbo"),
            "archiving must clear Turbo in the transcript"
        );
    }

    /// Guardrail ④: stored `yolo`, custom agent-defined dangerous modes, and
    /// `turbo` are skipped with a user-visible notice when the agent no longer
    /// offers them on cold resume.
    #[test]
    fn apply_cold_picks_skips_removed_dangerous_modes_and_turbo_with_notices() {
        let plain_agent = AcpAgent {
            id: "custom".into(),
            name: "CustomAgent".into(),
            command: "/usr/bin/custom-acp".into(),
            args: vec![],
            env: vec![],
            last_check: None,
        };
        let offered_safe_only: Vec<ConfigOption> = vec![serde_json::from_value(serde_json::json!({
            "id": "mode",
            "name": "Mode",
            "category": "mode",
            "type": "select",
            "currentValue": "default",
            "options": [
                { "value": "default", "name": "Default" },
                { "value": "plan", "name": "Plan" }
            ]
        }))
        .expect("mode option")];

        // 1. Removed `yolo` mode -> skipped with visible notice.
        let mut msg = message("hi", &SendOptions::default());
        let picks = droppen_provider::Picks {
            model: None,
            effort: None,
            permission: Some("yolo".into()),
        };
        let out = apply_cold_picks(&plain_agent, &offered_safe_only, &[], None, true, &picks, false, &mut msg);
        assert_eq!(msg.permission, None, "removed yolo must be skipped");
        assert!(out.skipped_permission);
        assert_eq!(out.notices.len(), 1);
        assert!(out.notices[0].contains("yolo"), "notice must name skipped mode: {:?}", out.notices);

        // 2. Removed custom dangerous mode (`allow-all`) -> skipped with visible notice.
        let mut msg = message("hi", &SendOptions::default());
        let picks = droppen_provider::Picks {
            model: None,
            effort: None,
            permission: Some("allow-all".into()),
        };
        let out = apply_cold_picks(&plain_agent, &offered_safe_only, &[], None, true, &picks, false, &mut msg);
        assert_eq!(msg.permission, None, "removed custom dangerous mode must be skipped");
        assert!(out.skipped_permission);
        assert_eq!(out.notices.len(), 1);
        assert!(out.notices[0].contains("allow-all"), "notice must name skipped custom mode: {:?}", out.notices);

        // 3. Stored `turbo` on an agent without Turbo support -> skipped with visible notice.
        let mut msg = message("hi", &SendOptions::default());
        let picks = droppen_provider::Picks {
            model: None,
            effort: None,
            permission: Some("turbo".into()),
        };
        let out = apply_cold_picks(&plain_agent, &offered_safe_only, &[], None, true, &picks, false, &mut msg);
        assert_eq!(msg.permission, None, "unsupported turbo must be skipped");
        assert!(out.skipped_permission);
        assert_eq!(out.notices.len(), 1);
        assert!(out.notices[0].contains("Turbo"), "notice must mention Turbo: {:?}", out.notices);
    }

    /// Guardrails ② + ③ for non-Turbo dangerous modes (`yolo`): offline manual
    /// turn-off updates the transcript immediately without emitting a spurious
    /// Turbo-off banner, and archiving clears `yolo` from both transcript and
    /// stored picks.
    #[tokio::test]
    async fn offline_permission_change_and_archive_clear_non_turbo_yolo_mode() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state);
        let gate = state.providers.gate();
        let workdir = workdirs(home.path(), &["work"]).remove(0);

        struct SpyPicks(std::sync::Mutex<Vec<(Source, String)>>);
        impl droppen_provider::PermissionPicks for SpyPicks {
            fn fell_back(&self, _source: Source, _id: &str, _permission: &str) {}
            fn clear_permission(&self, source: Source, id: &str) {
                self.0.lock().unwrap().push((source, id.to_string()));
            }
        }
        let spy = Arc::new(SpyPicks(std::sync::Mutex::new(Vec::new())));
        runs.host.attach_picks(spy.clone());
        runs.set_idle_override(Some(Some(Duration::from_millis(200))));

        let bin_dir = home.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let fake_agent = bin_dir.join("fake-agent");
        std::fs::write(&fake_agent, include_str!("../../droppen-server/tests/support/fake_acp_agent.py"))
            .expect("fake agent");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).expect("chmod fake");
        }
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(fake_agent.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some("FAKE_AGENT_EXTRA_MODES=yolo".into()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("agy", &patch).expect("configure agy");

        let start_opts = SendOptions {
            permission: Some("yolo".into()),
            ..SendOptions::default()
        };
        let id = runs
            .acp_start(gate, "agy", workdir.to_str().unwrap(), "hi in yolo", &start_opts)
            .await
            .expect("start yolo");
        until("yolo turn retired idle", || runs.acp_handle(&id).is_none()).await;

        let (_, transcript_file) = AcpTranscripts::of(&state.paths).locate(&id).await.expect("transcript");
        let offline = crate::sessions::read_cli_choice(&transcript_file).await.expect("choice");
        assert_eq!(offline.permission.0.as_deref(), Some("yolo"), "offline UI shows yolo");

        // Manual switch out of `yolo` while offline updates transcript immediately with no Turbo banner.
        runs.record_offline_permission_change(&id, Some("default")).await;
        let after_off = crate::sessions::read_cli_choice(&transcript_file).await.expect("after off");
        assert_eq!(after_off.permission.0.as_deref(), Some("default"));
        let items = crate::sessions::parse_transcript(&transcript_file).await.expect("items");
        assert!(
            items.iter().all(|i| i.turbo.is_none()),
            "leaving non-Turbo yolo must not emit a Turbo banner: {items:?}"
        );

        // Switch back into `yolo`, idle-exit, then archive -> clears both transcript and stored pick.
        runs.acp_send(gate, &id, "back in yolo", &start_opts).await.expect("back in yolo");
        until("yolo second turn retired idle", || runs.acp_handle(&id).is_none()).await;
        runs.archive_acp(gate, &id).await.expect("archive");
        assert_eq!(spy.0.lock().unwrap().as_slice(), &[(Source::Acp, id.clone())]);
        let (_, archived_file) = AcpTranscripts::of(&state.paths).locate_archived(&id).await.expect("archived");
        let archived_choice = crate::sessions::read_cli_choice(&archived_file).await.expect("archived choice");
        assert_eq!(archived_choice.permission.0, None, "archiving must clear yolo in transcript");
    }

    /// M1 (ACP): two concurrent sends racing with an idle-exiting ACP driver
    /// (slow `session/close` widens the exit window) MUST BOTH succeed and
    /// deliver their prompts cleanly without returning "exited before it took the message".
    #[tokio::test]
    async fn acp_concurrent_sends_during_idle_exit_window_both_succeed() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state).clone();
        let gate = state.providers.gate();
        let workdir = workdirs(home.path(), &["work"]).remove(0);

        let bin_dir = home.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let fake_agent = bin_dir.join("fake-agent");
        std::fs::write(&fake_agent, include_str!("../../droppen-server/tests/support/fake_acp_agent.py"))
            .expect("fake agent");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).expect("chmod fake");
        }
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(fake_agent.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some(String::new()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("agy", &patch).expect("configure agy");

        // Trigger retirement directly at the exit-window boundary and fire two
        // concurrent `acp_send` calls simultaneously so they race against the
        // closing handle and each other's cold-resume replacement handle.
        runs.set_idle_override(Some(Some(Duration::from_millis(80))));
        let id = runs
            .acp_start(gate, "agy", workdir.to_str().unwrap(), "initial", &SendOptions::default())
            .await
            .expect("start acp");
        until("initial turn idle", || runs.acp_handle(&id).is_some_and(|h| !h.busy())).await;

        let calls_file = workdir.join("agent-calls.jsonl");
        let old_handle = runs.acp_handle(&id).expect("live handle");
        // Disable idle exit for the cold-resumed replacement, then retire the old
        // handle right as both concurrent sends enter `acp_send`.
        runs.set_idle_override(Some(None));
        old_handle.retire();

        let s1 = {
            let (runs, providers, id) = (runs.clone(), state.providers.clone(), id.clone());
            tokio::spawn(async move {
                runs.acp_send(providers.gate(), &id, "concurrent-acp-1", &SendOptions::default()).await
            })
        };
        let s2 = {
            let (runs, providers, id) = (runs.clone(), state.providers.clone(), id.clone());
            tokio::spawn(async move {
                runs.acp_send(providers.gate(), &id, "concurrent-acp-2", &SendOptions::default()).await
            })
        };
        s1.await.expect("join s1").expect("M1: concurrent ACP send 1 must succeed");
        s2.await.expect("join s2").expect("M1: concurrent ACP send 2 must succeed");

        until("both concurrent prompts delivered", || {
            let log = std::fs::read_to_string(&calls_file).unwrap_or_default();
            log.contains("concurrent-acp-1") && log.contains("concurrent-acp-2")
        })
        .await;
        if let Some(handle) = runs.acp_handle(&id) {
            handle.retire();
        }
    }

    /// M7 + L4 (ACP idle-exit guards):
    /// 1. Running client terminal blocks idle exit;
    /// 2. Live non-MCP child blocks idle exit until it exits;
    /// 3. Pending post-turn permission prompt (`perm_rx` / `pending_permissions`) blocks idle exit;
    /// 4. Queued message blocks idle exit and drains before retirement.
    #[tokio::test]
    async fn acp_idle_exit_guards_terminal_child_pending_permission_and_queue() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state).clone();
        let gate = state.providers.gate();
        let [w_term, w_child, w_perm, w_queue]: [PathBuf; 4] = workdirs(home.path(), &["term", "child", "perm", "queue"])
            .try_into()
            .unwrap();

        let bin_dir = home.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let fake_agent = bin_dir.join("fake-agent");
        std::fs::write(&fake_agent, include_str!("../../droppen-server/tests/support/fake_acp_agent.py"))
            .expect("fake agent");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).expect("chmod fake");
        }
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(fake_agent.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some(String::new()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("agy", &patch).expect("configure agy");
        runs.set_idle_override(Some(Some(Duration::from_millis(180))));

        // 1. Running client terminal blocks idle exit.
        let term_id = runs
            .acp_start(gate, "agy", w_term.to_str().unwrap(), "leave terminal running", &SendOptions::default())
            .await
            .expect("start term");
        until("term turn idle", || runs.acp_handle(&term_id).is_some_and(|h| !h.busy())).await;
        tokio::time::sleep(Duration::from_millis(550)).await;
        assert!(
            runs.acp_handle(&term_id).is_some_and(|h| h.alive()),
            "M7: running ACP client terminal must block idle exit"
        );
        if let Some(h) = runs.acp_handle(&term_id) {
            h.retire();
        }

        // 2. Non-MCP child blocks idle exit until killed, then retires cleanly.
        let child_id = runs
            .acp_start(gate, "agy", w_child.to_str().unwrap(), "spawn background child", &SendOptions::default())
            .await
            .expect("start child");
        until("child pid written", || w_child.join("acp-child-pid.txt").exists()).await;
        let child_pid: u32 = std::fs::read_to_string(w_child.join("acp-child-pid.txt"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(550)).await;
        assert!(
            runs.acp_handle(&child_id).is_some_and(|h| h.alive()),
            "M7: live non-MCP child must block ACP idle exit"
        );
        unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGKILL) };
        until("child session retires once child exits", || runs.acp_handle(&child_id).is_none()).await;

        // 3. L4: Pending post-turn permission prompt blocks idle exit while idle.
        let perm_id = runs
            .acp_start(gate, "agy", w_perm.to_str().unwrap(), "post-turn permission", &SendOptions::default())
            .await
            .expect("start perm");
        until("post-turn permission pending", || {
            !runs.host.permissions().pending_for(&perm_id).is_empty()
        })
        .await;
        tokio::time::sleep(Duration::from_millis(550)).await;
        assert!(
            runs.acp_handle(&perm_id).is_some_and(|h| h.alive()),
            "L4: pending ACP permission prompt must block idle exit"
        );
        if let Some(h) = runs.acp_handle(&perm_id) {
            h.retire();
        }

        // 4. N7: Queued message blocks idle exit and drains on the SAME warm
        // process PID ("terse" holds turn 1 open for 500ms > 180ms grace).
        let queue_id = runs
            .acp_start(gate, "agy", w_queue.to_str().unwrap(), "terse", &SendOptions::default())
            .await
            .expect("start queue");
        runs.acp_send(gate, &queue_id, "queued-acp-follow-up", &SendOptions::default())
            .await
            .expect("queue follow-up");
        until("queued ACP follow-up ran and retired", || {
            runs.acp_handle(&queue_id).is_none()
        })
        .await;
        let qlog = std::fs::read_to_string(w_queue.join("agent-calls.jsonl")).unwrap_or_default();
        let prompt_pids: Vec<(String, u64)> = qlog
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|entry| entry["method"] == "session/prompt")
            .filter_map(|entry| {
                let text = entry["params"]["prompt"][0]["text"].as_str()?.to_string();
                let pid = entry["pid"].as_u64()?;
                Some((text, pid))
            })
            .collect();
        assert_eq!(prompt_pids.len(), 2, "expected 2 prompts in {qlog}");
        assert_eq!(prompt_pids[0].0, "terse");
        assert_eq!(prompt_pids[1].0, "queued-acp-follow-up");
        assert_eq!(
            prompt_pids[0].1, prompt_pids[1].1,
            "N7: queued follow-up MUST run on the same warm process PID (not cold restart): {prompt_pids:?}"
        );
    }

    /// N1 + N3 (ACP):
    /// - N1: `Alerts::retired` is called WITHOUT holding `acp_servers` lock while
    ///   `handle.visible()` remains `true` (re-entrant `runs.acp_handle(id)`
    ///   inside `retired()` would deadlock if `acp_servers` were held);
    /// - N3: The startup child-block ceiling retires an agent blocked ONLY by a
    ///   pre-first-turn startup child (and records a visible notice in both the
    ///   transcript and `RunHost::session_notices`), while a child spawned
    ///   DURING a turn is NEVER ended by the ceiling.
    #[tokio::test]
    async fn acp_n1_lock_free_retired_alert_and_n3_startup_only_child_ceiling() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ReentrantRetiredAlerts {
            runs: Arc<AcpRuns>,
            retired_calls: AtomicUsize,
        }
        impl droppen_provider::Alerts for ReentrantRetiredAlerts {
            fn turn(
                &self,
                _: Arc<Paths>,
                _: Source,
                _: String,
                _: droppen_sessions::InjectionRunState,
                _: Option<String>,
                _: bool,
                _: droppen_sessions::DriverStates,
            ) {
            }
            fn question(&self, _: Arc<Paths>, _: Source, _: String, _: String) {}
            fn rotation(
                &self,
                _: Arc<Paths>,
                _: Source,
                _: String,
                _: droppen_sessions::account::RotationOutcome,
                _: droppen_sessions::account::RotationTrigger,
                _: String,
            ) {
            }
            fn retired(&self, source: Source, id: &str) {
                assert_eq!(source, Source::Acp);
                // Re-acquiring `acp_servers` here would instantly deadlock if
                // `leave_if_idle` held the lock across `alerts.retired` (N1).
                let handle = self
                    .runs
                    .acp_handle(id)
                    .expect("N1 + L5: retiring handle must remain visible during Alerts::retired");
                assert!(handle.visible(), "N1 + L5: handle.visible() must stay true during Alerts::retired");
                self.retired_calls.fetch_add(1, Ordering::SeqCst);
            }
        }

        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state).clone();
        let gate = state.providers.gate();
        let alerts = Arc::new(ReentrantRetiredAlerts {
            runs: runs.clone(),
            retired_calls: AtomicUsize::new(0),
        });
        runs.host.attach_alerts(alerts.clone());

        let [w_turn_child, w_startup_child]: [PathBuf; 2] =
            workdirs(home.path(), &["n3-turn-child", "n3-startup-child"]).try_into().unwrap();
        let bin_dir = home.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let fake_agent = bin_dir.join("fake-agent");
        std::fs::write(&fake_agent, include_str!("../../droppen-server/tests/support/fake_acp_agent.py"))
            .expect("fake agent");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).expect("chmod fake");
        }

        runs.set_idle_override(Some(Some(Duration::from_millis(120))));
        runs.set_child_block_cap_override(Some(Some(Duration::from_millis(350))));

        // 1. Turn-spawned background child MUST NEVER be retired by the 350ms ceiling.
        let plain_patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(fake_agent.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some(String::new()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("agy", &plain_patch).expect("configure agy");
        let turn_id = runs
            .acp_start(gate, "agy", w_turn_child.to_str().unwrap(), "spawn background child", &SendOptions::default())
            .await
            .expect("start turn-child");
        until("turn child pid written", || w_turn_child.join("acp-child-pid.txt").exists()).await;
        let turn_child_pid: u32 = std::fs::read_to_string(w_turn_child.join("acp-child-pid.txt"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Wait well past both the 120ms idle grace AND the 350ms ceiling.
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(
            runs.acp_handle(&turn_id).is_some_and(|h| h.alive()),
            "N3: turn-spawned background child must NEVER be killed by the startup child-block ceiling"
        );
        assert!(
            runs.host.session_notices(Source::Acp, &turn_id).is_empty(),
            "N3: turn-spawned child must not emit a ceiling notice"
        );
        unsafe { libc::kill(turn_child_pid as libc::pid_t, libc::SIGKILL) };
        until("turn-child session retires once child exits", || runs.acp_handle(&turn_id).is_none()).await;
        assert_eq!(alerts.retired_calls.load(Ordering::SeqCst), 1, "N1: Alerts::retired must fire once");

        // 2. Startup-era child (already alive before turn 1) DOES trigger the
        //    350ms ceiling, retires cleanly, and records a visible notice.
        let startup_patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(fake_agent.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some("FAKE_AGENT_SPAWN_STARTUP_CHILD=1".into()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("agy", &startup_patch).expect("configure startup child");
        let startup_id = runs
            .acp_start(gate, "agy", w_startup_child.to_str().unwrap(), "hello", &SendOptions::default())
            .await
            .expect("start startup-child");
        until("startup child pid written", || w_startup_child.join("acp-startup-child-pid.txt").exists()).await;
        until("startup-child session retires after ceiling", || runs.acp_handle(&startup_id).is_none()).await;
        assert_eq!(alerts.retired_calls.load(Ordering::SeqCst), 2, "N1: Alerts::retired must fire for ceiling exit");
        let notices = runs.host.session_notices(Source::Acp, &startup_id);
        assert!(
            notices.iter().any(|n| n.contains("Stopped idle agent after waiting")),
            "N3: startup child ceiling must record a visible host notice: {notices:?}"
        );
        let (_, tfile) = AcpTranscripts::of(&state.paths).locate(&startup_id).await.expect("transcript");
        let items = crate::sessions::parse_transcript(&tfile).await.expect("items");
        assert!(
            items.iter().any(|i| i.role == droppen_sessions::util::Role::System && i.text.contains("Stopped idle agent after waiting")),
            "N3: startup child ceiling must also append a visible transcript notice: {items:?}"
        );
    }

    /// L1 + M5 (ACP):
    /// - L1: cold reopen when transcript had Turbo ON, but the agent no longer
    ///   supports Turbo, writes `Record::Turbo { on: false }` + clears permission
    ///   in the transcript and emits a visible notice so UI does not stay stuck
    ///   showing Turbo ON;
    /// - M5: archiving an ACP session with a SAFE permission (`accept-edits`)
    ///   preserves it in the transcript (only dangerous modes are cleared).
    #[tokio::test]
    async fn acp_l1_turbo_removed_clears_transcript_and_m5_archive_preserves_safe_permission() {
        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state).clone();
        let gate = state.providers.gate();
        let [w_turbo, w_safe]: [PathBuf; 2] = workdirs(home.path(), &["l1-turbo", "m5-safe"]).try_into().unwrap();

        let bin_dir = home.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let fake_agent = bin_dir.join("fake-agent");
        std::fs::write(&fake_agent, include_str!("../../droppen-server/tests/support/fake_acp_agent.py"))
            .expect("fake agent");
        let agy_bin = bin_dir.join("agy");
        let plain_bin = bin_dir.join("plain-agent");
        for bin in [&agy_bin, &plain_bin] {
            std::fs::write(bin, format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", fake_agent.display())).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for bin in [&fake_agent, &agy_bin, &plain_bin] {
                std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let agy_patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(agy_bin.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some(String::new()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("agy", &agy_patch).expect("configure agy");
        runs.set_idle_override(Some(Some(Duration::from_millis(180))));

        // L1: Start with Turbo ON on `agy`, let it idle-exit, then reconfigure `agy` to point at `plain-agent`
        // (which has no Turbo skip flag) and cold-reopen with stored Turbo pick.
        let turbo_id = runs
            .acp_start(
                gate,
                "agy",
                w_turbo.to_str().unwrap(),
                "start turbo",
                &SendOptions {
                    permission: Some("turbo".into()),
                    ..SendOptions::default()
                },
            )
            .await
            .expect("start turbo");
        until("turbo retired", || runs.acp_handle(&turbo_id).is_none()).await;

        let plain_patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(plain_bin.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some(String::new()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("agy", &plain_patch).expect("reconfigure to plain");

        let cold_opts = SendOptions {
            picks: droppen_provider::Picks {
                model: None,
                effort: None,
                permission: Some("turbo".into()),
            },
            ..SendOptions::default()
        };
        runs.acp_send(gate, &turbo_id, "reopen after turbo removed", &cold_opts)
            .await
            .expect("cold reopen without turbo");
        until("reopened retired", || runs.acp_handle(&turbo_id).is_none()).await;

        let (_, tfile) = AcpTranscripts::of(&state.paths).locate(&turbo_id).await.expect("transcript");
        let choice = crate::sessions::read_cli_choice(&tfile).await.expect("choice");
        assert_ne!(
            choice.permission.0.as_deref(),
            Some("turbo"),
            "L1: cold reopen without Turbo must clear Turbo in transcript"
        );
        let items = crate::sessions::parse_transcript(&tfile).await.expect("items");
        assert!(
            items.iter().any(|i| i.turbo.as_ref().is_some_and(|t| !t.on)),
            "L1: transcript must record Turbo-off banner when agent no longer supports Turbo: {items:?}"
        );
        assert!(
            items.iter().any(|i| i.role == droppen_sessions::util::Role::System && i.text.contains("Turbo")),
            "L1: visible system notice must explain Turbo was skipped: {items:?}"
        );

        // M5: Start with SAFE permission `accept-edits`, idle-exit, archive -> transcript preserves `accept-edits`!
        let safe_id = runs
            .acp_start(
                gate,
                "agy",
                w_safe.to_str().unwrap(),
                "start safe",
                &SendOptions {
                    permission: Some("accept-edits".into()),
                    ..SendOptions::default()
                },
            )
            .await
            .expect("start safe");
        until("safe retired", || runs.acp_handle(&safe_id).is_none()).await;
        runs.archive_acp(gate, &safe_id).await.expect("archive safe");
        let (_, archived_safe) = AcpTranscripts::of(&state.paths).locate_archived(&safe_id).await.expect("archived safe");
        let safe_choice = crate::sessions::read_cli_choice(&archived_safe).await.expect("safe choice");
        assert_eq!(
            safe_choice.permission.0.as_deref(),
            Some("accept-edits"),
            "M5: archiving must preserve safe permission in ACP transcript"
        );
    }

    /// R3-B (ACP): when `leave_if_idle` has closed `rx` and set `leaving = true`
    /// in Step 1 and is executing `Alerts::retired` in Step 2 (so the old handle
    /// is still present in `acp_servers` with `cur.shares(&handle.shared())`),
    /// both the retry guard for an already-selected handle AND a concurrent
    /// `acp_send` must treat the handle as leaving and retry cleanly into a cold
    /// reopen instead of failing with "exited before it took the message".
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn acp_r3b_send_retries_during_leave_if_idle_window() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct SlowRetiredAlerts {
            entered: Arc<tokio::sync::Notify>,
            release: Arc<AtomicBool>,
        }
        impl droppen_provider::Alerts for SlowRetiredAlerts {
            fn turn(
                &self,
                _: Arc<Paths>,
                _: Source,
                _: String,
                _: droppen_sessions::InjectionRunState,
                _: Option<String>,
                _: bool,
                _: droppen_sessions::DriverStates,
            ) {
            }
            fn question(&self, _: Arc<Paths>, _: Source, _: String, _: String) {}
            fn rotation(
                &self,
                _: Arc<Paths>,
                _: Source,
                _: String,
                _: droppen_sessions::account::RotationOutcome,
                _: droppen_sessions::account::RotationTrigger,
                _: String,
            ) {
            }
            fn retired(&self, _source: Source, _id: &str) {
                self.entered.notify_waiters();
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while !self.release.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }

        let home = tempfile::tempdir().expect("tempdir");
        let state = acp_alone(home.path());
        let runs = acp_of(&state).clone();
        let gate = state.providers.gate();
        let [work]: [PathBuf; 1] = workdirs(home.path(), &["r3b-window"]).try_into().unwrap();
        let bin_dir = home.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let fake_agent = bin_dir.join("fake-agent");
        std::fs::write(&fake_agent, include_str!("../../droppen-server/tests/support/fake_acp_agent.py"))
            .expect("fake agent");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let patch = crate::agents::AcpAgentUpdate {
            name: None.into(),
            command: Some(fake_agent.to_string_lossy().into_owned()).into(),
            args: Some(vec!["--acp".into(), "--stdio".into()]).into(),
            env: Some(String::new()).into(),
        };
        AcpAgentRegistry::of(&state.paths).update("agy", &patch).expect("configure agy");

        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(AtomicBool::new(false));
        runs.host.attach_alerts(Arc::new(SlowRetiredAlerts {
            entered: entered.clone(),
            release: release.clone(),
        }));
        runs.set_idle_override(Some(Some(Duration::from_millis(120))));

        let id = runs
            .acp_start(gate, "agy", work.to_str().unwrap(), "initial", &SendOptions::default())
            .await
            .expect("start");
        let old_handle = runs.acp_handle(&id).expect("initial handle");

        // Park the driver right inside `leave_if_idle` Step 2 (`leaving == true`,
        // `rx` closed, old handle still in `acp_servers`).
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("entered leave_if_idle Step 2");
        let cur = runs.acp_handle(&id).expect("handle still present in Step 2");
        assert!(cur.shares(&old_handle.shared()), "same handle still in map during Step 2");
        assert!(cur.leaving() && !cur.alive(), "handle must report leaving()=true, alive()=false");
        // Verify the exact retry predicate allows retry during Step 2.
        assert!(
            !runs
                .acp_handle(&id)
                .is_some_and(|h| h.shares(&old_handle.shared()) && !h.leaving() && !h.retiring()),
            "R3-B: retry predicate must allow retry when handle is in leave_if_idle Step 2"
        );

        let send_task = {
            let runs = runs.clone();
            let providers = state.providers.clone();
            let id = id.clone();
            tokio::spawn(async move {
                runs.acp_send(providers.gate(), &id, "r3b-after-leaving", &SendOptions::default())
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        runs.set_idle_override(Some(None));
        release.store(true, Ordering::Release);

        send_task
            .await
            .expect("join send")
            .expect("R3-B: concurrent send during leave_if_idle window must succeed");
        until("second turn delivered", || {
            runs.acp_handle(&id).is_some_and(|h| h.alive() && !h.busy())
        })
        .await;
        let (_, tfile) = AcpTranscripts::of(&state.paths).locate(&id).await.expect("transcript");
        let items = crate::sessions::parse_transcript(&tfile).await.expect("items");
        assert!(
            items.iter().any(|i| i.text.contains("r3b-after-leaving")),
            "R3-B: message sent during leaving window must be delivered: {items:?}"
        );
        runs.set_idle_override(Some(Some(Duration::from_millis(80))));
        until("final retired", || runs.acp_handle(&id).is_none()).await;
    }
}
