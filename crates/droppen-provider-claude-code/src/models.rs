//! Claude Code's model list, its effort ladders and its permission modes.
//!
//! Claude Code publishes no list on disk, but it will *answer* over its control
//! protocol ([`probe`]); a stored account's own block can name its model; and a
//! static list of the tier aliases is the guess when neither can be asked.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;

use droppen_accounts::store::{Account, AccountKind, AccountsStore};
use droppen_http::openapi_ext::Nullable;
use droppen_instance::paths::Paths;
use droppen_provider::models::{ModelInfo, ModelList, ModelListSource, ModelRule, Models, ModelsQuery, StartedOn};
use droppen_provider::RunHost;

pub mod probe;

#[cfg(test)]
mod fallback_tests;

pub use probe::ClaudeModelCache;

/// Everything `claude --effort` accepts; the CLI presents max as "ultracode".
const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// The ladder before `xhigh` was added between `high` and `max`.
const CLAUDE_EFFORTS_NO_XHIGH: [&str; 4] = ["low", "medium", "high", "max"];
/// The ladder of the first generation to take an effort at all.
const CLAUDE_EFFORTS_EARLY: [&str; 3] = ["low", "medium", "high"];
/// CLI aliases always resolve to the newest model of each tier.
const CLAUDE_ALIASES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];
/// What the CLI runs at when no effort is named.
const CLAUDE_DEFAULT_EFFORT: &str = "medium";

/// The variable a claude env block names its one model in.
const CLAUDE_MODEL_VAR: &str = "ANTHROPIC_MODEL";
/// The variable a claude env block names its default effort in.
const CLAUDE_EFFORT_VAR: &str = "CLAUDE_CODE_EFFORT_LEVEL";
/// Which alias each `ANTHROPIC_DEFAULT_*_MODEL` override renames.
///
/// `fable` has no override of its own: the CLI has no
/// `ANTHROPIC_DEFAULT_FABLE_MODEL`, so an account that remaps the other three
/// still sends `--model fable` through untouched.
const CLAUDE_ALIAS_VARS: [(&str, &str); 3] = [
    ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
    ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
    ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
];

/// Every variable of a claude block this module reads.
///
/// Named one by one because that is what [`droppen_accounts::store::AccountsStore::env_values`]
/// takes: the block also holds the credential, and the list of keys is the only
/// thing keeping it there.
const CLAUDE_MODEL_VARS: [&str; 5] = [
    CLAUDE_MODEL_VAR,
    CLAUDE_EFFORT_VAR,
    CLAUDE_ALIAS_VARS[0].1,
    CLAUDE_ALIAS_VARS[1].1,
    CLAUDE_ALIAS_VARS[2].1,
];

/// Which rungs of the effort ladder a Claude model actually accepts.
///
/// Not cosmetic: an effort a model does not take is refused by the API, so a
/// picker offering all five for every id is a way to build a message that
/// cannot be sent. Three shapes matter — the models that take none at all, the
/// generations that predate a rung, and everything else.
///
/// The aliases resolve here too, through the same substring test, because an
/// alias is the newest model of its tier: `haiku` takes no effort for the same
/// reason `claude-haiku-4-5` does not.
///
/// An id this does not recognise gets the full ladder. The set is open — the
/// list is built from ids a CLI has already run — and the failure modes are not
/// symmetric: too many rungs shows one option the API will refuse, while too
/// few silently hides the rung a new model was released for.
pub(crate) fn claude_efforts(model: &str) -> Vec<String> {
    let model = model.to_ascii_lowercase();
    let ladder: &[&str] = if model.contains("haiku") || model.contains("sonnet-4-5") {
        &[]
    } else if model.contains("opus-4-5") {
        &CLAUDE_EFFORTS_EARLY
    } else if model.contains("opus-4-6") || model.contains("sonnet-4-6") {
        &CLAUDE_EFFORTS_NO_XHIGH
    } else {
        &CLAUDE_EFFORTS
    };
    ladder.iter().map(|effort| (*effort).to_string()).collect()
}

/// The rung a block's `CLAUDE_CODE_EFFORT_LEVEL` names, as the CLI reads it:
/// any case, around any space. One it does not know is no rung — the CLI runs
/// at its own default.
fn named_effort(value: &str) -> Option<String> {
    let effort = value.trim().to_ascii_lowercase();
    CLAUDE_EFFORTS.contains(&effort.as_str()).then_some(effort)
}

