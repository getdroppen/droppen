//! An ACP agent's model list: the values of the `model` option it publishes.

use std::sync::Arc;

use futures_util::future::BoxFuture;

use droppen_acp::options::{build_model_list, current_mode, empty_model_list};
#[cfg(test)]
use droppen_acp::options::{build_models, build_permissions};
pub use droppen_acp::options::ACP_MODEL_PATTERN;
pub(crate) use droppen_acp::options::Ladders;
#[cfg(test)]
use droppen_http::openapi_ext::Optional;
#[cfg(test)]
use droppen_provider::models::PermissionModeInfo;
use droppen_provider::models::{ModelList, ModelRule, Models, ModelsQuery, StartedOn};
use crate::AcpRuns;
use droppen_instance::paths::Paths;

/// The ACP agents' models, for [`Models`]: each agent's own list, asked of the
/// agent ([`AcpRuns::acp_options`]).
pub(crate) struct AcpModels {
    /// The instance's paths, which hold the agents' configurations.
    paths: Arc<Paths>,
    /// The live runs, which ask an ACP agent for its options.
    runs: Arc<AcpRuns>,
}

impl AcpModels {
    /// The models of the agents configured under `paths`, asked through
    /// `runs`.
    pub(crate) fn new(paths: Arc<Paths>, runs: Arc<AcpRuns>) -> Self {
        Self { paths, runs }
    }

    /// An ACP agent's list: the values of its `model` option, each with the
    /// ladder of its `thought_level` option, and its permission modes, as the
    /// agent itself publishes them ([`AcpRuns::acp_options`]).
    ///
    /// The agent's list is the whole list: there is no static guess to fall back
    /// on, so an agent that cannot be asked — or is not configured — yields no
    /// models, which hides the pickers, and a `fallback` source, which says why.
    ///
    /// With the models, how many were left out: see [`ModelList::hidden`].
    async fn agent_models(&self, agent: &str) -> ModelList {
        let Some(agent) = crate::agents::AcpAgentRegistry::of(&self.paths).get(agent) else {
            return empty_model_list();
        };
        let options = match self.runs.acp_options(&agent).await {
            Ok(options) => options,
            Err(error) => {
                tracing::info!(agent = %agent.id, %error, "cannot read the agent's models");
                return empty_model_list();
            }
        };
        // The agent's words, shown to whoever can start a session: a label is
        // redacted as its errors are, and no longer than a name. An id goes back
        // to the agent as it is when picked, so one that looks like a credential,
        // or is too long to show whole, is left out rather than shown altered
        // ([`AcpRuns::acp_id_shown`]).
        let runs = &self.runs;
        let shown = |text: &str| droppen_base::text::clip(&runs.redact_acp(&agent, text), crate::agents::MAX_AGENT_WORD);
        let usable = |id: &str| runs.acp_id_shown(id);
        build_model_list(&options, false, shown, usable)
    }
}

impl Models for AcpModels {
    // The agent id is checked before it is used: it is the key the agent's
    // configuration is looked up by, and later a path segment (the agent's
    // transcript directory, `sessions::store(paths).agent_dir`).
    fn list<'a>(&'a self, query: &'a ModelsQuery) -> BoxFuture<'a, Result<ModelList, String>> {
        Box::pin(async move {
            // Every agent has its own list: one served for another is a picker
            // offering models the session cannot run.
            let agent = query
                .acp_agent
                .as_deref()
                .filter(|id| crate::sessions::valid_agent_id(id))
                .ok_or_else(|| "acpAgent names the ACP agent to list models for".to_string())?;
            Ok(self.agent_models(agent).await)
        })
    }

    // What the session reports once its first message set its model and
    // effort, a rung the agent moved to itself included; else the picks, and
    // the agent's own defaults where nothing was picked
    // ([`AcpRuns::acp_started_on`]).
    fn started_on<'a>(
        &'a self,
        query: &'a ModelsQuery,
        id: &'a str,
        model: Option<&'a str>,
        effort: Option<&'a str>,
    ) -> BoxFuture<'a, StartedOn> {
        Box::pin(async move {
            let agent = query
                .acp_agent
                .as_deref()
                .filter(|id| crate::sessions::valid_agent_id(id))
                .and_then(|id| crate::agents::AcpAgentRegistry::of(&self.paths).get(id));
            match agent {
                Some(agent) => self.runs.acp_started_on(&agent, id, model, effort).await,
                None => StartedOn::picked(model, effort),
            }
        })
    }

    // A person can change the agent's own settings at any time, so what it
    // said before is forgotten first.
    fn starting_permission<'a>(&'a self, query: &'a ModelsQuery) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let agent = crate::agents::AcpAgentRegistry::of(&self.paths).get(query.acp_agent.as_deref()?)?;
            self.runs.forget_acp_options(&agent.id);
            let offered = self.runs.acp_options(&agent).await.ok()?;
            current_mode(&offered.options, offered.modes.as_ref())
        })
    }

    fn model_rule(&self) -> ModelRule {
        ModelRule::new(ACP_MODEL_PATTERN, 200)
    }
}

#[cfg(test)]
mod tests;

