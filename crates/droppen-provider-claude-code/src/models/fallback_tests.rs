use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use droppen_accounts::store::{AccountProvider, AccountsStore, Credential};
use droppen_base::env_block::EnvVar;
use droppen_http::openapi_ext::Nullable;
use droppen_instance::instance::{InstanceDirs, DEFAULT_INSTANCE};
use droppen_instance::paths::Paths;
use droppen_provider::models::{ModelInfo, ModelListSource, Models, ModelsQuery};
use droppen_provider::{LastModelLookupError, PermissionPicks};
use droppen_sessions::Source;

use super::{ClaudeModels, CLAUDE_EFFORTS};

struct StubPicks {
    by_account: HashMap<String, Result<Option<String>, LastModelLookupError>>,
}

impl StubPicks {
    fn from_pairs(pairs: impl IntoIterator<Item = (String, Result<Option<String>, LastModelLookupError>)>) -> Arc<Self> {
        Arc::new(Self {
            by_account: pairs.into_iter().collect(),
        })
    }
}

impl PermissionPicks for StubPicks {
    fn fell_back(&self, _source: Source, _id: &str, _permission: &str) {}

    fn last_model(&self, source: Source, account_id: &str) -> Result<Option<String>, LastModelLookupError> {
        if source != Source::Claude {
            return Ok(None);
        }
        self.by_account.get(account_id).cloned().unwrap_or(Ok(None))
    }
}

fn env_var(key: &str, value: &str) -> EnvVar {
    EnvVar {
        key: key.into(),
        value: value.into(),
    }
}

fn claude_query(account_id: Option<&str>) -> ModelsQuery {
    ModelsQuery {
        source: Source::Claude,
        account_id: account_id.map(str::to_owned),
        acp_agent: None,
    }
}

fn make_host_and_models(home: &std::path::Path, picks: Option<Arc<dyn PermissionPicks>>) -> (Arc<AccountsStore>, ClaudeModels) {
    let paths = Arc::new(Paths::new(home.to_path_buf()));
    let dirs = InstanceDirs::new(&paths.data_dir(), DEFAULT_INSTANCE).expect("instance dirs");
    dirs.create().expect("create instance dirs");
    let accounts = Arc::new(AccountsStore::new(paths.clone(), droppen_accounts::login::Logins::stand_ins()));
    let quota = Arc::new(droppen_accounts::quota::QuotaCache::new(
        paths.clone(),
        droppen_accounts::login::Logins::stand_ins(),
    ));
    let host = droppen_provider::testing::host(
        paths.clone(),
        &dirs,
        accounts.clone(),
        quota,
        Duration::from_secs(60),
        Duration::from_millis(20),
        Duration::from_millis(20),
    );
    if let Some(picks) = picks {
        host.attach_picks(picks);
    }
    let models = ClaudeModels::new(paths, accounts.clone()).with_runs(host);
    (accounts, models)
}

fn all_five() -> Nullable<Vec<String>> {
    Nullable(Some(CLAUDE_EFFORTS.iter().map(|e| (*e).to_string()).collect()))
}

#[tokio::test]
async fn fallback_list_promotes_last_run_concrete_alias_and_haiku_models() {
    let home = tempfile::tempdir().expect("tempdir");
    let (accounts, _) = make_host_and_models(home.path(), None);

    let gw_concrete = accounts
        .create(
            "Gateway Concrete",
            AccountProvider::Claude,
            Credential::Env(vec![env_var("ANTHROPIC_API_KEY", "test-key-concrete")]),
        )
        .await
        .expect("gw concrete");
    let gw_alias = accounts
        .create(
            "Gateway Alias",
            AccountProvider::Claude,
            Credential::Env(vec![env_var("ANTHROPIC_API_KEY", "test-key-alias")]),
        )
        .await
        .expect("gw alias");
    let gw_haiku = accounts
        .create(
            "Gateway Haiku",
            AccountProvider::Claude,
            Credential::Env(vec![env_var("ANTHROPIC_API_KEY", "test-key-haiku")]),
        )
        .await
        .expect("gw haiku");

    let picks = StubPicks::from_pairs([
        (gw_concrete.id.clone(), Ok(Some("claude-opus-5-6".to_string()))),
        (gw_alias.id.clone(), Ok(Some("opus".to_string()))),
        (gw_haiku.id.clone(), Ok(Some("claude-haiku-4-5".to_string()))),
    ]);
    let (_accounts, models) = make_host_and_models(home.path(), Some(picks));

    // Concrete model: prepended with label=None, 5-rung effort ladder, source stays Fallback.
    let list = models.list(&claude_query(Some(&gw_concrete.id))).await.expect("list");
    assert_eq!(list.source, ModelListSource::Fallback);
    let ids: Vec<&str> = list.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["claude-opus-5-6", "fable", "opus", "sonnet", "haiku"]);
    assert_eq!(list.models[0].label, Nullable(None));
    assert_eq!(list.models[0].efforts, all_five());
    assert_eq!(list.models[0].default_effort, Nullable(Some("medium".to_string())));

    // Alias: moved to index 0 without duplication, keeping its existing label.
    let list = models.list(&claude_query(Some(&gw_alias.id))).await.expect("list");
    assert_eq!(list.source, ModelListSource::Fallback);
    let ids: Vec<&str> = list.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["opus", "fable", "sonnet", "haiku"]);
    assert_eq!(list.models[0].label, Nullable(Some("opus (latest)".to_string())));

    // Haiku concrete model: prepended with empty effort ladder and no default effort.
    let list = models.list(&claude_query(Some(&gw_haiku.id))).await.expect("list");
    assert_eq!(list.source, ModelListSource::Fallback);
    let ids: Vec<&str> = list.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["claude-haiku-4-5", "fable", "opus", "sonnet", "haiku"]);
    assert_eq!(list.models[0].label, Nullable(None));
    assert_eq!(list.models[0].efforts, Nullable(Some(Vec::new())));
    assert_eq!(list.models[0].default_effort, Nullable(None));

    // ids() used by account rotation must NOT include the promoted model.
    assert_eq!(models.ids(Some(&gw_concrete.id)).await, vec!["fable", "opus", "sonnet", "haiku"]);
    assert_eq!(models.ids(Some(&gw_alias.id)).await, vec!["fable", "opus", "sonnet", "haiku"]);
}

