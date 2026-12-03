//! An ACP agent's model list: the values of the `model` option it publishes.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures_util::future::BoxFuture;

use droppen_provider::models::{ModelInfo, ModelList, ModelListSource, ModelRule, Models, ModelsQuery, PermissionModeInfo, StartedOn};
use crate::AcpRuns;
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_instance::paths::Paths;

/// A model id as an ACP agent spells it: `provider:model`, where the model
/// half is often a path (`openrouter:vendor/name`). Still nothing that could
/// read as a flag or hold a space; the agent checks it against its own list.
pub const ACP_MODEL_PATTERN: &str = r"^[A-Za-z0-9][[:word:].:/@+-]*$";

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
        let fallback = || ModelList {
            models: Vec::new(),
            source: ModelListSource::Fallback,
            hidden: None.into(),
            permissions: None.into(),
            default_permission: None.into(),
        };
        let Some(agent) = crate::agents::AcpAgentRegistry::of(&self.paths).get(agent) else {
            return fallback();
        };
        let options = match self.runs.acp_options(&agent).await {
            Ok(options) => options,
            Err(error) => {
                tracing::info!(agent = %agent.id, %error, "cannot read the agent's models");
                return fallback();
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
        let (models, hidden) = build_models(&options.options, &options.available_models, shown, usable);
        let (permissions, default_permission) = build_permissions(&options.options, options.modes.as_ref(), crate::turbo::skip(&agent).is_some(), shown, usable);
        ModelList {
            models,
            source: ModelListSource::Cache,
            hidden: (hidden > 0).then_some(hidden).into(),
            permissions: (!permissions.is_empty()).then_some(permissions).into(),
            default_permission: default_permission.into(),
        }
    }
}

/// Turn an agent's fresh session options (and optional `models.availableModels`
/// ids) into the composer's [`ModelInfo`] list and hidden count.
///
/// When an agent publishes both a session-level `thought_level` option and
/// `models.availableModels` containing `{modelId}-{effort}` variants (as
/// Antigravity does), each model gets its own exact effort ladder instead of
/// inheriting the default model's ladder: e.g. `claude-opus-5-5` keeps
/// `low..high` without `xhigh`, and `gpt-oss-120b-medium` gets `[]`.
///
/// When an agent publishes no `thought_level` option at all, and no ladder per
/// model, every model gets `Some(vec![])` (`[]`) rather than `None`, so the
/// composer knows the model has no effort ladder and hides the picker instead
/// of inventing a fallback.
fn build_models(
    options: &[crate::protocol::ConfigOption],
    available_models: &[String],
    shown: impl Fn(&str) -> String,
    usable: impl Fn(&str) -> bool,
) -> (Vec<ModelInfo>, u32) {
    use crate::protocol::{category, option_for};

    let ladders = Ladders::new(options, available_models, &usable);
    let offered = option_for(options, category::MODEL).map(|model| model.values()).unwrap_or_default();
    let models: Vec<ModelInfo> = offered
        .iter()
        .filter(|value| usable(&value.value))
        .map(|value| {
            let ladder = ladders.of(&value.value);
            ModelInfo {
                id: value.value.clone(),
                label: Nullable((!value.name.is_empty() && value.name != value.value).then(|| shown(&value.name))),
                efforts: Nullable(Some(ladder.efforts)),
                default_effort: Nullable(ladder.default),
            }
        })
        .collect();
    let hidden = u32::try_from(offered.len() - models.len()).unwrap_or(u32::MAX);
    (models, hidden)
}

/// Each model's effort ladder, as an agent's session options say it: its own
/// where `models.availableModels` lists `{modelId}-{effort}` variants (as
/// Antigravity does), else the rungs of the session's `thought_level` option.
pub(crate) struct Ladders {
    /// The `thought_level` option's rungs, for the model the session runs;
    /// empty when it publishes none.
    base: Vec<String>,
    /// The rung the option stands on.
    current: Option<String>,
    /// Each model's own rungs, by model id, in the order the agent lists them
    /// (empty for a model listed bare: it takes none); `None` for an agent
    /// whose list follows no variant convention.
    own: Option<HashMap<String, Vec<String>>>,
}

/// One model's rungs, as [`Ladders::of`] reads them.
pub(crate) struct Ladder {
    /// The efforts it takes; empty for a model that takes none.
    pub(crate) efforts: Vec<String>,
    /// The one it runs at when none is picked, when that is known.
    pub(crate) default: Option<String>,
    /// Whether the agent published these for this model. Otherwise they are
    /// the session's own, which the model is assumed to share — until a
    /// session switched to it says otherwise.
    pub(crate) own: bool,
}