/// One Claude model as the picker sees it: its ladder, and the rung it runs at
/// when the caller names none.
///
/// A model that takes no effort has no default either — reporting one would
/// describe a flag that cannot be passed.
fn claude_model(id: String, label: Option<String>) -> ModelInfo {
    let efforts = claude_efforts(&id);
    let default_effort = (!efforts.is_empty()).then(|| CLAUDE_DEFAULT_EFFORT.to_string());
    ModelInfo {
        id,
        label: Nullable(label),
        efforts: Nullable(Some(efforts)),
        default_effort: Nullable(default_effort),
    }
}

/// What the Claude list falls back to when the CLI cannot be asked.
///
/// The four tier aliases, labelled as the guess they are. Every one of them is
/// real — an alias always resolves to the newest model of its tier — but which
/// model that is today is exactly what this list cannot say, and the `(latest)`
/// is there so nobody reads it as a claim about a concrete id.
fn claude_fallback() -> Vec<ModelInfo> {
    CLAUDE_ALIASES
        .iter()
        .map(|id| claude_model((*id).to_string(), Some(format!("{id} (latest)"))))
        .collect()
}

/// What an env account's own block says it runs, when it says anything.
///
/// An account whose block sets `ANTHROPIC_BASE_URL` is not talking to
/// Anthropic, and nothing this machine can ask will list that endpoint's
/// models: there is no cache to read and no CLI login to probe. The block
/// itself is the only authority there is, and it is a good one — `ANTHROPIC_MODEL`
/// is the model every session under this account will run, and
/// `ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU}_MODEL` map the tier aliases to the
/// gateway's own model ids.
///
/// When `ANTHROPIC_MODEL` is set, the named model goes first and the four
/// aliases follow it (with remapped tiers showing `alias → target`). When only
/// tier overrides (`ANTHROPIC_DEFAULT_*_MODEL`) are set, those mapped tiers
/// become the account's list directly so unmapped tiers do not appear ahead of
/// them and `--model <alias>` routes through the block's mapping.
///
/// The whole ladder, whatever the id looks like for `ANTHROPIC_MODEL`.
/// [`claude_efforts`] reads Anthropic's own naming — a `-4-5` predates a rung,
/// a haiku takes none — and that reading says nothing about a model somebody
/// else named: a gateway is free to call its model `glm-haiku-fast`, and
/// silently hiding every effort from it would be the module's own stated worse
/// mistake. The account's `CLAUDE_CODE_EFFORT_LEVEL` is the default when it
/// names a rung that exists, because that is the rung this account's sessions
/// run at.
fn claude_env_models(vars: &BTreeMap<String, String>) -> Option<Vec<ModelInfo>> {
    let effort = vars
        .get(CLAUDE_EFFORT_VAR)
        .and_then(|effort| named_effort(effort))
        .unwrap_or_else(|| CLAUDE_DEFAULT_EFFORT.to_string());
    let mapped_alias = |id: &str| {
        CLAUDE_ALIAS_VARS
            .iter()
            .find(|(name, _)| *name == id)
            .and_then(|(_, var)| vars.get(*var))
            .map(|model| model.trim())
            .filter(|model| !model.is_empty())
    };
    if let Some(named) = vars.get(CLAUDE_MODEL_VAR).map(|model| model.trim()).filter(|model| !model.is_empty()) {
        let mut models = vec![ModelInfo {
            id: named.to_string(),
            label: Nullable(Some(named.to_string())),
            efforts: Nullable(Some(CLAUDE_EFFORTS.iter().map(|effort| (*effort).to_string()).collect())),
            default_effort: Nullable(Some(effort)),
        }];
        models.extend(claude_fallback().into_iter().map(|mut alias| {
            if let Some(mapped) = mapped_alias(&alias.id) {
                // The arrow rather than `(latest)`: this alias is not a guess at
                // Anthropic's newest model of a tier, it is a name the block has
                // already answered.
                alias.label = Nullable(Some(format!("{} → {mapped}", alias.id)));
            }
            alias
        }));
        return Some(models);
    }
    let mapped: Vec<ModelInfo> = CLAUDE_ALIAS_VARS
        .iter()
        .filter_map(|(alias, var)| {
            let target = vars.get(*var).map(|model| model.trim()).filter(|model| !model.is_empty())?;
            let mut info = claude_model((*alias).to_string(), Some(format!("{alias} → {target}")));
            if info.efforts.0.as_ref().is_some_and(|ladder| !ladder.is_empty()) {
                info.default_effort = Nullable(Some(effort.clone()));
            }
            Some(info)
        })
        .collect();
    (!mapped.is_empty()).then_some(mapped)
}