#[tokio::test]
async fn never_run_account_uses_cached_local_list_concrete_first_without_spawning() {
    let home = tempfile::tempdir().expect("tempdir");
    let (accounts, models) = make_host_and_models(home.path(), Some(StubPicks::from_pairs([])));
    let gw = accounts
        .create(
            "Fresh Gateway",
            AccountProvider::Claude,
            Credential::Env(vec![env_var("ANTHROPIC_API_KEY", "test-key")]),
        )
        .await
        .expect("fresh gw");

    // Cold local cache: returns default fallback order immediately without spawning a CLI.
    let cold = models.list(&claude_query(Some(&gw.id))).await.expect("cold list");
    assert_eq!(cold.source, ModelListSource::Fallback);
    let cold_ids: Vec<&str> = cold.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(cold_ids, vec!["fable", "opus", "sonnet", "haiku"]);

    // Seed local cache (`None` config dir) as a prior probe would: first entry is alias + concrete label.
    models.cache.seed_for_test(
        None,
        Some(vec![
            ModelInfo {
                id: "opus[1m]".to_string(),
                label: Nullable(Some("claude-opus-5[1m]".to_string())),
                efforts: all_five(),
                default_effort: Nullable(Some("medium".to_string())),
            },
            ModelInfo {
                id: "sonnet".to_string(),
                label: Nullable(Some("claude-sonnet-5".to_string())),
                efforts: all_five(),
                default_effort: Nullable(Some("medium".to_string())),
            },
        ]),
    );

    let warm = models.list(&claude_query(Some(&gw.id))).await.expect("warm list");
    assert_eq!(warm.source, ModelListSource::Fallback);
    let warm_ids: Vec<&str> = warm.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(warm_ids, vec!["claude-opus-5[1m]", "fable", "opus", "sonnet", "haiku"]);
    assert_eq!(warm.models[0].label, Nullable(None));
    assert_eq!(warm.models[0].efforts, all_five());
    assert_eq!(warm.models[0].default_effort, Nullable(Some("medium".to_string())));

    // ids() still returns the raw fallback aliases only.
    assert_eq!(models.ids(Some(&gw.id)).await, vec!["fable", "opus", "sonnet", "haiku"]);
}

