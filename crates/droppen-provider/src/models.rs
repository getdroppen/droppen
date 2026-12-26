//! The models each local CLI can be asked for.
//!
//! Every CLI is asked in its own way, because each answers in its own way: Codex
//! publishes a cache file (`codex::models`), Claude Code answers over its control
//! protocol (`claude_code::models`), and an ACP agent publishes a `model` option
//! (`acp::models`). So each provider answers [`Models`] for its own CLI, and the
//! route asks the provider of the source it is asked about.
//!
//! Claude's and Codex's lists degrade to a static guess rather than failing,
//! because an empty model picker is worse than a slightly stale one, and say
//! which of the two the caller is looking at.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, Schematic, State};
use serde::{Deserialize, Serialize};

use droppen_http::error::ApiError;
use droppen_http::extract::ApiQuery;
use droppen_http::openapi_ext::{Nullable, Optional};
use droppen_sessions::Source;


/// One model the local CLI can be asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    /// The id passed to the CLI.
    pub id: String,
    /// Human-facing name, when the CLI publishes one.
    pub label: Nullable<String>,
    /// Reasoning efforts the model accepts.
    pub efforts: Nullable<Vec<String>>,
    /// The effort used when the caller picks none.
    pub default_effort: Nullable<String>,
}

/// Where a model list came from.
///
/// On the wire so the picker can say so. A list the CLI itself published — read
/// out of its cache, or asked of it directly — describes the models this
/// account may actually run; the fallback is a static guess that exists only so
/// the picker is never empty, and one shown as if it were the other is how a
/// user ends up picking a model their CLI does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum ModelListSource {
    /// The CLI's own answer: its cache file, or its control protocol.
    Cache,
    /// The static list, because that cache was missing or unusable.
    Fallback,
    /// The account's own environment block said which model it runs.
    ///
    /// Not a guess, and that is the whole reason it is not [`Self::Fallback`]:
    /// an env account pointed at somebody's own endpoint carries
    /// `ANTHROPIC_MODEL`, and that variable *is* the model every session under
    /// that account will run. Badging it as a fallback would tell the user the
    /// one concrete id on the list is the least trustworthy thing on it.
    AccountEnv,
}

/// One permission/session mode an ACP agent publishes, or Turbo (`turbo`),
/// which an agent with a known skip-all-permissions flag is offered after its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct PermissionModeInfo {
    /// The id passed back to the agent when chosen.
    pub id: String,
    /// Human-facing label, when the agent publishes one that differs from `id`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub label: Optional<String>,
    /// What choosing it means, in a short sentence; absent when nothing says.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub description: Optional<String>,
    /// `true` when it drops the guard rails — every tool call goes ahead
    /// without a person seeing it — so a client draws it in its danger style,
    /// and adopts it for a session only when that session picked it. Absent
    /// for every other mode.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub dangerous: Optional<bool>,
}

/// Turbo, for an ACP session: its agent process runs with the agent's own
/// skip-all-permissions flag (Antigravity's `--dangerously-skip-permissions`),
/// on that session's process alone. Never a default, and never adopted for a
/// session that did not pick it: it is one of the modes that drop the guard rails.
pub const TURBO_PERMISSION: &str = "turbo";

/// Permission modes that drop the guard rails: every tool call goes ahead
/// without a person seeing it. Claude's `bypassPermissions`; Codex's
/// `full-access`, its `danger-full-access` spelling and `bypass-all`; the
/// `yolo` some ACP agents offer (Gemini CLI's); and Turbo.
pub const DANGEROUS_PERMISSIONS: [&str; 6] = ["bypassPermissions", "full-access", "danger-full-access", "bypass-all", "yolo", TURBO_PERMISSION];

/// Whether `permission` is one of [`DANGEROUS_PERMISSIONS`], in any case: an
/// agent's `YOLO` skips its checks as surely as `yolo` does.
pub fn is_dangerous_permission(permission: &str) -> bool {
    DANGEROUS_PERMISSIONS.iter().any(|dangerous| dangerous.eq_ignore_ascii_case(permission))
}