/// The directory an account's list can be asked of, when there is one.
///
/// The quota panel's rule, not a new one: only an OAuth account that has opted
/// into probing has a logged-in config root of its own — [`droppen_accounts::quota`] picks
/// the directories it probes on exactly this pair of conditions, and a model
/// list for a root the quota panel will not read would be a second rule.
/// An env account authenticates per request and has no root to ask; an account
/// with probing off has a directory with no login in it, and asking would
/// answer for nobody. Either way the honest answer is the fallback list.
fn probe_dir(accounts: &droppen_accounts::store::AccountsStore, account: &Account) -> Option<PathBuf> {
    if !account.usage_enabled || account.kind != AccountKind::OauthToken {
        return None;
    }
    // Refuses anything that is not a uuid, so a query string can never name a
    // directory of its own.
    accounts.usage_config_dir(&account.id).ok()
}

/// The `--permission-mode` / sandbox values remote-hand will spawn with.
///
/// Codex's are the CLI's own, asked of `droppen_provider_codex::app_server::codex_permission_flags`
/// so the two cannot drift: that function is what turns the value into `argv`,
/// and it already refuses what it does not know.
///
/// Claude's are a list, because there is no equivalent function to ask — the
/// server passes `--permission-mode` through and the CLI is the checker. The
/// cost of naming them here is that a mode a newer claude adds cannot be
/// scheduled until this list catches up; the benefit is that a typo in an
/// unattended task is caught by the person who typed it rather than by a CLI at
/// three in the morning. The composer also offers `default`, which this list
/// deliberately omits: an unattended scheduled task has nobody to answer
/// interactive prompts.
const CLAUDE_PERMISSIONS: [&str; 5] = ["acceptEdits", "auto", "plan", "dontAsk", "bypassPermissions"];

/// Whether `mode` is a Claude Code `--permission-mode` value Droppen
/// recognizes on a live session (including interactive `default`).
pub(crate) fn is_known_live_claude_permission(mode: &str) -> bool {
    mode == "default" || CLAUDE_PERMISSIONS.contains(&mode)
}

/// Claude Code's models, for [`Models`]: each login's list, asked of its
/// config root and cached for the process ([`ClaudeModelCache`]).
pub(crate) struct ClaudeModels {
    /// The lists Claude Code published, per config root.
    cache: Arc<ClaudeModelCache>,
    /// The stored accounts, whose roots or env blocks name a login's models.
    accounts: Arc<AccountsStore>,
    /// Where the residents' runs are journalled, the model each one's CLI
    /// named with them ([`ClaudeModels::with_runs`]).
    host: Option<Arc<RunHost>>,
}

/// How long a start waits for its CLI to name the model it runs
/// ([`Models::started_on`]): its `system:init`, which comes as it takes its
/// first message.
#[cfg(not(test))]
const NAMED_WAIT: Duration = Duration::from_secs(5);
#[cfg(test)]
const NAMED_WAIT: Duration = Duration::from_millis(500);

/// How long a fallback account lookup waits for an already in-flight local
/// model probe before giving up and returning the default fallback order.
#[cfg(not(test))]
const LOCAL_CACHE_WAIT: Duration = Duration::from_millis(500);
#[cfg(test)]
const LOCAL_CACHE_WAIT: Duration = Duration::from_millis(100);

/// Concrete sendable model id for a cached list entry: its resolved `label`
/// when that label is itself a valid model id, otherwise its `id`.
fn concrete_model_id(model: &ModelInfo) -> Option<&str> {
    model
        .label
        .0
        .as_deref()
        .map(str::trim)
        .filter(|id| ModelRule::NAMED.admits(id))
        .or_else(|| {
            let id = model.id.trim();
            ModelRule::NAMED.admits(id).then_some(id)
        })
}

/// Put `model` first in a Claude fallback list without duplicating aliases:
/// an existing alias entry moves to index 0, while a concrete id is prepended
/// with `label: None` and the effort ladder from [`claude_efforts`]. Invalid
/// model ids are ignored.
fn promote_fallback_model(mut models: Vec<ModelInfo>, model: &str) -> Vec<ModelInfo> {
    let model = model.trim();
    if !ModelRule::NAMED.admits(model) {
        return models;
    }
    if let Some(pos) = models.iter().position(|entry| entry.id == model) {
        if pos > 0 {
            let chosen = models.remove(pos);
            models.insert(0, chosen);
        }
        return models;
    }
    models.insert(0, claude_model(model.to_string(), None));
    models
}