impl Ladders {
    /// The ladders `options` and `available_models` describe, with only the
    /// rungs `usable` keeps.
    ///
    /// A listed id is a variant of the longest model id it extends by `-`,
    /// and its rung what follows; one that is itself a model id (a model may
    /// be named after another, as `gemini-pro-orchestrator-neon` is) is that
    /// model, listed bare. A model's own rungs are its variants' — not
    /// narrowed to the session's, which are the rungs of the model it runs —
    /// once one of them is one of the session's rungs; a session with none
    /// takes a suffix two models share for one instead. A list that only
    /// looks like variants (a model the `model` option leaves out, named after
    /// one it has: `-preview`, `-latest`) makes no rung up.
    pub(crate) fn new(options: &[crate::protocol::ConfigOption], available_models: &[String], usable: impl Fn(&str) -> bool) -> Self {
        use crate::protocol::{category, option_for};

        let effort = option_for(options, category::THOUGHT_LEVEL);
        let base: Vec<String> = effort
            .map(|effort| effort.values().iter().map(|value| value.value.clone()).filter(|value| usable(value)).collect())
            .unwrap_or_default();
        let current = effort.and_then(|effort| effort.current_value.clone()).filter(|value| usable(value));
        let models: Vec<&str> = option_for(options, category::MODEL)
            .map(|model| model.values().into_iter().map(|value| value.value.as_str()).collect())
            .unwrap_or_default();
        let mut bare: Vec<&str> = Vec::new();
        let mut suffixes: HashMap<&str, Vec<String>> = HashMap::new();
        for listed in available_models {
            if let Some(model) = models.iter().find(|model| **model == listed.as_str()) {
                bare.push(model);
                continue;
            }
            let extended = models
                .iter()
                .filter(|model| listed.len() > model.len() + 1 && listed.starts_with(*model) && listed.as_bytes()[model.len()] == b'-')
                .max_by_key(|model| model.len());
            if let Some(model) = extended {
                suffixes.entry(model).or_default().push(listed[model.len() + 1..].to_string());
            }
        }
        // The rungs the agent names: the session's — or, when it has none, any
        // two models share, which with a ladder to go by would also read a
        // shared `-preview` as one.
        let mut named: HashSet<&str> = base.iter().map(String::as_str).collect();
        if named.is_empty() {
            let mut seen: HashSet<&str> = HashSet::new();
            for rung in suffixes.values().flat_map(|rungs| rungs.iter().map(String::as_str).collect::<HashSet<_>>()) {
                if !seen.insert(rung) {
                    named.insert(rung);
                }
            }
        }
        let mut own: HashMap<String, Vec<String>> = HashMap::new();
        for (model, rungs) in &suffixes {
            if rungs.iter().any(|rung| named.contains(rung.as_str())) {
                let mut rungs: Vec<String> = rungs.iter().filter(|rung| usable(rung)).cloned().collect();
                // The session's order first, as the composer has always shown it.
                rungs.sort_by_key(|rung| base.iter().position(|known| known == rung).unwrap_or(usize::MAX));
                own.insert((*model).to_string(), rungs);
            }
        }
        let variants = !own.is_empty();
        if variants {
            for model in bare {
                own.entry(model.to_string()).or_default();
            }
        }
        Self {
            base,
            current,
            own: variants.then_some(own),
        }
    }

    /// The rungs `model` takes.
    pub(crate) fn of(&self, model: &str) -> Ladder {
        match self.own.as_ref().and_then(|own| own.get(model)) {
            Some(efforts) => Ladder {
                default: self.current.clone().filter(|current| efforts.contains(current)),
                efforts: efforts.clone(),
                own: true,
            },
            None => Ladder {
                efforts: self.base.clone(),
                default: self.current.clone(),
                own: false,
            },
        }
    }
}