/// The `GET /api/models` response.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ModelList {
    /// Models currently known to the local CLI, freshest first.
    pub models: Vec<ModelInfo>,
    /// Whether `models` came from the CLI's cache or from the static fallback.
    pub source: ModelListSource,
    /// How many of an ACP agent's models are left out because their ids look
    /// like a credential, so a picker can say why its list is short or empty;
    /// absent when none are.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub hidden: Optional<u32>,
    /// Permission/session modes an ACP agent publishes, in the order offered;
    /// absent when the provider or agent publishes none.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub permissions: Optional<Vec<PermissionModeInfo>>,
    /// Default permission/session mode id, when `permissions` is present.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub default_permission: Optional<String>,
}

/// Query for `GET /api/models`.
#[derive(Debug, Clone, Deserialize, Serialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct ModelsQuery {
    /// Which CLI to list models for.
    pub source: Source,
    /// Which stored Claude account the list is for; absent or empty is the
    /// user's own login. Ignored by the codex lane, which has one config root.
    pub account_id: Option<String>,
    /// Which ACP agent the list is for, by id: required when `source` is
    /// `acp`, ignored otherwise.
    pub acp_agent: Option<String>,
}

/// What a model id spelled as a name may look like ([`ModelRule::NAMED`]).
///
/// A word-ish name, optionally followed by one bracketed variant tag — the
/// shape of `claude-opus-4-8[1m]`, which is how the CLI is asked for the
/// long-context variant of a model that has one. The tag is spelled out rather
/// than folded into the character class on purpose: the value is handed to a
/// CLI as a flag value, and a class permissive enough to hold a bracket
/// anywhere would also hold an unbalanced one. Alphanumerics only inside it, so
/// nothing a shell would read as special can ever get in even if a caller one
/// day builds a command line out of this instead of an argv.
///
/// The name itself is `[[:word:]]`, `.`, `:` and `-`. That POSIX class is the
/// ASCII `\w` the original pattern was reaching for by writing `(?-u:\w)`
/// *inside* a character class — where it is not a flag group at all: the `?-u`
/// in the middle of it reads as a **range**, `?`(0x3F) through `u`(0x75), and
/// that range quietly admitted `\`, `` ` ``, `^`, `@`, `(`, `)` and both
/// brackets. So brackets were already getting through, by accident and
/// unbalanced; this says what is meant instead.
pub const MODEL_PATTERN: &str = r"^[A-Za-z0-9][[:word:].:-]*(?:\[[A-Za-z0-9]+\])?$";

/// What a permission/session mode id may look like: starts with an ASCII letter
/// (never `-`, so it can never read as a CLI flag) and contains only ASCII
/// letters, digits, `_`, or `-`. Safe for CLI flags and ACP mode ids alike.
pub const PERMISSION_PATTERN: &str = r"^[A-Za-z][A-Za-z0-9_-]*$";

/// Whether `value` is a syntactically legal permission/session mode id: at most
/// 64 characters and matching [`PERMISSION_PATTERN`].
pub fn valid_permission(value: &str) -> bool {
    static PERMISSION_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    value.chars().count() <= 64
        && PERMISSION_RE
            .get_or_init(|| regex::Regex::new(PERMISSION_PATTERN).expect("valid permission pattern"))
            .is_match(value)
}

/// How a CLI's model ids are spelled, which every model id is held to before
/// it reaches the CLI: on the send routes, in the composer's choices and in a
/// scheduled task. The value becomes a CLI argument, so an unbounded `model`
/// could read as a flag rather than as a model name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelRule {
    /// The pattern a model id matches.
    pattern: &'static str,
    /// The longest a model id may be, in characters.
    max_len: usize,
}

impl ModelRule {
    /// A model id spelled as a name ([`MODEL_PATTERN`]), at most 100
    /// characters: the rule of a CLI that does not spell its ids its own way.
    pub const NAMED: ModelRule = ModelRule::new(MODEL_PATTERN, 100);

    /// The rule of a source no provider runs, which admits no model id.
    pub const NONE: ModelRule = ModelRule::new("", 0);

    /// Ids matching `pattern`, at most `max_len` characters long.
    pub const fn new(pattern: &'static str, max_len: usize) -> Self {
        Self { pattern, max_len }
    }

