//! Shared ACP option parsers: model lists, per-model effort ladders, and
//! permission modes built from ACP `configOptions` and legacy `modes`.

use std::collections::{HashMap, HashSet};

use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_provider::models::{ModelInfo, PermissionModeInfo, TURBO_PERMISSION};

use crate::protocol::{category, option_for, ConfigOption, SessionModes};

/// A model id as an ACP agent spells it: `provider:model`, where the model
/// half is often a path (`openrouter:vendor/name`).
pub const ACP_MODEL_PATTERN: &str = r"^[A-Za-z0-9][[:word:].:/@+-]*$";

/// The label the composer shows for Turbo mode.
pub const TURBO_LABEL: &str = "Turbo";

/// What choosing Turbo means, beside its name in the composer.
pub const TURBO_DESCRIPTION: &str = "Restarts this session's agent with its skip-all-permissions flag and its most permissive mode: every tool call, terminal commands included, goes ahead unasked. Switching it on or off restarts the agent, which stops its background tasks";

/// Turn an agent's fresh session options (and optional `models.availableModels`
/// ids) into the composer's [`ModelInfo`] list and hidden count.
pub fn build_models(
    options: &[ConfigOption],
    available_models: &[String],
    shown: impl Fn(&str) -> String,
    usable: impl Fn(&str) -> bool,
) -> (Vec<ModelInfo>, u32) {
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
pub struct Ladders {
    /// The `thought_level` option's rungs, for the model the session runs;
    /// empty when it publishes none.
    base: Vec<String>,
    /// The rung the option stands on.
    current: Option<String>,
    /// Each model's own rungs, by model id, in the order the agent lists them.
    own: Option<HashMap<String, Vec<String>>>,
}

/// One model's rungs, as [`Ladders::of`] reads them.
pub struct Ladder {
    /// The efforts it takes; empty for a model that takes none.
    pub efforts: Vec<String>,
    /// The one it runs at when none is picked, when that is known.
    pub default: Option<String>,
    /// Whether the agent published these for this model.
    pub own: bool,
}

impl Ladders {
    /// The ladders `options` and `available_models` describe, with only the
    /// rungs `usable` keeps.
    pub fn new(options: &[ConfigOption], available_models: &[String], usable: impl Fn(&str) -> bool) -> Self {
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
    pub fn of(&self, model: &str) -> Ladder {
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
pub fn build_permissions(
    options: &[ConfigOption],
    modes: Option<&SessionModes>,
    turbo: bool,
    shown: impl Fn(&str) -> String,
    usable: impl Fn(&str) -> bool,
) -> (Vec<PermissionModeInfo>, Option<String>) {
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

    let mut seen = HashSet::new();
    let mut permissions: Vec<PermissionModeInfo> = raw_items
        .into_iter()
        .filter(|(id, _)| usable(id) && droppen_provider::models::valid_permission(id) && *id != TURBO_PERMISSION && seen.insert(*id))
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
            id: TURBO_PERMISSION.to_string(),
            label: Optional(Some(TURBO_LABEL.to_string())),
            description: Optional(Some(TURBO_DESCRIPTION.to_string())),
            dangerous: Optional(Some(true)),
        });
    }
    (permissions, default_permission)
}

/// Build an empty fallback [`droppen_provider::models::ModelList`] when an ACP
/// agent or login cannot be probed.
pub fn empty_model_list() -> droppen_provider::models::ModelList {
    droppen_provider::models::ModelList {
        models: Vec::new(),
        source: droppen_provider::models::ModelListSource::Fallback,
        hidden: Optional(None),
        permissions: Optional(None),
        default_permission: Optional(None),
    }
}

/// Assemble a [`droppen_provider::models::ModelList`] from probed [`crate::option_cache::Offered`] options.
pub fn build_model_list(
    offered: &crate::option_cache::Offered,
    turbo: bool,
    shown: impl Fn(&str) -> String,
    usable: impl Fn(&str) -> bool,
) -> droppen_provider::models::ModelList {
    let (models, hidden) = build_models(&offered.options, &offered.available_models, &shown, &usable);
    let (permissions, default_permission) = build_permissions(&offered.options, offered.modes.as_ref(), turbo, &shown, &usable);
    droppen_provider::models::ModelList {
        models,
        source: droppen_provider::models::ModelListSource::Cache,
        hidden: Optional((hidden > 0).then_some(hidden)),
        permissions: Optional((!permissions.is_empty()).then_some(permissions)),
        default_permission: Optional(default_permission),
    }
}

/// The session's current permission mode as reported by `options` or legacy `modes`.
pub fn current_mode(options: &[ConfigOption], modes: Option<&SessionModes>) -> Option<String> {
    option_for(options, category::MODE)
        .and_then(|option| option.current_value.clone())
        .or_else(|| modes.map(|modes| modes.current_mode_id.clone()))
        .filter(|mode| !mode.is_empty())
}

/// Keep legacy `modes.current_mode_id` aligned with `options`'s `category::MODE` select.
pub fn sync_modes_from_options(options: &[ConfigOption], modes: &mut Option<SessionModes>) {
    if let Some(current) = option_for(options, category::MODE).and_then(|option| option.current_value.as_deref()) {
        if let Some(modes) = modes.as_mut() {
            modes.current_mode_id = current.to_string();
        }
    }
}

/// Apply a `current_mode_update` notification to both legacy `modes` and `options`.
pub fn apply_current_mode_change(options: &mut [ConfigOption], modes: &mut Option<SessionModes>, mode_id: &str) {
    if let Some(modes) = modes.as_mut() {
        modes.current_mode_id = mode_id.to_string();
    }
    if let Some(option) = options
        .iter_mut()
        .find(|option| option.kind == "select" && option.is(category::MODE))
    {
        option.current_value = Some(mode_id.to_string());
    }
}

/// Apply a `ConfigOptionUpdate` or `CurrentModeUpdate` session notification to `(options, modes)`.
/// Returns `true` when `options` or `modes` changed.
pub fn apply_config_session_update(
    options: &mut Vec<ConfigOption>,
    modes: &mut Option<SessionModes>,
    update: &crate::protocol::SessionUpdate,
) -> bool {
    match update {
        crate::protocol::SessionUpdate::ConfigOptionUpdate(cfg) => {
            let parsed: Vec<ConfigOption> = cfg
                .config_options
                .iter()
                .filter_map(|v| serde_json::from_value(v.clone()).ok())
                .collect();
            if !parsed.is_empty() {
                *options = parsed;
                sync_modes_from_options(options, modes);
                return true;
            }
            false
        }
        crate::protocol::SessionUpdate::CurrentModeUpdate(mode) => {
            apply_current_mode_change(options, modes, &mode.current_mode_id);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::option_cache::Offered;
    use crate::protocol::{ConfigOptionUpdate, CurrentModeUpdate, SessionUpdate};
    use serde_json::json;

    fn cfg(v: serde_json::Value) -> ConfigOption {
        serde_json::from_value(v).expect("config option")
    }

    fn legacy_modes(current: &str, ids: &[(&str, &str)]) -> SessionModes {
        crate::protocol::session_modes(&json!({
            "modes": {
                "currentModeId": current,
                "availableModes": ids.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>()
            }
        }))
        .expect("session modes")
    }

    #[test]
    fn build_models_uses_per_model_ladders_and_counts_hidden() {
        let options = vec![
            cfg(json!({
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "gemini-2.5-pro",
                "options": [
                    { "value": "gemini-2.5-pro", "name": "Gemini 2.5 Pro" },
                    { "value": "claude-sonnet", "name": "claude-sonnet" },
                    { "value": "bad model", "name": "Bad" }
                ]
            })),
            cfg(json!({
                "id": "effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": "medium",
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High" }
                ]
            })),
        ];
        let available = vec![
            "gemini-2.5-pro-high".into(),
            "gemini-2.5-pro-low".into(),
            "claude-sonnet".into(),
        ];
        let (models, hidden) = build_models(&options, &available, |s| s.to_string(), |id| !id.contains(' '));
        assert_eq!(hidden, 1);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-2.5-pro");
        assert_eq!(models[0].label.0.as_deref(), Some("Gemini 2.5 Pro"));
        // Sorted in thought_level base order (`low` before `high`), and `medium` is not on its ladder so default is None.
        assert_eq!(models[0].efforts.0.as_deref(), Some(&["low".to_string(), "high".to_string()][..]));
        assert_eq!(models[0].default_effort.0, None);
        // Bare model listed without variants gets an empty own ladder.
        assert_eq!(models[1].id, "claude-sonnet");
        assert_eq!(models[1].label.0, None);
        assert_eq!(models[1].efforts.0.as_deref(), Some(&[][..]));
    }

    #[test]
    fn build_permissions_supports_mode_option_legacy_fallback_and_turbo() {
        let legacy = legacy_modes("plan", &[("auto", "Auto"), ("plan", "Plan"), ("auto", "Dup")]);
        let (perms, default) = build_permissions(&[], Some(&legacy), true, |s| s.to_string(), |_| true);
        assert_eq!(default.as_deref(), Some("plan"));
        let ids: Vec<&str> = perms.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["auto", "plan", TURBO_PERMISSION]);
        assert_eq!(perms.last().unwrap().dangerous.0, Some(true));

        let (no_turbo, _) = build_permissions(&[], Some(&legacy), false, |s| s.to_string(), |_| true);
        assert_eq!(no_turbo.len(), 2);

        let (empty, default_empty) = build_permissions(&[], None, true, |s| s.to_string(), |_| true);
        assert!(empty.is_empty());
        assert!(default_empty.is_none());
    }

    #[test]
    fn config_and_mode_session_updates_stay_in_sync() {
        let mut options = vec![cfg(json!({
            "id": "mode",
            "category": "mode",
            "type": "select",
            "currentValue": "auto",
            "options": [
                { "value": "auto", "name": "Auto" },
                { "value": "plan", "name": "Plan" }
            ]
        }))];
        let mut modes = Some(legacy_modes("auto", &[("auto", "Auto"), ("plan", "Plan")]));
        assert_eq!(current_mode(&options, modes.as_ref()).as_deref(), Some("auto"));

        let changed = apply_config_session_update(
            &mut options,
            &mut modes,
            &SessionUpdate::CurrentModeUpdate(CurrentModeUpdate {
                current_mode_id: "plan".into(),
            }),
        );
        assert!(changed);
        assert_eq!(current_mode(&options, modes.as_ref()).as_deref(), Some("plan"));
        assert_eq!(modes.as_ref().unwrap().current_mode_id, "plan");

        let changed_cfg = apply_config_session_update(
            &mut options,
            &mut modes,
            &SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate {
                config_options: vec![json!({
                    "id": "mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": "auto",
                    "options": [{ "value": "auto", "name": "Auto" }]
                })],
            }),
        );
        assert!(changed_cfg);
        assert_eq!(modes.as_ref().unwrap().current_mode_id, "auto");

        let offered = Offered {
            options,
            available_models: vec![],
            modes,
            found_nothing: None,
        };
        let list = build_model_list(&offered, false, |s| s.to_string(), |_| true);
        assert_eq!(list.default_permission.0.as_deref(), Some("auto"));
    }
}