/// Turn an agent's `mode` configuration option — or, when absent, its legacy
/// top-level `modes` block — into the composer's [`PermissionModeInfo`] list
/// and default mode id.
///
/// An agent whose skip-all flag is known (`turbo`, [`crate::turbo::skip`])
/// is offered Turbo after its own modes; one of the agent's own that is spelled
/// the same is left out, as it could not be told apart. Every other agent shows
/// no Turbo. Turbo is never the default: that is the agent's own mode, as a
/// fresh session of it reports it. An agent that publishes no modes gets no list
/// at all, so there is no Turbo to pick either: a list of Turbo alone would have
/// to start in it.
fn build_permissions(
    options: &[crate::protocol::ConfigOption],
    modes: Option<&crate::protocol::SessionModes>,
    turbo: bool,
    shown: impl Fn(&str) -> String,
    usable: impl Fn(&str) -> bool,
) -> (Vec<PermissionModeInfo>, Option<String>) {
    use crate::protocol::{category, option_for};

    let (raw_items, raw_current): (Vec<(&str, &str)>, Option<&str>) = if let Some(opt) = option_for(options, category::MODE) {
        (
            opt.values().into_iter().map(|v| (v.value.as_str(), v.name.as_str())).collect(),
            opt.current_value.as_deref(),
        )
    } else if let Some(modes) = modes {
        (
            modes.available_modes.iter().map(|m| (m.id.as_str(), m.name.as_str())).collect(),
            (!modes.current_mode_id.is_empty()).then_some(modes.current_mode_id.as_str()),
        )
    } else {
        return (Vec::new(), None);
    };

    let mut seen = std::collections::HashSet::new();
    let mut permissions: Vec<PermissionModeInfo> = raw_items
        .into_iter()
        .filter(|(id, _)| usable(id) && droppen_provider::models::valid_permission(id) && !crate::turbo::is(id) && seen.insert(*id))
        .map(|(id, name)| {
            let label = (!name.is_empty() && name != id)
                .then(|| shown(name))
                .filter(|label| !label.is_empty() && label != id);
            PermissionModeInfo {
                id: id.to_string(),
                label: Optional(label),
                description: Optional(None),
                dangerous: Optional(droppen_provider::models::is_dangerous_permission(id).then_some(true)),
            }
        })
        .collect();
    let default_permission = raw_current
        .filter(|current| permissions.iter().any(|p| p.id == *current))
        .map(str::to_owned)
        .or_else(|| permissions.first().map(|p| p.id.clone()));
    if turbo && !permissions.is_empty() {
        permissions.push(PermissionModeInfo {
            id: crate::turbo::ID.to_string(),
            label: Optional(Some(crate::turbo::LABEL.to_string())),
            description: Optional(Some(crate::turbo::DESCRIPTION.to_string())),
            dangerous: Optional(Some(true)),
        });
    }
    (permissions, default_permission)
}

impl Models for AcpModels {
    // The agent id is checked before it is used: it is the key the agent's
    // configuration is looked up by, and later a path segment (the agent's
    // transcript directory, `AcpTranscripts::agent_dir`).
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

    // An ACP agent has no logins; its list is asked for by agent.
    fn ids<'a>(&'a self, _account_id: Option<&'a str>) -> BoxFuture<'a, Vec<String>> {
        Box::pin(std::future::ready(Vec::new()))
    }