impl ClaudeModels {
    /// The models of the logins in `accounts`, asked of Claude Code under `paths`.
    pub(crate) fn new(paths: Arc<Paths>, accounts: Arc<AccountsStore>) -> Self {
        Self {
            cache: Arc::new(ClaudeModelCache::new(paths)),
            accounts,
            host: None,
        }
    }

    /// These, with the runs `host` journals: what a started session's CLI
    /// named its model is read off them.
    pub(crate) fn with_runs(mut self, host: Arc<RunHost>) -> Self {
        self.host = Some(host);
        self
    }

    /// The effort a process of `model` runs at, started with `effort` under
    /// `account`: that one, else the account's own (`CLAUDE_CODE_EFFORT_LEVEL`,
    /// as the CLI reads it: [`named_effort`]), else none named (the CLI's own
    /// default). None for a model that takes no effort ([`claude_efforts`]).
    async fn effort_for(&self, model: Option<&str>, effort: Option<String>, account: Option<&str>) -> Option<String> {
        if model.is_some_and(|model| claude_efforts(model).is_empty()) {
            return None;
        }
        match (effort, account) {
            (Some(effort), _) => Some(effort),
            (None, Some(account)) => {
                let vars = self.accounts.env_values(account, &[CLAUDE_EFFORT_VAR]).await;
                vars.get(CLAUDE_EFFORT_VAR).and_then(|effort| named_effort(effort))
            }
            (None, None) => None,
        }
    }

    /// The Claude list for one login: the local one, or a stored account's.
    ///
    /// Three lanes, because the three kinds of login can be asked three different
    /// things. An OAuth account has a config root of its own and is *asked*. An env
    /// account has no root and usually no Anthropic behind it either, but it does
    /// have a block, and a block that names a model has answered the question — see
    /// [`claude_env_models`]. Everything else falls back.
    ///
    /// An account that cannot be asked is not an error — an unknown id, a deleted
    /// account, one with no `/usage` login of its own — because the caller is a
    /// picker and a picker must always have something to show. It gets the same
    /// alias list and the same [`ModelListSource::Fallback`] as any other probe
    /// failure, which the composer already marks as a guess.
    async fn login_models(&self, account_id: Option<&str>) -> (Vec<ModelInfo>, ModelListSource) {
        let Some(id) = account_id.map(str::trim).filter(|id| !id.is_empty()) else {
            return self.cache.models(None).await;
        };
        let accounts = &self.accounts;
        let Some(account) = accounts.get(id).await else {
            return (claude_fallback(), ModelListSource::Fallback);
        };
        if account.kind == AccountKind::Local {
            return self.cache.models(None).await;
        }
        if account.kind == AccountKind::Env {
            // A block that names no model says nothing, and gets the guess it is.
            return match claude_env_models(&accounts.env_values(id, &CLAUDE_MODEL_VARS).await) {
                Some(models) => (models, ModelListSource::AccountEnv),
                None => (claude_fallback(), ModelListSource::Fallback),
            };
        }
        let Some(dir) = probe_dir(accounts, &account) else {
            return (claude_fallback(), ModelListSource::Fallback);
        };
        self.cache.models(Some(&dir)).await
    }

    /// Reorder a named account's fallback list so the model it was most
    /// recently started with or picked for (or, if never started on this
    /// machine, the first concrete model from an already-cached local list)
    /// leads at index 0. Never spawns a new CLI probe and leaves the original
    /// fallback order untouched on lookup errors.
    async fn fallback_models_for_account(&self, models: Vec<ModelInfo>, account_id: &str) -> Vec<ModelInfo> {
        let last = match self.host.as_ref().and_then(|host| host.picks.get()) {
            Some(picks) => match picks.last_model(droppen_sessions::Source::Claude, account_id) {
                Ok(model) => model,
                Err(_) => {
                    tracing::warn!("cannot read last model for fallback list; keeping default order");
                    return models;
                }
            },
            None => None,
        };
        if let Some(model) = last.as_deref().map(str::trim).filter(|m| ModelRule::NAMED.admits(m)) {
            return promote_fallback_model(models, model);
        }
        if let Some(local) = self.cache.cached_models(None, LOCAL_CACHE_WAIT).await {
            if let Some(first) = local.first().and_then(concrete_model_id) {
                return promote_fallback_model(models, first);
            }
        }
        models
    }
}