    /// Whether `model` is spelled the way this rule allows.
    pub fn admits(&self, model: &str) -> bool {
        if self.max_len == 0 || model.chars().count() > self.max_len {
            return false;
        }
        if self.pattern == MODEL_PATTERN {
            static NAMED_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
            return NAMED_RE
                .get_or_init(|| regex::Regex::new(MODEL_PATTERN).expect("valid model pattern"))
                .is_match(model);
        }
        static EXTRA_RE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<&'static str, regex::Regex>>> =
            std::sync::OnceLock::new();
        let cache = EXTRA_RE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
        let re = {
            let mut guard = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .entry(self.pattern)
                .or_insert_with(|| regex::Regex::new(self.pattern).expect("valid model pattern"))
                .clone()
        };
        re.is_match(model)
    }
}

/// Parse a standalone `/model <id>` command sent inside a Claude Code session.
///
/// Bare `/model` queries, multi-word prompts, and invalid model names return
/// `None`. Shared between the Claude resident driver (which persists the
/// switch) and the message send route (which avoids clobbering that switch
/// with a pre-switch composer `model` field).
pub fn parse_slash_model(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix("/model")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let arg = rest.trim();
    if arg.is_empty() || arg.contains(char::is_whitespace) {
        return None;
    }
    if !ModelRule::NAMED.admits(arg) {
        return None;
    }
    Some(arg)
}

/// What one CLI says about its models: the list a picker offers, the ids a
/// start is chosen against, and which efforts and permission modes it takes.
/// Each provider answers for its own CLI ([`crate::Provider::models`]).
pub trait Models: Send + Sync {
    /// The list `GET /api/models` serves for `query`, or why the query is
    /// refused, in the words of the route's `400`.
    fn list<'a>(&'a self, query: &'a ModelsQuery) -> BoxFuture<'a, Result<ModelList, String>>;

    /// The ids [`Models::list`] gives for one login, in its order: the same
    /// list a composer resolves its model against, so a model chosen from it on
    /// the server is one the composer shows (`GET /api/accounts/start`).
    /// `account_id` absent is the user's own login.
    fn ids<'a>(&'a self, _account_id: Option<&'a str>) -> BoxFuture<'a, Vec<String>> {
        Box::pin(std::future::ready(Vec::new()))
    }

    /// The efforts a CLI would actually accept, or `None` when nothing on this
    /// machine can say.
    ///
    /// Only `schedule` asks. The composer does not need it — a person
    /// picking from a list cannot pick something that is not in it — but a task that
    /// fires at three in the morning needs its flags checked at the moment somebody
    /// is *there to fix them*, and this is the only place that knows what each CLI
    /// takes.
    ///
    /// A CLI that cannot say answers `None`, and the caller accepts whatever it
    /// was given. That is the rule this module states about its lists: too many
    /// rungs offers one option the API will refuse, while too few silently hides
    /// the rung a new model was released for, and refusing to schedule a valid
    /// effort because this machine has never run a CLI would be the second kind
    /// of wrong.
    fn accepted_efforts<'a>(&'a self, _model: Option<&'a str>) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(std::future::ready(None))
    }

    /// Whether this CLI would take `permission` as the permission mode it is
    /// spawned with.
    fn permission_is_known(&self, _permission: &str) -> bool {
        false
    }

    /// Whether `permission` is a mode in which this CLI asks a person before
    /// every action. Such a mode may be one that [`Self::permission_is_known`]
    /// does not name: a schedule may not have it, as nobody is there to answer.
    fn permission_asks_every_time(&self, _permission: &str) -> bool {
        false
    }

    /// The permission mode a new session of the ACP agent that `query` names
    /// starts in when nobody picks one, as the agent says itself, asked now.
    /// `None` when it does not say or cannot be asked: no guess, which
    /// [`ModelList::default_permission`] may be.
    fn starting_permission<'a>(&'a self, _query: &'a ModelsQuery) -> BoxFuture<'a, Option<String>> {
        Box::pin(std::future::ready(None))
    }

    /// The model a stored account's own configuration names: what a session
    /// under it runs when nothing asks for another. `None` when the account
    /// names none, and for a CLI whose accounts cannot.
    fn account_model<'a>(&'a self, _account_id: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(std::future::ready(None))
    }

    /// The model and effort the session `id`, which `query` describes and
    /// which was just started with `model` and `effort`, runs on: asked once
    /// the start was accepted. A CLI that can say what the session itself
    /// reports does, and says it was confirmed; one that knows its own
    /// default names it where nothing was picked.
    ///
    /// A built-in CLI is handed exactly what was picked, and its default is
    /// its own or its account's: what was picked, as it was, unconfirmed.
    fn started_on<'a>(&'a self, _query: &'a ModelsQuery, _id: &'a str, model: Option<&'a str>, effort: Option<&'a str>) -> BoxFuture<'a, StartedOn> {
        Box::pin(std::future::ready(StartedOn::picked(model, effort)))
    }

    /// How this CLI's model ids are spelled.
    fn model_rule(&self) -> ModelRule {
        ModelRule::NAMED
    }
}

