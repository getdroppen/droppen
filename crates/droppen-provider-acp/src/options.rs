//! ACP driver state snapshots, offered-option probing and caching, agent
//! reconfiguration and removal, and executable health checks.

use std::sync::Arc;
use std::time::Duration;

use droppen_acp::acp_base_env;
use droppen_acp::option_cache::Offered;
use droppen_provider::{DriverStatesBuilder, InjectError, SpawnGate};
#[cfg(test)]
use droppen_sessions::Source;

use crate::agents::{AcpAgent, AcpAgentRegistry, AcpCheck, AcpCheckState};
use crate::driver::{Handle, Message};
use crate::models;
use crate::picks::{check_pick_values, has_cold_picks};
use crate::protocol::{category, option_for, ConfigOption, InitializeResponse, SessionModes};
use crate::spawn;
use crate::{scratch, AcpRuns, ScratchDir, CHECK_TIMEOUT, RUNNING_ON_WAIT, START_TIMEOUT};

impl AcpRuns {
    /// ACP's part of the session list's snapshot ([`droppen_provider::ProviderRuns::add_to`]): the agent processes
    /// the list is to show, and the state of every one's run.
    pub(crate) fn acp_driver_states(&self, states: &mut DriverStatesBuilder) {
        // Already keyed `key_of`, so the keys go in as they are.
        let acp: Vec<(String, Handle)> = self
            .acp_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(key, h)| (key.clone(), h.clone()))
            .collect();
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
            .probe_options(scratch.path(), START_TIMEOUT, Duration::from_secs(10), &agent.name, |s| {
                self.redact_acp(agent, s)
            })
            .await
    }

    /// What the agent `agent` offers, as a fresh session reports it.
    pub(crate) fn remember_acp_options(&self, agent: &str, options: &[ConfigOption], available_models: &[String], modes: Option<&SessionModes>) {
        self.acp_options.remember(agent, options, available_models, modes);
    }

    /// Forget what the agent `agent` offers: its settings changed, so the next
    /// start may run a different configuration.
    pub(crate) fn forget_acp_options(&self, agent: &str) {
        self.acp_options.forget(agent);
    }

    /// What the agent `agent` last offered: its options, its models' own
    /// ladders and its legacy modes; `None` when that is not known.
    pub(super) fn offered(&self, agent: &str) -> Option<Offered> {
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
    pub(super) async fn learn_offer(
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
    /// ([`crate::picks::check_choice`], [`crate::picks::check_switched_effort`]), saying what it does as
    /// the model list shows it ([`AcpRuns::acp_id_shown`]): with anything that
    /// looks like a credential taken out, but not the agent's own variables'
    /// values, which often name its model.
    ///
    /// `known` says what it offers was asked: then offering nothing is no
    /// longer "not known yet", which [`crate::picks::check_choice`] lets through, and every
    /// pick is refused.
    pub(super) fn check_picks(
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
            Some(model) => {
                models::Ladders::new(&offered.options, &offered.available_models, |value| self.acp_id_shown(value))
                    .of(model)
                    .default
            }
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
    /// set them ([`crate::driver::Driver::configure`]): its options as its turn started, or
    /// as the message failed. Waited for at most [`RUNNING_ON_WAIT`]; `None`
    /// when they were not set by then, or no process runs it — or another
    /// does by then. Only a process that has started a turn of its own set
    /// them: a handle that carries a turn's end may carry the last process's
    /// ([`Handle::new`]), with options nothing set yet.
    pub(super) async fn acp_running_on(&self, id: &str) -> Option<droppen_provider::models::StartedOn> {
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
                return Some(droppen_provider::models::StartedOn::reported(
                    current(category::MODEL),
                    current(category::THOUGHT_LEVEL),
                ));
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
    pub(super) fn acp_agent_busy(&self, agent: &str) -> bool {
        self.acp_servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|handle| handle.runs_on(agent) && handle.busy())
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
    pub(super) async fn check_acp_agent_within(&self, agent: &AcpAgent, patience: Duration) -> AcpCheck {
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
}
