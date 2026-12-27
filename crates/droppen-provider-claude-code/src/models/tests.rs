use super::*;

fn all_five() -> Nullable<Vec<String>> {
    Nullable(Some(CLAUDE_EFFORTS.iter().map(|e| (*e).to_string()).collect()))
}

/// The static guess, for a machine whose CLI cannot be asked.
#[test]
fn the_claude_fallback_is_the_four_tier_aliases() {
    let models = claude_fallback();
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, vec!["fable", "opus", "sonnet", "haiku"]);
    assert_eq!(models[0].label, Nullable(Some("fable (latest)".to_string())));
    assert_eq!(models[0].default_effort, Nullable(Some("medium".to_string())));
    assert_eq!(models[0].efforts, all_five());
}

/// The alias list is what a picker offers before anything can be asked, so
/// the tier that takes no effort has to say so there too.
#[test]
fn the_haiku_alias_offers_no_effort() {
    let models = claude_fallback();
    let haiku = models.iter().find(|model| model.id == "haiku").expect("the haiku alias");
    assert_eq!(haiku.efforts, Nullable(Some(Vec::new())), "an empty ladder, not an unknown one");
    assert_eq!(haiku.default_effort, Nullable(None), "and so no rung to default to");
}

#[test]
fn each_generation_gets_the_ladder_it_actually_accepts() {
    for id in [
        "claude-fable-5",
        "claude-mythos-5",
        "claude-opus-5",
        "claude-opus-4-8",
        "claude-sonnet-5",
        "opus",
    ] {
        assert_eq!(claude_efforts(id), CLAUDE_EFFORTS, "{id} takes the whole ladder");
    }
    for id in ["claude-opus-4-6", "claude-sonnet-4-6"] {
        assert_eq!(claude_efforts(id), CLAUDE_EFFORTS_NO_XHIGH, "{id} predates xhigh");
    }
    assert_eq!(claude_efforts("claude-opus-4-5"), CLAUDE_EFFORTS_EARLY);
    for id in ["claude-haiku-4-5", "haiku", "claude-sonnet-4-5"] {
        assert!(claude_efforts(id).is_empty(), "{id} refuses an effort outright");
    }
    assert_eq!(
        claude_efforts("claude-something-7"),
        CLAUDE_EFFORTS,
        "an unknown id gets the whole ladder: the set is open, and a missing rung hides a real one"
    );
}

/// A block, as the store hands one over: the named keys and nothing else.
fn block(vars: &[(&str, &str)]) -> BTreeMap<String, String> {
    vars.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect()
}

/// The account this was built for: a self-hosted model behind an
/// Anthropic-compatible endpoint, which no cache on this machine and no
/// probe of any login will ever list.
#[test]
fn a_block_that_names_a_model_puts_it_at_the_top_of_the_list() {
    let models = claude_env_models(&block(&[
        ("ANTHROPIC_MODEL", "GLM-5.3-CYBERSECURITY-FP8"),
        ("CLAUDE_CODE_EFFORT_LEVEL", "max"),
    ]))
    .expect("a block that names a model");

    assert_eq!(models[0].id, "GLM-5.3-CYBERSECURITY-FP8");
    assert_eq!(models[0].label, Nullable(Some("GLM-5.3-CYBERSECURITY-FP8".to_string())));
    assert_eq!(models[0].efforts, all_five(), "somebody else's model keeps the whole ladder");
    assert_eq!(models[0].default_effort, Nullable(Some("max".to_string())), "the rung the block runs at");

    // The aliases still work under a block, so they are still offered.
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, vec!["GLM-5.3-CYBERSECURITY-FP8", "fable", "opus", "sonnet", "haiku"]);
    assert_eq!(
        models[1].label,
        Nullable(Some("fable (latest)".to_string())),
        "an un-remapped alias is unchanged"
    );
}

/// `CLAUDE_CODE_EFFORT_LEVEL` is free-form text in a box somebody typed.
#[test]
fn an_effort_level_the_cli_would_refuse_is_not_offered_as_the_default() {
    for typed in ["ultracode", "", "  ", "MAXIMUM"] {
        let models = claude_env_models(&block(&[("ANTHROPIC_MODEL", "glm-5"), ("CLAUDE_CODE_EFFORT_LEVEL", typed)])).expect("a model");
        assert_eq!(
            models[0].default_effort,
            Nullable(Some("medium".to_string())),
            "{typed:?} is not a rung, so the CLI's own default stands"
        );
    }
    // Case and padding are the user's typing, not a different rung.
    let models = claude_env_models(&block(&[("ANTHROPIC_MODEL", "glm-5"), ("CLAUDE_CODE_EFFORT_LEVEL", " XHigh ")])).expect("a model");
    assert_eq!(models[0].default_effort, Nullable(Some("xhigh".to_string())));
}

