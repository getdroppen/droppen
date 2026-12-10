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
    assert_eq!(
        models[0].efforts.0.as_deref(),
        Some(["low", "medium", "high", "xhigh"].map(str::to_owned).as_slice())
    );
    assert_eq!(models[0].default_effort.0.as_deref(), Some("high"));
    assert_eq!(
        models[1].efforts.0.as_deref(),
        Some(["low", "medium", "high"].map(str::to_owned).as_slice())
    );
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
    assert_eq!(
        rungs("m:wide"),
        (owned(&["low", "high", "max"]), Some("high".into()), true),
        "the session's order, then the rest"
    );
    assert_eq!(rungs("m:orch"), (Vec::new(), None, true), "listed bare, not as m:orch's \"neon\"");
    assert_eq!(rungs("m:orch-neon"), (owned(&["high"]), Some("high".into()), true));
    assert_eq!(
        rungs("m:unlisted"),
        (owned(&["low", "high"]), Some("high".into()), false),
        "the session's, assumed"
    );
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
    let previews = ladders(answer(
        "x",
        low_high,
        &["x-preview", "y-preview", "x-latest", "y-latest", "z-low", "z-high"],
    ));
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
        description: Optional(Some(droppen_acp::options::TURBO_DESCRIPTION.into())),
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
    let (perms, def) = build_permissions(
        &config_options(&agy),
        crate::protocol::session_modes(&agy).as_ref(),
        true,
        str::to_owned,
        |_| true,
    );
    assert_eq!(
        perms,
        vec![
            mode("default", Some("Default")),
            mode("accept-edits", Some("Accept edits")),
            mode("auto", Some("Auto")),
            mode("plan", Some("Plan")),
            turbo()
        ]
    );
    assert_eq!(def.as_deref(), Some("default"));
    // The same modes on an agent with no known skip-all flag: no Turbo.
    let (perms, _) = build_permissions(
        &config_options(&agy),
        crate::protocol::session_modes(&agy).as_ref(),
        false,
        str::to_owned,
        |_| true,
    );
    assert_eq!(
        perms.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["default", "accept-edits", "auto", "plan"]
    );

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
        vec![
            mode("default", Some("Default")),
            PermissionModeInfo {
                dangerous: Optional(Some(true)),
                ..mode("bypassPermissions", Some("Bypass"))
            },
            turbo()
        ]
    );
    assert_eq!(
        serde_json::to_value(&perms).unwrap(),
        json!([
            {"id": "default", "label": "Default"},
            {"id": "bypassPermissions", "label": "Bypass", "dangerous": true},
            {"id": "turbo", "label": "Turbo", "description": droppen_acp::options::TURBO_DESCRIPTION, "dangerous": true},
        ]),
        "`dangerous` is said only where it is true"
    );

    // Only a mode the composer would leave out: no list, so no Turbo.
    let hidden = json!({"modes": {"currentModeId": "-x", "availableModes": [{"id": "-x", "name": "Flag-like"}]}});
    let (perms, def) = build_permissions(&[], crate::protocol::session_modes(&hidden).as_ref(), true, str::to_owned, |_| true);
    assert!(perms.is_empty(), "{perms:?}");
    assert_eq!(def, None);
}