    // The agent checks an effort against the model it runs when it is set.
    fn accepted_efforts<'a>(&'a self, _model: Option<&'a str>) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(std::future::ready(None))
    }

    // Scheduled tasks never run on ACP, and ACP modes are per-agent rather than
    // a fixed CLI table; per-session mode checks use the agent's own options.
    fn permission_is_known(&self, _permission: &str) -> bool {
        false
    }

    // An ACP agent has no accounts: its model is the agent's to name.
    fn account_model<'a>(&'a self, _account_id: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(std::future::ready(None))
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

    fn model_rule(&self) -> ModelRule {
        ModelRule::new(ACP_MODEL_PATTERN, 200)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{available_model_ids, config_options};
    use serde_json::json;

    #[test]
    fn per_model_efforts_are_derived_from_available_model_variants() {
        let answer = json!({
            "configOptions": [
                {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "gemini-4-neon",
                 "options": [
                     {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                     {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"},
                     {"value": "gpt-oss-120b-medium", "name": "GPT-OSS 120B (Medium)"},
                 ]},
                {"id": "thought_level", "name": "Thinking Level", "category": "thought_level", "type": "select", "currentValue": "high",
                 "options": [
                     {"value": "low", "name": "Low"},
                     {"value": "medium", "name": "Medium"},
                     {"value": "high", "name": "High"},
                     {"value": "xhigh", "name": "Extra"},
                 ]},
            ],
            "models": {
                "availableModels": [
                    {"modelId": "gemini-4-neon-low"},
                    {"modelId": "gemini-4-neon-medium"},
                    {"modelId": "gemini-4-neon-high"},
                    {"modelId": "gemini-4-neon-xhigh"},
                    {"modelId": "claude-opus-5-5-low"},
                    {"modelId": "claude-opus-5-5-medium"},
                    {"modelId": "claude-opus-5-5-high"},
                    {"modelId": "gpt-oss-120b-medium"},
                ]
            }
        });
        let options = config_options(&answer);
        let available = available_model_ids(&answer);
        let (models, hidden) = build_models(&options, &available, str::to_owned, |_| true);
        assert_eq!(hidden, 0);
        assert_eq!(models[0].efforts.0.as_deref(), Some(["low", "medium", "high", "xhigh"].map(str::to_owned).as_slice()));
        assert_eq!(models[0].default_effort.0.as_deref(), Some("high"));
        assert_eq!(models[1].efforts.0.as_deref(), Some(["low", "medium", "high"].map(str::to_owned).as_slice()));
        assert_eq!(models[1].default_effort.0.as_deref(), Some("high"));
        assert_eq!(models[2].efforts.0.as_deref(), Some([].as_slice()));
        assert_eq!(models[2].default_effort.0, None);
    }

    /// A model's own rungs are its variants', wider than the session's when
    /// it runs a narrower model; a listed id is the variant of the longest
    /// model id it extends, and one that is itself a model id is that model.
    #[test]
    fn each_model_has_the_rungs_its_own_variants_list() {
        let answer = json!({
            "configOptions": [
                {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "m:narrow",
                 "options": [
                     {"value": "m:narrow", "name": "Narrow"},
                     {"value": "m:wide", "name": "Wide"},
                     {"value": "m:orch", "name": "Orchestrator"},
                     {"value": "m:orch-neon", "name": "Orchestrator (Neon)"},
                 ]},
                {"id": "thought_level", "name": "Thinking", "category": "thought_level", "type": "select", "currentValue": "high",
                 "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]},
            ],
            "models": {"availableModels": [
                {"modelId": "m:narrow-low"}, {"modelId": "m:narrow-high"},
                {"modelId": "m:wide-max"}, {"modelId": "m:wide-high"}, {"modelId": "m:wide-low"},
                {"modelId": "m:orch"}, {"modelId": "m:orch-neon"}, {"modelId": "m:orch-neon-high"},
            ]}
        });
        let ladders = Ladders::new(&config_options(&answer), &available_model_ids(&answer), |_| true);
        let rungs = |model: &str| {
            let ladder = ladders.of(model);
            (ladder.efforts, ladder.default, ladder.own)
        };
        let owned = |rungs: &[&str]| rungs.iter().map(|rung| (*rung).to_string()).collect::<Vec<_>>();
        assert_eq!(rungs("m:wide"), (owned(&["low", "high", "max"]), Some("high".into()), true), "the session's order, then the rest");
        assert_eq!(rungs("m:orch"), (Vec::new(), None, true), "listed bare, not as m:orch's \"neon\"");
        assert_eq!(rungs("m:orch-neon"), (owned(&["high"]), Some("high".into()), true));
        assert_eq!(rungs("m:unlisted"), (owned(&["low", "high"]), Some("high".into()), false), "the session's, assumed");
    }

    /// A list that only looks like variants makes no rung up: a suffix counts
    /// once one of a model's is a rung the agent names — the session's, or
    /// one another model lists too.
    #[test]
    fn a_suffix_is_a_rung_only_where_the_agent_names_rungs() {
        let answer = |current: &str, rungs: serde_json::Value, available: &[&str]| {
            json!({
                "configOptions": [
                    {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": current,
                     "options": [{"value": "x", "name": "X"}, {"value": "y", "name": "Y"}, {"value": "z", "name": "Z"}]},
                    {"id": "thought_level", "name": "Thinking", "category": "thought_level", "type": "select", "currentValue": "low",
                     "options": rungs},
                ],
                "models": {"availableModels": available.iter().map(|id| json!({"modelId": id})).collect::<Vec<_>>()}
            })
        };
        let ladders = |answer: serde_json::Value| Ladders::new(&config_options(&answer), &available_model_ids(&answer), |_| true);
        let owned = |rungs: &[&str]| rungs.iter().map(|rung| (*rung).to_string()).collect::<Vec<_>>();
        let low_high = json!([{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]);

        // `x-lite` and `x-5-low` are models the option leaves out, not rungs of
        // `x`: it keeps the session's, and `z`, listed bare, is not read as
        // taking none.
        let mismatched = ladders(answer("x", low_high.clone(), &["x-lite", "x-5-low", "y-low", "y-high", "z"]));
        let x = mismatched.of("x");
        assert_eq!((x.efforts, x.own), (owned(&["low", "high"]), false));
        let y = mismatched.of("y");
        assert_eq!((y.efforts, y.own), (owned(&["low", "high"]), true));
        assert_eq!(mismatched.of("z").efforts, Vec::<String>::new(), "z is listed bare among real variants");
        let only_lookalikes = ladders(answer("x", low_high.clone(), &["x-lite", "y"]));
        assert!(!only_lookalikes.of("y").own, "no variant convention: y is not read as taking none");

        // With the session's ladder to go by, a suffix models share is not a
        // rung for that: `-preview` and `-latest` are models the option leaves
        // out, and `x` and `y` keep the session's rungs.
        let previews = ladders(answer("x", low_high, &["x-preview", "y-preview", "x-latest", "y-latest", "z-low", "z-high"]));
        for model in ["x", "y"] {
            let ladder = previews.of(model);
            assert_eq!((ladder.efforts, ladder.own), (owned(&["low", "high"]), false), "{model}");
        }
        assert_eq!(previews.of("z").efforts, owned(&["low", "high"]));

        // A session on a model with no ladder still learns them from what two
        // models share.
        let shared = ladders(answer("x", json!([]), &["x", "y-low", "y-max", "z-low"]));
        assert_eq!(shared.of("y").efforts, owned(&["low", "max"]));
        assert_eq!(shared.of("x").efforts, Vec::<String>::new());
    }

    #[test]
    fn agent_without_thought_level_publishes_empty_effort_ladder() {
        let answer = json!({
            "configOptions": [
                {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "m1",
                 "options": [{"value": "m1", "name": "M1"}]}
            ]
        });
        let options = config_options(&answer);
        let (models, hidden) = build_models(&options, &[], str::to_owned, |_| true);
        assert_eq!(hidden, 0);
        assert_eq!(models[0].efforts.0.as_deref(), Some([].as_slice()), "empty vec, not None");
        assert_eq!(models[0].default_effort.0, None);
    }

    #[test]
    fn permission_modes_prefer_config_options_and_fall_back_to_legacy_modes() {
        use crate::protocol::session_modes;

        let answer = json!({
            "configOptions": [
                {"id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "accept-edits",
                 "options": [
                     {"value": "default", "name": "Default"},
                     {"value": "accept-edits", "name": "Accept edits"},
                     {"value": "accept-edits", "name": "Duplicate"},
                     {"value": "auto", "name": "auto"},
                     {"value": "-bad", "name": "Flag-like"},
                     {"value": "secret-mode", "name": "Secret"},
                 ]}
            ],
            "modes": {
                "currentModeId": "plan",
                "availableModes": [{"id": "plan", "name": "Plan"}]
            }
        });
        let options = config_options(&answer);
        let modes = session_modes(&answer);
        let (perms, def) = build_permissions(&options, modes.as_ref(), true, str::to_owned, |id| id != "secret-mode");
        assert_eq!(
            perms,
            vec![
                mode("default", Some("Default")),
                mode("accept-edits", Some("Accept edits")),
                mode("auto", None),
                turbo(),
            ]
        );
        assert_eq!(def.as_deref(), Some("accept-edits"));

        // Without configOptions mode, falls back to legacy `modes`; invalid current falls back to first.
        let legacy = json!({
            "modes": {
                "currentModeId": "-invalid",
                "availableModes": [
                    {"id": "default", "name": ""},
                    {"id": "plan", "name": "Plan Mode"},
                ]
            }
        });
        let legacy_modes = session_modes(&legacy);
        let (perms, def) = build_permissions(&[], legacy_modes.as_ref(), true, str::to_owned, |_| true);
        assert_eq!(perms, vec![mode("default", None), mode("plan", Some("Plan Mode")), turbo()]);
        assert_eq!(def.as_deref(), Some("default"));

        // Neither published -> empty list and no default.
        let (perms, def) = build_permissions(&[], None, true, str::to_owned, |_| true);
        assert!(perms.is_empty());
        assert_eq!(def, None);
    }

    fn mode(id: &str, label: Option<&str>) -> PermissionModeInfo {
        PermissionModeInfo {
            id: id.into(),
            label: Optional(label.map(str::to_owned)),
            description: Optional(None),
            dangerous: Optional(None),
        }
    }

    fn turbo() -> PermissionModeInfo {
        PermissionModeInfo {
            id: "turbo".into(),
            label: Optional(Some("Turbo".into())),
            description: Optional(Some(crate::turbo::DESCRIPTION.into())),
            dangerous: Optional(Some(true)),
        }
    }

    /// Antigravity's modes, as its handshake publishes them: Turbo comes last,
    /// after every mode of the agent's own, and the default is still the
    /// agent's. Nothing the agent publishes can stand in for Turbo or make it
    /// the default, and an agent with no modes is offered none.
    #[test]
    fn turbo_follows_the_agents_own_modes_and_is_never_the_default() {
        let agy = json!({
            "configOptions": [
                {"id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "default",
                 "options": [
                     {"value": "default", "name": "Default"},
                     {"value": "accept-edits", "name": "Accept edits"},
                     {"value": "auto", "name": "Auto", "description": "Approve edits and safe commands; ask before irreversible actions"},
                     {"value": "plan", "name": "Plan"},
                 ]}
            ],
            "modes": {
                "currentModeId": "default",
                "availableModes": [
                    {"id": "default", "name": "Default"},
                    {"id": "accept-edits", "name": "Accept edits"},
                    {"id": "auto", "name": "Auto"},
                    {"id": "plan", "name": "Plan"},
                ]
            }
        });
        let (perms, def) = build_permissions(&config_options(&agy), crate::protocol::session_modes(&agy).as_ref(), true, str::to_owned, |_| true);
        assert_eq!(
            perms,
            vec![mode("default", Some("Default")), mode("accept-edits", Some("Accept edits")), mode("auto", Some("Auto")), mode("plan", Some("Plan")), turbo()]
        );
        assert_eq!(def.as_deref(), Some("default"));
        // The same modes on an agent with no known skip-all flag: no Turbo.
        let (perms, _) = build_permissions(&config_options(&agy), crate::protocol::session_modes(&agy).as_ref(), false, str::to_owned, |_| true);
        assert_eq!(perms.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["default", "accept-edits", "auto", "plan"]);

        // An agent's own `turbo`, even one it starts in, is not Droppen's.
        let own = json!({"modes": {"currentModeId": "turbo", "availableModes": [
            {"id": "turbo", "name": "Its own turbo"},
            {"id": "careful", "name": "Careful"},
        ]}});
        let (perms, def) = build_permissions(&[], crate::protocol::session_modes(&own).as_ref(), true, str::to_owned, |_| true);
        assert_eq!(perms, vec![mode("careful", Some("Careful")), turbo()]);
        assert_eq!(def.as_deref(), Some("careful"), "the first of the agent's own, never Turbo");

        // An agent's own skip-all mode is marked as dropping the guard rails,
        // as Turbo is, so a client styles it without a list of its own.
        let claude = json!({"modes": {"currentModeId": "default", "availableModes": [
            {"id": "default", "name": "Default"},
            {"id": "bypassPermissions", "name": "Bypass"},
        ]}});
        let (perms, _) = build_permissions(&[], crate::protocol::session_modes(&claude).as_ref(), true, str::to_owned, |_| true);
        assert_eq!(
            perms,
            vec![mode("default", Some("Default")), PermissionModeInfo { dangerous: Optional(Some(true)), ..mode("bypassPermissions", Some("Bypass")) }, turbo()]
        );
        assert_eq!(
            serde_json::to_value(&perms).unwrap(),
            json!([
                {"id": "default", "label": "Default"},
                {"id": "bypassPermissions", "label": "Bypass", "dangerous": true},
                {"id": "turbo", "label": "Turbo", "description": crate::turbo::DESCRIPTION, "dangerous": true},
            ]),
            "`dangerous` is said only where it is true"
        );

        // Only a mode the composer would leave out: no list, so no Turbo.
        let hidden = json!({"modes": {"currentModeId": "-x", "availableModes": [{"id": "-x", "name": "Flag-like"}]}});
        let (perms, def) = build_permissions(&[], crate::protocol::session_modes(&hidden).as_ref(), true, str::to_owned, |_| true);
        assert!(perms.is_empty(), "{perms:?}");
        assert_eq!(def, None);
    }
}