/// A block with no model in it has said nothing, and the caller falls back.
#[test]
fn a_block_that_names_no_model_answers_nothing() {
    assert!(claude_env_models(&block(&[("CLAUDE_CODE_EFFORT_LEVEL", "max")])).is_none());
    assert!(
        claude_env_models(&block(&[("ANTHROPIC_MODEL", "   ")])).is_none(),
        "a blank is not a model"
    );
    assert!(
        claude_env_models(&BTreeMap::new()).is_none(),
        "an OAuth account, which has no block at all"
    );
}

/// An alias the block remaps is still the alias to send — it is the *name*
/// that is no longer a guess about Anthropic's newest model of a tier.
#[test]
fn a_remapped_alias_is_labelled_with_what_it_reaches() {
    let models = claude_env_models(&block(&[
        ("ANTHROPIC_MODEL", "glm-5"),
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", "glm-5-max"),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL", "glm-5"),
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL", "glm-5-air"),
    ]))
    .expect("a model");
    let label = |id: &str| {
        models
            .iter()
            .find(|model| model.id == id)
            .and_then(|model| model.label.0.clone())
            .unwrap_or_default()
    };
    assert_eq!(label("opus"), "opus \u{2192} glm-5-max");
    assert_eq!(label("sonnet"), "sonnet \u{2192} glm-5");
    assert_eq!(label("haiku"), "haiku \u{2192} glm-5-air");
    assert_eq!(label("fable"), "fable (latest)", "the CLI has no ANTHROPIC_DEFAULT_FABLE_MODEL to remap");
    // Remapping a tier does not change what that alias accepts: haiku is
    // still the tier the CLI refuses an --effort for.
    let haiku = models.iter().find(|model| model.id == "haiku").expect("haiku");
    assert_eq!(haiku.efforts, Nullable(Some(Vec::new())));
}

/// A gateway block that sets only `ANTHROPIC_DEFAULT_*_MODEL` (no
/// `ANTHROPIC_MODEL`) still publishes those mapped tiers as the account's
/// list, so selecting a tier sends the alias and routes through the block's
/// mapping rather than falling back to an unmapped list.
#[test]
fn tier_override_vars_alone_publish_the_mapped_tiers() {
    let models = claude_env_models(&block(&[
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", "glm-5-max"),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL", "glm-5"),
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL", "glm-5-air"),
        ("CLAUDE_CODE_EFFORT_LEVEL", "high"),
    ]))
    .expect("tier overrides produce an account_env model list");
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["opus", "sonnet", "haiku"]);
    assert_eq!(models[0].label, Nullable(Some("opus \u{2192} glm-5-max".to_string())));
    assert_eq!(models[0].default_effort, Nullable(Some("high".to_string())));
    assert_eq!(models[1].label, Nullable(Some("sonnet \u{2192} glm-5".to_string())));
    assert_eq!(models[2].label, Nullable(Some("haiku \u{2192} glm-5-air".to_string())));
    assert_eq!(models[2].efforts, Nullable(Some(Vec::new())));
    assert_eq!(models[2].default_effort, Nullable(None));

    // Blank overrides alone still answer nothing (fallback).
    assert!(claude_env_models(&block(&[("ANTHROPIC_DEFAULT_OPUS_MODEL", "   ")])).is_none());
}

/// What a start reports when its CLI has named nothing (or cannot be
/// asked): what was picked, else what the account names — its model and
/// its effort — unconfirmed; and no effort for a model that takes none,
/// whatever `--effort` it was handed.
#[tokio::test]
async fn an_unnamed_start_reports_the_picks_and_else_the_accounts_own() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let accounts = Arc::new(AccountsStore::new(paths.clone(), droppen_accounts::login::Logins::stand_ins()));
    let var = |key: &str, value: &str| droppen_base::env_block::EnvVar {
        key: key.into(),
        value: value.into(),
    };
    let account = accounts
        .create(
            "Gateway",
            droppen_accounts::store::AccountProvider::Claude,
            droppen_accounts::store::Credential::Env(vec![
                var("ANTHROPIC_API_KEY", "not-a-real-key"),
                var("ANTHROPIC_MODEL", "claude-opus-5"),
                var("CLAUDE_CODE_EFFORT_LEVEL", "xhigh"),
            ]),
        )
        .await
        .expect("an env account");
    let models = ClaudeModels::new(paths, accounts);
    let query = |account_id: Option<String>| ModelsQuery {
        source: droppen_sessions::Source::Claude,
        account_id,
        acp_agent: None,
    };
    let under = query(Some(account.id.clone()));
    assert_eq!(
        models.started_on(&under, "no-such-session", None, None).await,
        StartedOn::picked(Some("claude-opus-5"), Some("xhigh")),
        "the account's own model and effort"
    );
    assert_eq!(
        models.started_on(&under, "no-such-session", Some("claude-sonnet-5"), Some("low")).await,
        StartedOn::picked(Some("claude-sonnet-5"), Some("low")),
        "what was picked comes first"
    );
    assert_eq!(
        models.started_on(&query(None), "no-such-session", Some("haiku"), Some("high")).await,
        StartedOn::picked(Some("haiku"), None),
        "haiku takes no effort, whatever it was handed"
    );
    assert_eq!(
        models.started_on(&query(None), "no-such-session", None, None).await,
        StartedOn::picked(None, None)
    );
}