impl Models for ClaudeModels {
    // Per *login*: the query names the account whose credentials the run will
    // use; absent is the user's own `~/.claude`.
    fn list<'a>(&'a self, query: &'a ModelsQuery) -> BoxFuture<'a, Result<ModelList, String>> {
        Box::pin(async move {
            let (mut models, source) = self.login_models(query.account_id.as_deref()).await;
            if source == ModelListSource::Fallback {
                if let Some(account_id) = query.account_id.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
                    models = self.fallback_models_for_account(models, account_id).await;
                }
            }
            Ok(ModelList {
                models,
                source,
                hidden: None.into(),
                permissions: None.into(),
                default_permission: None.into(),
            })
        })
    }

    fn ids<'a>(&'a self, account_id: Option<&'a str>) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move { self.login_models(account_id).await.0.into_iter().map(|model| model.id).collect() })
    }

    // A ladder per model, derived from the id ([`claude_efforts`]). A named
    // model is checked against its own rungs, so an `--effort max` on a haiku
    // is refused here rather than by the API at three in the morning; an
    // unnamed model gets the full ladder.
    fn accepted_efforts<'a>(&'a self, model: Option<&'a str>) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(std::future::ready(Some(claude_efforts(model.unwrap_or_default()))))
    }

    fn permission_is_known(&self, permission: &str) -> bool {
        CLAUDE_PERMISSIONS.contains(&permission)
    }

    fn permission_asks_every_time(&self, permission: &str) -> bool {
        permission == "default"
    }

    // An env account's `ANTHROPIC_MODEL`, the one [`claude_env_models`] puts
    // first: the CLI runs it whenever no `--model` says otherwise.
    fn account_model<'a>(&'a self, account_id: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let vars = self.accounts.env_values(account_id, &[CLAUDE_MODEL_VAR]).await;
            vars.get(CLAUDE_MODEL_VAR)
                .map(|model| model.trim())
                .filter(|model| !model.is_empty())
                .map(str::to_owned)
        })
    }

    // The model the CLI named the process' own in its `system:init` — an alias
    // resolved, an account's `ANTHROPIC_MODEL`, its own default — confirmed,
    // the model only: the CLI names no effort there. Else what was picked, and
    // the account's own model where none was, unconfirmed. The effort either
    // way is the one it was started with, else its account's own
    // (`CLAUDE_CODE_EFFORT_LEVEL`) — and none for a model that takes none,
    // which a `--effort` does not give one.
    fn started_on<'a>(&'a self, query: &'a ModelsQuery, id: &'a str, model: Option<&'a str>, effort: Option<&'a str>) -> BoxFuture<'a, StartedOn> {
        Box::pin(async move {
            let account = query.account_id.as_deref();
            let named = match &self.host {
                Some(host) => named_by_cli(host, id).await,
                None => None,
            };
            let model_confirmed = named.is_some();
            let (model, effort) = match named {
                Some((named, started_with)) => (Some(named), started_with),
                None => {
                    let model = match (model, account) {
                        (Some(model), _) => Some(model.to_owned()),
                        (None, Some(account)) => self.account_model(account).await,
                        (None, None) => None,
                    };
                    (model, effort.map(str::to_owned))
                }
            };
            let effort = self.effort_for(model.as_deref(), effort, account).await;
            StartedOn {
                model,
                effort,
                confirmed: false,
                model_confirmed,
            }
        })
    }
}

/// The model the resident of the session `id` runs, once its CLI named it
/// (`system:init`, [`crate::resident::Fingerprint::resolved`]), with the effort
/// it was started with: as its journal row says, waited for at most
/// [`NAMED_WAIT`]. `None` when it was not named by then, or its row went: the
/// process is gone. A row not written yet is waited for.
async fn named_by_cli(host: &RunHost, id: &str) -> Option<(String, Option<String>)> {
    let deadline = tokio::time::Instant::now() + NAMED_WAIT;
    let mut seen = false;
    loop {
        let live = host
            .journal
            .read()
            .into_iter()
            .filter(|run| run.source == droppen_sessions::Source::Claude && run.session_id == id)
            .find_map(|run| run.decode::<crate::resident::ClaudeRun>().ok())
            .map(|run| run.payload.fingerprint);
        match live {
            Some(Some(live)) if live.resolved.is_some() => return live.resolved.map(|model| (model, live.effort)),
            Some(_) => seen = true,
            None if seen => return None,
            None => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
mod tests;