#[tokio::test]
async fn cache_account_env_and_unnamed_queries_are_completely_unchanged() {
    let home = tempfile::tempdir().expect("tempdir");
    let (accounts, _) = make_host_and_models(home.path(), None);

    let gw_env = accounts
        .create(
            "Env With Model",
            AccountProvider::Claude,
            Credential::Env(vec![env_var("ANTHROPIC_API_KEY", "test-key"), env_var("ANTHROPIC_MODEL", "glm-5")]),
        )
        .await
        .expect("env with model");
    let local_account = accounts.create("Local", AccountProvider::Claude, Credential::Local).await.expect("local");

    let picks = StubPicks::from_pairs([
        (gw_env.id.clone(), Ok(Some("claude-sonnet-5".to_string()))),
        (local_account.id.clone(), Ok(Some("claude-haiku-4-5".to_string()))),
    ]);
    let (_accounts, models) = make_host_and_models(home.path(), Some(picks));

    // Seed local cache so both unnamed and Local account return ModelListSource::Cache.
    let cached_rows = vec![
        ModelInfo {
            id: "opus".to_string(),
            label: Nullable(Some("claude-opus-5-6".to_string())),
            efforts: all_five(),
            default_effort: Nullable(Some("medium".to_string())),
        },
        ModelInfo {
            id: "sonnet".to_string(),
            label: Nullable(Some("claude-sonnet-5".to_string())),
            efforts: all_five(),
            default_effort: Nullable(Some("medium".to_string())),
        },
    ];
    models.cache.seed_for_test(None, Some(cached_rows));

    // AccountEnv is untouched even if picks recorded another model.
    let env_list = models.list(&claude_query(Some(&gw_env.id))).await.expect("env list");
    assert_eq!(env_list.source, ModelListSource::AccountEnv);
    let env_ids: Vec<&str> = env_list.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(env_ids, vec!["glm-5", "fable", "opus", "sonnet", "haiku"]);

    // Cache is untouched even if picks recorded another model.
    let cache_list = models.list(&claude_query(Some(&local_account.id))).await.expect("cache list");
    assert_eq!(cache_list.source, ModelListSource::Cache);
    let cache_ids: Vec<&str> = cache_list.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(cache_ids, vec!["opus", "sonnet"]);

    // Unnamed (None and empty string) queries with failed local cache stay untouched Fallback.
    let empty_home = tempfile::tempdir().expect("tempdir");
    let (_acc2, cold_models) = make_host_and_models(
        empty_home.path(),
        Some(StubPicks::from_pairs([("".to_string(), Ok(Some("claude-opus-5-6".to_string())))])),
    );
    // Mark local cache as probed-with-failure so it doesn't spawn `claude`.
    cold_models.cache.seed_for_test(None, None);
    for q in [claude_query(None), claude_query(Some("")), claude_query(Some("   "))] {
        let res = cold_models.list(&q).await.expect("unnamed list");
        assert_eq!(res.source, ModelListSource::Fallback);
        let ids: Vec<&str> = res.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["fable", "opus", "sonnet", "haiku"]);
    }
}

#[tokio::test]
async fn two_gateways_stay_isolated_and_invalid_or_failing_lookups_keep_default_fallback() {
    let home = tempfile::tempdir().expect("tempdir");
    let (accounts, _) = make_host_and_models(home.path(), None);

    let gw_a = accounts
        .create("GW A", AccountProvider::Claude, Credential::Env(vec![env_var("ANTHROPIC_API_KEY", "test-key-a")]))
        .await
        .expect("gw a");
    let gw_b = accounts
        .create("GW B", AccountProvider::Claude, Credential::Env(vec![env_var("ANTHROPIC_API_KEY", "test-key-b")]))
        .await
        .expect("gw b");
    let gw_err = accounts
        .create(
            "GW Err",
            AccountProvider::Claude,
            Credential::Env(vec![env_var("ANTHROPIC_API_KEY", "test-key-err")]),
        )
        .await
        .expect("gw err");

    let picks = StubPicks::from_pairs([
        (gw_a.id.clone(), Ok(Some("claude-opus-5-6".to_string()))),
        (gw_b.id.clone(), Ok(Some("claude-sonnet-5".to_string()))),
        (gw_err.id.clone(), Err(LastModelLookupError)),
    ]);
    let (_accounts, models) = make_host_and_models(home.path(), Some(picks));

    // Seed local cache to prove lookup error returns the original fallback list (never falls through).
    models.cache.seed_for_test(
        None,
        Some(vec![ModelInfo {
            id: "opus".to_string(),
            label: Nullable(Some("claude-opus-5-6".to_string())),
            efforts: all_five(),
            default_effort: Nullable(Some("medium".to_string())),
        }]),
    );

    let list_a = models.list(&claude_query(Some(&gw_a.id))).await.expect("gw a");
    assert_eq!(list_a.models[0].id, "claude-opus-5-6");

    let list_b = models.list(&claude_query(Some(&gw_b.id))).await.expect("gw b");
    assert_eq!(list_b.models[0].id, "claude-sonnet-5");

    // Lookup error returns the original fallback list unchanged.
    let list_err = models.list(&claude_query(Some(&gw_err.id))).await.expect("gw err");
    assert_eq!(list_err.source, ModelListSource::Fallback);
    let err_ids: Vec<&str> = list_err.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(err_ids, vec!["fable", "opus", "sonnet", "haiku"]);

    // Invalid model id is ignored (never inserted into the list).
    let home2 = tempfile::tempdir().expect("tempdir");
    let (acc2, _) = make_host_and_models(home2.path(), None);
    let gw_bad_only = acc2
        .create(
            "GW Bad Only",
            AccountProvider::Claude,
            Credential::Env(vec![env_var("ANTHROPIC_API_KEY", "k")]),
        )
        .await
        .expect("gw bad only");
    let (_acc2, models_cold) = make_host_and_models(
        home2.path(),
        Some(StubPicks::from_pairs([(
            gw_bad_only.id.clone(),
            Ok(Some("--dangerously-skip-permissions".to_string())),
        )])),
    );
    let list_bad = models_cold.list(&claude_query(Some(&gw_bad_only.id))).await.expect("gw bad");
    let bad_ids: Vec<&str> = list_bad.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(bad_ids, vec!["fable", "opus", "sonnet", "haiku"]);
    assert!(!bad_ids.iter().any(|id| id.starts_with('-')));
}