/// What a session runs on, as [`Models::started_on`] says it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartedOn {
    /// The model; `None` is its CLI's default, unnamed.
    pub model: Option<String>,
    /// The effort; `None` likewise, or none at all.
    pub effort: Option<String>,
    /// Whether the session itself reported both. Otherwise they are what was
    /// picked, with the CLI's own defaults where it knows them: what it is
    /// meant to run on, which it may yet refuse or move away from.
    pub confirmed: bool,
    /// Whether the session itself reported the model, at least: a CLI may
    /// name its model and not its effort (Claude Code's `system:init`).
    pub model_confirmed: bool,
}

impl StartedOn {
    /// What was picked, as it was, unconfirmed.
    pub fn picked(model: Option<&str>, effort: Option<&str>) -> Self {
        Self {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            confirmed: false,
            model_confirmed: false,
        }
    }

    /// What the session itself reported, model and effort both.
    pub fn reported(model: Option<String>, effort: Option<String>) -> Self {
        Self {
            model,
            effort,
            confirmed: true,
            model_confirmed: true,
        }
    }
}

/// What the model routes use of the server's state.
#[derive(Clone)]
pub struct ModelsState {
    /// Every CLI this server drives, each of which lists its own models.
    pub providers: Arc<crate::ProviderRegistry>,
}
droppen_http::substate!(ModelsState);

/// The models this machine's CLI publishes for `source`.
///
/// Claude's list is per *login*, so the caller names the account whose
/// credentials the run will use and gets that account's entitlements;
/// `accountId` absent is the user's own `~/.claude`. Each root's list is cached
/// for the process — asking costs a CLI startup — so only the first request
/// after a cold start or an expired reading waits for one.
#[api(
    id = "list_models",
    group = "models",
    summary = "List models",
    responses(200 = "Models the named login's CLI publishes, in the order it publishes them"),
    errors(400 = "An ACP list that names no usable agent")
)]
pub async fn list_models(State(state): State<ModelsState>, ApiQuery(query): ApiQuery<ModelsQuery>) -> Result<Json<ModelList>, ApiError> {
    // A source no provider runs has no list to offer.
    let models = state
        .providers
        .models(query.source)
        .ok_or_else(|| ApiError::bad_request(format!("no provider runs {} sessions", query.source)))?;
    models.list(&query).await.map(Json).map_err(ApiError::bad_request)
}

impl ModelsState {
    /// Register this subsystem's routes.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        ModelsState: FromRef<S>,
    {
        router.get("/api/models", list_models)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mode that skips an agent's checks is one however the agent spells
    /// its case; a mode that only looks like one is not.
    #[test]
    fn a_dangerous_mode_is_one_in_any_case() {
        for dangerous in ["yolo", "YOLO", "Yolo", "bypassPermissions", "BYPASSPERMISSIONS", "Full-Access", "danger-full-access", "bypass-all", "turbo", "Turbo"] {
            assert!(is_dangerous_permission(dangerous), "{dangerous}");
        }
        for safe in ["default", "auto", "accept-edits", "plan", "yolo-ish", "full", "bypass"] {
            assert!(!is_dangerous_permission(safe), "{safe}");
        }
    }

    #[test]
    fn parse_slash_model_accepts_only_standalone_valid_model_commands() {
        assert_eq!(parse_slash_model("/model haiku"), Some("haiku"));
        assert_eq!(parse_slash_model("  /model   claude-sonnet-4-6[1m]\n"), Some("claude-sonnet-4-6[1m]"));
        assert_eq!(parse_slash_model("/model"), None);
        assert_eq!(parse_slash_model("/model   "), None);
        assert_eq!(parse_slash_model("/models haiku"), None);
        assert_eq!(parse_slash_model("/model haiku please"), None);
        assert_eq!(parse_slash_model("/model --bad-flag"), None);
        assert_eq!(parse_slash_model("please run /model haiku"), None);
    }
}