/// An account's effort as the CLI reads it — any case, around any space —
/// and none for one the CLI does not know, which runs at its own default.
#[tokio::test]
async fn an_accounts_effort_is_reported_as_the_cli_reads_it() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let accounts = Arc::new(AccountsStore::new(paths.clone(), droppen_accounts::login::Logins::stand_ins()));
    let mut ids = Vec::new();
    for (label, effort) in [("Spaced", " XHigh "), ("Unknown", "MAXIMUM")] {
        let account = accounts
            .create(
                label,
                droppen_accounts::store::AccountProvider::Claude,
                droppen_accounts::store::Credential::Env(vec![
                    droppen_base::env_block::EnvVar {
                        key: "ANTHROPIC_API_KEY".into(),
                        value: "not-a-real-key".into(),
                    },
                    droppen_base::env_block::EnvVar {
                        key: "CLAUDE_CODE_EFFORT_LEVEL".into(),
                        value: effort.into(),
                    },
                ]),
            )
            .await
            .expect("an env account");
        ids.push(account.id);
    }
    let models = ClaudeModels::new(paths, accounts);
    let effort = |id: &str| {
        let query = ModelsQuery {
            source: droppen_sessions::Source::Claude,
            account_id: Some(id.to_string()),
            acp_agent: None,
        };
        let models = &models;
        async move { models.started_on(&query, "no-such-session", Some("claude-opus-5"), None).await.effort }
    };
    assert_eq!(effort(&ids[0]).await.as_deref(), Some("xhigh"));
    assert_eq!(effort(&ids[1]).await, None, "not a rung: the CLI's own default");
}

/// The schedule validator's side of the same open set: a model id nothing
/// on this machine has heard of takes every rung, because hiding one would
/// refuse a task the CLI would have run.
#[tokio::test]
async fn a_model_this_build_has_never_heard_of_accepts_the_whole_ladder() {
    let paths = Arc::new(Paths::new(PathBuf::from("/nonexistent")));
    let models = ClaudeModels::new(
        paths.clone(),
        Arc::new(AccountsStore::new(paths, droppen_accounts::login::Logins::stand_ins())),
    );
    for model in ["GLM-5.3-CYBERSECURITY-FP8", "qwen3-max", "glm-5-air"] {
        assert_eq!(
            models.accepted_efforts(Some(model)).await,
            Some(CLAUDE_EFFORTS.iter().map(|effort| (*effort).to_string()).collect::<Vec<_>>()),
            "{model} is not a claude id and must not be given a claude id's ladder"
        );
    }
}

#[tokio::test]
async fn claude_local_account_uses_local_model_cache_not_probe_dir_fallback() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let accounts = Arc::new(AccountsStore::new(paths.clone(), droppen_accounts::login::Logins::stand_ins()));
    let local = accounts
        .create(
            "Local login",
            droppen_accounts::store::AccountProvider::Claude,
            droppen_accounts::store::Credential::Local,
        )
        .await
        .expect("claude local");

    let models = ClaudeModels::new(paths, accounts);
    // Seed the local (`None` config dir) cache entry directly by calling
    // `login_models(None)` and `login_models(Some(&local.id))` and ensuring
    // `AccountKind::Local` takes the exact same path as `None` (not blocked
    // by `probe_dir`).
    let via_none = models.login_models(None).await;
    let via_local = models.login_models(Some(&local.id)).await;
    assert_eq!(via_local.1, via_none.1);
    assert_eq!(via_local.0.len(), via_none.0.len());
    // Verify `probe_dir` itself still rejects Local (proving `login_models`
    // explicitly handles `AccountKind::Local` before `probe_dir`).
    assert!(probe_dir(&models.accounts, &local).is_none());
}
