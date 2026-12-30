//! How a claude resident is started: its command line, the environment and
//! the account it runs under, for a send, a start and a rotation.

use std::path::Path;
use std::sync::Arc;

use crate::claude_roots;
use crate::resident;
use crate::sessions::claude;
use droppen_accounts::store::{AccountKind, AccountProvider};
use droppen_base::process_env::{claude_env, claude_env_bare, clean_env_bare, Env};
use droppen_instance::paths::{ClaudeRoot, Paths};
use droppen_provider::common::{new_uuid, session_workdir, CHAT_SYSTEM_PROMPT};
use droppen_provider::{require_provider, AccountChoice, InjectError, Placement, SendOptions, SendTo, Sent, SpawnGate, StartAt};
use droppen_sessions::context::{context_window, ModelIdExt, LARGE_CONTEXT_WINDOW};
use droppen_sessions::Source;

/// The instant-chat settings: the persona, and no tools at all.
///
/// A chat's images are delivered as base64 image blocks in the stream-json
/// user line, and its text files are inlined into the prompt, so nothing has
/// to be read from disk by the model. `--disallowedTools *` is the only safe
/// answer: a Read tool would be bounded by the user's own CLI settings (allow
/// rules, `defaultMode`), not by this server's uploads directory. The variadic
/// flag comes last in [`claude_resident_flags`] so it cannot swallow the flag
/// after it.
fn claude_chat_flags() -> Vec<String> {
    vec![
        "--system-prompt".into(),
        CHAT_SYSTEM_PROMPT.into(),
        "--disallowedTools".into(),
        "*".into(),
    ]
}

/// The tools a resident is started without, whatever else it is given.
///
/// The plan-mode pair, because of what `--permission-prompt-tool stdio` does to
/// them: `EnterPlanMode` runs without asking anyone, and the only way back out
/// is `ExitPlanMode`, which is a permission prompt — and every permission
/// prompt a resident raises is refused (see [`droppen_provider::questions`]). A model that
/// entered plan mode would be shut in it, read-only, for the rest of the
/// session. Without the prompt tool the CLI never offered either of them to a
/// `-p` process, so nothing is lost by saying so.
const RESIDENT_DISALLOWED_TOOLS: [&str; 2] = ["EnterPlanMode", "ExitPlanMode"];

/// Helper for legacy path-suffix tests.
#[cfg(test)]
pub(super) fn with_claude_attachments(text: &str, options: &SendOptions) -> String {
    droppen_provider::claude_prompt(text, &options.images, &options.files)
}

/// The prompt a claude run's next user line starts from, and the upload paths
/// that travel beside it.
///
/// Both sessions and chats keep the queued prompt text clean (the user's own
/// words, with no baked-in attachment suffix) and carry the upload paths to
/// the driver, which resolves them at delivery into native image / PDF
/// document blocks (with path-suffix fallback in sessions for oversized or
/// non-PDF files, and UTF-8 inline blocks in chats).
fn claude_prompt_and_attachments(text: &str, options: &SendOptions) -> (String, Vec<String>, Vec<String>) {
    (text.to_string(), options.images.clone(), options.files.clone())
}

/// The settings half of a resident's command line: everything after the
/// session selector, and nothing that varies per message.
///
/// Two things changed with the resident model, and both are visible here. The
/// prompt is gone — it goes in over stdin as stream-json, which is what lets one
/// process take message after message — and with it the `--` guard, because
/// with no positional argument left there is nothing for a variadic flag to
/// swallow. The variadic flags are still last for the same reason they were
/// before: `--add-dir` and `--disallowedTools` would otherwise eat whatever
/// followed them.
///
/// Everything on this line is fixed for the process' whole life, which is what
/// [`resident::Fingerprint`] exists to compare: a message wanting a different
/// model needs a different process, not a different argument.
fn claude_resident_flags(paths: &Paths, options: &SendOptions) -> Vec<String> {
    let mut args = setting_flags(options.model.as_deref(), options.effort.as_deref(), options.permission.as_deref());
    // Where claude sends what it would otherwise have asked a terminal: back
    // down the stream, as a `control_request` the driver answers. This is what
    // makes `AskUserQuestion` exist at all for a `-p` process — and it routes
    // every other permission prompt the same way, each of which the driver
    // refuses exactly as `--permission-mode` used to. See [`droppen_provider::questions`].
    args.extend(["--permission-prompt-tool".to_string(), "stdio".to_string()]);
    // One `--disallowedTools`, not two: it is variadic, so it goes last, and a
    // chat's `*` already covers the plan tools. Chats have no tools at all so
    // they do not need `--add-dir <uploads>`; sessions keep it up front so any
    // fallback non-PDF/oversized attachment never requires a respawn.
    if options.chat {
        args.extend(claude_chat_flags());
    } else {
        args.extend(["--add-dir".into(), paths.uploads_dir().to_string_lossy().into_owned()]);
        args.push("--disallowedTools".into());
        args.extend(RESIDENT_DISALLOWED_TOOLS.iter().map(|tool| (*tool).to_string()));
    }
    args
}

/// `--model`, `--effort` and `--permission-mode`, for the ones that are set.
///
/// The head of every resident's command line, and nothing after them depends
/// on them — which is what lets [`with_open_settings_from`] put the missing
/// ones in front of a line that was built without them.
fn setting_flags(model: Option<&str>, effort: Option<&str>, permission: Option<&str>) -> Vec<String> {
    let mut args = Vec::new();
    for (flag, value) in [("--model", model), ("--effort", effort), ("--permission-mode", permission)] {
        if let Some(value) = value {
            args.extend([flag.to_string(), value.to_string()]);
        }
    }
    args
}

/// `recipe`, with every setting its message left open taken from `live`, the
/// process the recipe is about to replace.
///
/// A send that names no model, effort or permission mode asks for the session
/// as it runs ([`resident::Fingerprint::satisfied_by`]), and while the process
/// lives that is honoured by simply delivering to it. A replacement is a new
/// command line, though — an account rotation, a recovery, a restart for some
/// other setting — and building it from such a message's recipe alone started
/// claude with none of those flags: the CLI's own defaults. For the permission
/// mode that is `default`, which asks about every command `auto` would have let
/// through. The message that did it in practice was a cross-session one from
/// the agent bus, which names no settings at all: it became the first recipe a
/// re-attached driver held, and the next account rotation copied its argv.
///
/// The settings the message did name are kept, and so is everything else it
/// carries — the login, the environment, the working directory. A chat takes
/// no permission mode from anything; one that differs from `live` in being a
/// chat at all is a different kind of process, and nothing is taken.
pub(super) fn with_open_settings_from(recipe: &resident::Recipe, live: &resident::Fingerprint) -> resident::Recipe {
    let asked = &recipe.fingerprint;
    if asked.chat != live.chat {
        return recipe.clone();
    }
    let open = |asked: &Option<String>, running: &Option<String>| match asked {
        Some(_) => None,
        None => running.clone(),
    };
    let model = open(&asked.model, &live.model);
    let effort = open(&asked.effort, &live.effort);
    let permission = if asked.chat { None } else { open(&asked.permission, &live.permission) };
    let mut args = setting_flags(model.as_deref(), effort.as_deref(), permission.as_deref());
    if args.is_empty() {
        return recipe.clone();
    }
    args.extend(recipe.args.iter().cloned());
    resident::Recipe {
        args,
        env: recipe.env.clone(),
        workdir: recipe.workdir.clone(),
        fingerprint: resident::Fingerprint {
            model: asked.model.clone().or(model),
            effort: asked.effort.clone().or(effort),
            permission: asked.permission.clone().or(permission),
            ..asked.clone()
        },
    }
}

/// `recipe`, started in permission mode `mode` instead: its
/// `--permission-mode` replaced, or put in among the settings at the head of
/// the line ([`setting_flags`]) when it was started without one, and its
/// fingerprint to match.
///
/// What a recovery respawns from once the process has switched mode in place
/// ([`super::permission_switch`]): the line it was started with names the old
/// mode, or none — which is the CLI's `default`, not the mode now in force.
pub(super) fn with_permission_mode(recipe: &resident::Recipe, mode: &str) -> resident::Recipe {
    let mut args = recipe.args.clone();
    let flag = args.iter().position(|arg| arg == "--permission-mode");
    match flag.and_then(|at| args.get_mut(at + 1)) {
        Some(value) => *value = mode.to_string(),
        None => {
            let mut at = 0;
            while matches!(args.get(at).map(String::as_str), Some("--model" | "--effort")) {
                at += 2;
            }
            let at = at.min(args.len());
            args.splice(at..at, ["--permission-mode".to_string(), mode.to_string()]);
        }
    }
    resident::Recipe {
        args,
        env: recipe.env.clone(),
        workdir: recipe.workdir.clone(),
        fingerprint: resident::Fingerprint {
            permission: Some(mode.to_string()),
            ..recipe.fingerprint.clone()
        },
    }
}

/// `recipe` with `--permission-mode` stripped so a continuation resolves the latest stored pick.
pub(super) fn without_permission_mode(recipe: &resident::Recipe) -> resident::Recipe {
    let mut args = Vec::with_capacity(recipe.args.len());
    let mut iter = recipe.args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--permission-mode" {
            let _ = iter.next();
        } else if !arg.starts_with("--permission-mode=") {
            args.push(arg.clone());
        }
    }
    resident::Recipe {
        args,
        env: recipe.env.clone(),
        workdir: recipe.workdir.clone(),
        fingerprint: resident::Fingerprint { permission: None, ..recipe.fingerprint.clone() },
    }
}

/// Insert `--mcp-config <path>` ahead of `--permission-prompt-tool` so the
/// variadic `--mcp-config` option stops before later flags and never collides
/// with `--disallowedTools`.
pub(super) fn insert_mcp_config_arg(args: &mut Vec<String>, path: &Path) {
    let pair = ["--mcp-config".to_string(), path.to_string_lossy().into_owned()];
    if let Some(pos) = args.iter().position(|a| a == "--permission-prompt-tool" || a == "--disallowedTools") {
        args.splice(pos..pos, pair);
    } else {
        args.extend(pair);
    }
}

/// The variable the CLI's own compaction threshold is set through.
const AUTO_COMPACT_WINDOW_ENV: &str = droppen_accounts::store::CLAUDE_AUTO_COMPACT_WINDOW_ENV;

/// The variable an account declares the gateway's real window with.
const MAX_CONTEXT_TOKENS_ENV: &str = droppen_accounts::store::CLAUDE_MAX_CONTEXT_TOKENS_ENV;

/// The variable an account uses to pin the default Claude model directly.
const MODEL_ENV: &str = "ANTHROPIC_MODEL";

/// The model variables an account maps the aliases to. The alias maps the CLI
/// asked for never appear here — `--model opus` names whatever this says.
const MAPPED_MODEL_ENV: [&str; 3] = [
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
];

/// Anthropic's official API host. An `ANTHROPIC_BASE_URL` pointing directly at
/// this host is not a third-party gateway and never triggers gateway fallback
/// compaction injection.
const OFFICIAL_ANTHROPIC_HOST: &str = "api.anthropic.com";

/// Official Claude Code tier aliases and generation prefixes.
///
/// Matched only as an exact identifier or `<tier>-*` prefix after stripping
/// trailing `[1m]` opt-in markers, so third-party gateway models whose names
/// merely embed a tier word (for example `glm-haiku-fast[1m]`) are not
/// misclassified as official Claude models.
const OFFICIAL_CLAUDE_TIERS: [&str; 5] = ["opus", "sonnet", "haiku", "fable", "mythos"];

/// Parse a positive integer `CLAUDE_CODE_MAX_CONTEXT_TOKENS` declaration from `env`.
fn declared_max_context_tokens(env: &Env) -> Option<u64> {
    env.get(MAX_CONTEXT_TOKENS_ENV)
        .and_then(|declared| declared.trim().parse::<u64>().ok())
        .filter(|declared| *declared > 0)
}

/// Whether `raw` points directly at Anthropic's official API host
/// (`api.anthropic.com`), ignoring scheme, userinfo, port, trailing DNS root
/// dot, path, query, fragment, and ASCII case.
fn is_official_anthropic_base_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let without_scheme = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    let authority = without_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if host_port.starts_with('[') {
        host_port
    } else {
        host_port.split_once(':').map_or(host_port, |(h, _)| h)
    };
    host.trim_end_matches('.').eq_ignore_ascii_case(OFFICIAL_ANTHROPIC_HOST)
}

/// Whether `env` targets a third-party endpoint through `ANTHROPIC_BASE_URL`.
///
/// Unset, empty/whitespace-only, and direct `api.anthropic.com` URLs all return
/// `false`.
fn has_third_party_base_url(env: &Env) -> bool {
    env.get(crate::login::CLAUDE_BASE_URL_ENV)
        .map(|url| url.trim())
        .filter(|url| !url.is_empty())
        .is_some_and(|url| !is_official_anthropic_base_url(url))
}

/// Whether `model` identifies an official Claude model or built-in CLI alias.
///
/// Exact rules (case-insensitive, after trimming whitespace and stripping any
/// trailing `[1m]` suffixes):
///
/// 1. Direct Anthropic ids: exact `"claude"` or prefix `"claude-"` (e.g.
///    `claude-opus-4-8[1m]`, `claude-sonnet-4-6[1m]`, `claude-opus-5`,
///    `claude-fable-5`, `claude-mythos-5`, `claude-opus-4-8@20260401`).
/// 2. Router / proxy / Vertex paths whose final `/`-separated segment is
///    `"claude"` or starts with `"claude-"` (e.g.
///    `anthropic/claude-opus-4-8[1m]`,
///    `publishers/anthropic/models/claude-sonnet-4-6[1m]`).
/// 3. AWS Bedrock ids starting with `"anthropic.claude-"` or containing
///    `".anthropic.claude-"` (e.g. `anthropic.claude-opus-4-6-v1`,
///    `us.anthropic.claude-sonnet-4-6-v1:0[1m]`).
/// 4. Built-in Claude Code aliases and generation shorthands: `"opusplan"`, or
///    `opus`, `sonnet`, `haiku`, `fable`, `mythos` as an exact name or
///    `<tier>-*` prefix (e.g. `opus[1m]`, `fable`, `mythos`, `opus-5`).
///
/// Any other identifier (such as `deepseek-v4.1-flash[1m]`,
/// `synthetic-gateway-model[1m]`, or `glm-haiku-fast[1m]`) is treated as a
/// non-official model.
fn is_official_claude_model(model: &str) -> bool {
    let bare = model.trim().without_long_context_marker().trim().to_ascii_lowercase();
    if bare.is_empty() {
        return false;
    }
    if bare == "claude" || bare.starts_with("claude-") {
        return true;
    }
    if let Some((_, tail)) = bare.rsplit_once('/') {
        if tail == "claude" || tail.starts_with("claude-") {
            return true;
        }
    }
    if bare.starts_with("anthropic.claude-") || bare.contains(".anthropic.claude-") {
        return true;
    }
    if bare == "opusplan" {
        return true;
    }
    OFFICIAL_CLAUDE_TIERS
        .iter()
        .any(|tier| bare == *tier || bare.strip_prefix(tier).is_some_and(|rest| rest.starts_with('-')))
}

/// Whether `asked`, `ANTHROPIC_MODEL`, or any `ANTHROPIC_DEFAULT_*_MODEL`
/// mapping names a non-official 1M long-context model.
fn has_third_party_long_context_model(env: &Env, asked: Option<&str>) -> bool {
    std::iter::once(asked)
        .chain(std::iter::once(env.get(MODEL_ENV).map(String::as_str)))
        .chain(MAPPED_MODEL_ENV.iter().map(|key| env.get(*key).map(String::as_str)))
        .flatten()
        .any(|model| context_window(Some(model)) == LARGE_CONTEXT_WINDOW && !is_official_claude_model(model))
}

/// Give the CLI an explicit compaction window only for third-party gateways
/// that need it, leaving official Claude sessions on the CLI's own defaults.
///
/// Claude Code survives a full window two ways: compact before the request, or
/// let the API refuse it as "Prompt is too long" and compact reactively. It
/// only does the first for a model it trusts. For an unknown model asked for
/// its long-context variant on a third-party gateway — `deepseek-v4.1-flash[1m]`
/// is the case that failed — the window it resolved counts as its own guess
/// (`source: "auto"`), so the threshold check is skipped and the session waits
/// for a refusal whose wording a non-Anthropic gateway never matches.
///
/// Setting `CLAUDE_CODE_AUTO_COMPACT_WINDOW` in the environment outranks
/// `/autocompact`, `settings.json`, and the CLI's built-in 400K default, so it
/// must **not** be injected for OAuth accounts, local logins, direct official
/// API-key accounts, or reverse proxies serving official Claude models.
///
/// Injection happens only when `CLAUDE_CODE_AUTO_COMPACT_WINDOW` is not already
/// present (from the account's `autoCompactWindow` setting or its env block)
/// and either:
///
/// 1. `env` explicitly declares a positive integer
///    `CLAUDE_CODE_MAX_CONTEXT_TOKENS` (injected verbatim); or
/// 2. `env` sets a non-official `ANTHROPIC_BASE_URL` **and** a candidate model
///    (`asked`, `ANTHROPIC_MODEL`, or `ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU}_MODEL`)
///    is a non-official 1M model (injected as `1000000`).
pub(super) fn enforce_auto_compaction(env: &mut Env, asked: Option<&str>) {
    if env.contains_key(AUTO_COMPACT_WINDOW_ENV) {
        return;
    }
    if let Some(declared) = declared_max_context_tokens(env) {
        env.insert(AUTO_COMPACT_WINDOW_ENV.to_string(), declared.to_string());
        return;
    }
    if has_third_party_base_url(env) && has_third_party_long_context_model(env, asked) {
        env.insert(AUTO_COMPACT_WINDOW_ENV.to_string(), LARGE_CONTEXT_WINDOW.to_string());
    }
}

/// Everything a resident spawn needs, resolved against one send.
///
/// Assembled on the send path rather than in the driver because this is where
/// the account store, the uploads directory and the session's own working
/// directory are reachable; the driver only ever compares it and hands it to
/// [`droppen_provider::shim::spawn_via_shim`].
pub(super) fn claude_recipe(paths: &Paths, cwd: Option<&str>, options: &SendOptions, env: Env, login: ClaudeLogin) -> resident::Recipe {
    resident::Recipe {
        args: claude_resident_flags(paths, options),
        env,
        workdir: Some(session_workdir(paths, cwd)),
        fingerprint: resident::Fingerprint {
            model: options.model.clone(),
            // A send asks for a model; only the CLI can say what it will call
            // it. See [`resident::Fingerprint::resolved`].
            resolved: None,
            effort: options.effort.clone(),
            permission: options.permission.clone(),
            account: login.account,
            credential: login.credential,
            compact_window: login.compact_window,
            chat: options.chat,
            uploads: !options.chat,
            questions: true,
        },
    }
}

/// Which login a claude spawn runs under, in the parts a resident is compared
/// by.
///
/// The id alone was the whole answer until an env account was edited under a
/// running process: the id says who is billed, and says nothing about what is
/// actually in the environment. So the credential is named too — by its hash,
/// which is the most the store will say about one — and a send that resolves to
/// the same account holding a *different* credential no longer looks like the
/// same login. See [`resident::Fingerprint::credential`]. The account's
/// auto-compact window is the same kind of thing, read once by the CLI at
/// start: see [`resident::Fingerprint::compact_window`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ClaudeLogin {
    /// The account whose credential is in the environment; `None` is the
    /// root's own login.
    account: Option<String>,
    /// The hash of the credential that account held when this was resolved.
    credential: Option<String>,
    /// The auto-compact window that account's launch puts in the environment.
    compact_window: Option<u64>,
}

// ------------------------------------------------------------ account resolution

impl super::ClaudeCodeRuns {
    /// The environment a spawn against this instance's own Claude root runs with.
    ///
    /// Two independent pieces:
    ///
    /// * **the root.** Every session this server owns lives in
    ///   `<data>/instances/<name>/claude`, so every spawn against one is pointed
    ///   there. That is what makes the session resumable *here* and nowhere else.
    /// * **the token**, only when an account was chosen. Without one the spawn uses
    ///   whatever login the root itself holds — which is exactly what an adopted
    ///   session, or an instance the user logged into directly, needs.
    ///
    /// A `.credentials.json` in the root is only worth a warning in the token case.
    /// Older CLIs let file credentials outrank the environment, which is why this
    /// used to refuse; claude 2.1.266 was checked on 2026-09-23 with a bogus file
    /// next to a valid `CLAUDE_CODE_OAUTH_TOKEN` and used the environment, and the
    /// `ANTHROPIC_AUTH_TOKEN` / `ANTHROPIC_API_KEY` tracks sit ahead of the file as
    /// well. Refusing would only make the root's own login (which no-account
    /// sessions need) and account sessions mutually exclusive.
    async fn owned_claude_env(&self, account_id: Option<&str>) -> Result<Env, InjectError> {
        let dir = claude_roots::ClaudeRoots::of(&self.host.paths)
            .ensure_managed()
            .await
            .map_err(|error| InjectError::Internal(format!("cannot create this instance's Claude root: {error}")))?;
        let mut vars = vec![("CLAUDE_CONFIG_DIR".to_string(), dir.to_string_lossy().into_owned())];
        if let Some(account_id) = account_id {
            if let Some(path) = claude_roots::ClaudeRoots::of(&self.host.paths).managed_file_credentials().await {
                tracing::warn!(
                    path = %path.display(),
                    account = account_id,
                    "the managed root holds file credentials; the account token in the environment takes precedence on current CLIs"
                );
            }
            let launch = self.host.accounts.account_env(account_id).await?;
            // A codex key in `ANTHROPIC_API_KEY` would be a 401 under a label that
            // says otherwise; refuse it here, where the account is still nameable.
            require_provider(&launch, AccountProvider::Claude)?;
            vars.extend(launch.env);
        }
        Ok(claude_env(vars))
    }

    /// The environment for a Claude `Local` account: uses the user's own
    /// `~/.claude` (never sets `CLAUDE_CONFIG_DIR`) while merging non-root
    /// launch variables such as `CLAUDE_CODE_AUTO_COMPACT_WINDOW`.
    async fn local_claude_env(&self, account_id: &str) -> Result<Env, InjectError> {
        let launch = self.host.accounts.account_env(account_id).await?;
        require_provider(&launch, AccountProvider::Claude)?;
        Ok(claude_env(launch.env.into_iter().filter(|(key, _)| key != "CLAUDE_CONFIG_DIR")))
    }
}

/// A spawn environment with one account's variables swapped for another's.
///
/// Everything else in `env` — the Claude root, the `rh-notify` decoration, the
/// `PATH` it was started with — is what the session already runs with and is
/// kept exactly. Each of `old`'s variables goes; where the server's own
/// environment would have supplied one of those names had no account set it,
/// that value comes back (`inherited`, which never answers for the harness
/// variables [`claude_env`] strips). Then `new`'s go in on top — the same
/// "account last" order [`super::ClaudeCodeRuns::owned_claude_env`] builds in.
///
/// Known limitation: `old` is the old account's block as stored *now*. A key
/// deleted from that block after the process started (say `ANTHROPIC_BASE_URL`)
/// is not in `old`, so its stale value survives into the new environment.
fn swap_account_env(env: &Env, old: &[(String, String)], new: &[(String, String)], inherited: impl Fn(&str) -> Option<String>) -> Env {
    let mut env = env.clone();
    for (key, _) in old {
        match inherited(key) {
            Some(value) => env.insert(key.clone(), value),
            None => env.remove(key),
        };
    }
    for (key, value) in new {
        env.insert(key.clone(), value.clone());
    }
    env
}

/// What the server's own environment gives a spawn under `key`, after the strip
/// [`claude_env`] makes.
fn inherited_var(key: &str) -> Option<String> {
    clean_env_bare().remove(key)
}

impl super::ClaudeCodeRuns {
    /// Which login a resume runs under.
    ///
    /// A session is this server's own when its transcript sits in the root this
    /// instance owns, or when it is already bound to an account — the binding is
    /// written before the first spawn, so it is authoritative even before the CLI
    /// has created the transcript.
    ///
    /// A session that is *not* this server's own reaches here only from a caller
    /// that has already checked (the send route refuses it with `external_session`),
    /// so the local-login branch survives for the account-mismatch report and for
    /// anything internal that drives a session directly.
    /// The account is returned beside the environment because a resident is
    /// fingerprinted by it: two messages billed to different logins cannot share a
    /// process, and the resolution — binding, explicit choice, default — happens
    /// only here.
    async fn resume_claude_env(&self, id: &str, options: &SendOptions) -> Result<(Env, ClaudeLogin), InjectError> {
        let found = claude::find_claude_session(&self.host.paths, id).await;
        let bound = self.host.accounts.session_account_id_for(id, AccountProvider::Claude).await;
        let bound_account = match bound.as_deref() {
            Some(acc_id) => self.host.accounts.get(acc_id).await,
            None => None,
        };
        let bound_is_local = bound_account.as_ref().is_some_and(|a| a.kind == AccountKind::Local);
        let owned = match found.map(|f| f.root) {
            Some(ClaudeRoot::Managed) => true,
            Some(ClaudeRoot::Local) => false,
            None => bound.is_some() && !bound_is_local,
        };

        if !owned {
            match &options.account {
                AccountChoice::Account(chosen) | AccountChoice::Rule(chosen) => {
                    let chosen_account = self.host.accounts.get(chosen).await;
                    if let Some(account) = &chosen_account {
                        if account.provider != AccountProvider::Claude {
                            return Err(InjectError::ProviderMismatch {
                                account: account.provider,
                                wanted: AccountProvider::Claude,
                            });
                        }
                        if account.kind == AccountKind::Local {
                            let env = self.local_claude_env(chosen).await?;
                            if Some(chosen.as_str()) != bound.as_deref() {
                                self.host.accounts.bind_session_account(id, Some(chosen), AccountProvider::Claude).await?;
                            }
                            let login = self.login_of(Some(chosen.clone())).await;
                            return Ok((env, login));
                        }
                    }
                    return Err(InjectError::LocalSessionAccount);
                }
                AccountChoice::Local => {
                    if let Some(local_id) = self.host.accounts.local_account_id(AccountProvider::Claude) {
                        let env = self.local_claude_env(&local_id).await?;
                        if Some(local_id.as_str()) != bound.as_deref() {
                            self.host
                                .accounts
                                .bind_session_account(id, Some(&local_id), AccountProvider::Claude)
                                .await?;
                        }
                        let login = self.login_of(Some(local_id)).await;
                        return Ok((env, login));
                    }
                    return Ok((claude_env_bare(), ClaudeLogin::default()));
                }
                AccountChoice::Unset => {
                    if bound_is_local {
                        if let Some(bound_id) = bound {
                            let env = self.local_claude_env(&bound_id).await?;
                            let login = self.login_of(Some(bound_id)).await;
                            return Ok((env, login));
                        }
                    }
                    // Lazily bind legacy unbound local-root sessions onto the
                    // Claude Local account so rests, quota readings, and
                    // `auto_compact_window` flow through the flattened account.
                    if let Some(local_id) = self.host.accounts.local_account_id(AccountProvider::Claude) {
                        let env = self.local_claude_env(&local_id).await?;
                        self.host
                            .accounts
                            .bind_session_account(id, Some(&local_id), AccountProvider::Claude)
                            .await?;
                        let login = self.login_of(Some(local_id)).await;
                        return Ok((env, login));
                    }
                    return Ok((claude_env_bare(), ClaudeLogin::default()));
                }
            }
        }

        // `accountId: null` means "no account token", which for an owned session is
        // the root's own login rather than the user's `~/.claude`; absent means
        // "whatever this session is already bound to".
        let account_id = match &options.account {
            AccountChoice::Local => None,
            // Only a new start carries a rule's account; on a resume it is a name.
            AccountChoice::Account(chosen) | AccountChoice::Rule(chosen) => {
                if self.host.accounts.get(chosen).await.is_some_and(|a| a.kind == AccountKind::Local) {
                    return Err(InjectError::LocalSessionAccount);
                }
                Some(chosen.clone())
            }
            AccountChoice::Unset => bound.clone(),
        };
        let env = self.owned_claude_env(account_id.as_deref()).await?;
        if let Some(chosen) = options.account.named() {
            if Some(chosen) != bound.as_deref() {
                self.host.accounts.bind_session_account(id, Some(chosen), AccountProvider::Claude).await?;
                // Somebody's choice: nothing moves it ahead of a limit for a while.
                self.host.accounts.rotation_log().note_hand_binding(id, droppen_accounts::rest::now_ms());
            }
        }
        let login = self.login_of(account_id).await;
        Ok((env, login))
    }
}

impl super::ClaudeCodeRuns {
    /// Give a claude spawn the means to notify its user, when there is a channel.
    ///
    /// Claude only, for now, and the reason is the skill rather than the program:
    /// `rh-notify` would work perfectly well on a `codex exec` command line, but
    /// nothing would ever tell codex that it exists — skills are a Claude Code
    /// mechanism, and a `codex` thread's id is not even known until after the spawn
    /// that would have carried the token. See [`droppen_provider::SpawnDecoration`].
    ///
    /// Deliberately infallible. A session that cannot notify is a session; a session
    /// that would not start because a notification channel could not be set up is a
    /// bug with a very unhappy user attached.
    async fn notify_decorate(&self, id: &str, env: &mut Env) {
        self.decoration.decorate(Source::Claude, id, env).await;
    }
}

impl super::ClaudeCodeRuns {
    /// Hand a message to claude for an existing session.
    pub(super) async fn claude_send(self: &Arc<Self>, gate: &SpawnGate, to: SendTo<'_>) -> Result<Sent, InjectError> {
        let SendTo { id, cwd, text, options } = to;
        // Resolved before anything is built: an unusable account must not spawn.
        let (mut env, login) = self.resume_claude_env(id, options).await?;
        self.notify_decorate(id, &mut env).await;
        // Build both recipes before taking `SpawnGate`:
        // - `live_recipe` leaves open settings unset so a running resident keeps
        //   the settings it already runs under (`with_open_settings_from`).
        // - `cold_recipe` fills open settings from `options.picks` so a send that
        //   ends up starting a fresh resident under the gate — including when a
        //   live resident exits while this send is waiting on the gate or before
        //   recording the message — never falls back to claude's own defaults.
        let starting = options.starting();
        let cold_recipe = claude_recipe(&self.host.paths, cwd, &starting, env.clone(), login.clone());
        let live_recipe = claude_recipe(&self.host.paths, cwd, options, env, login);
        // A session's attachments reach claude as paths in the prompt, which
        // travels over stdin; a chat's reach the driver as paths beside it and
        // become content blocks at delivery.
        let (prompt, images, files) = claude_prompt_and_attachments(text, options);
        let delivery = self
            .deliver_with_cold(
                gate,
                id,
                super::Outbound {
                    text: &prompt,
                    images,
                    files,
                    qid: options.message_id.clone(),
                    placement: options.placement(),
                },
                live_recipe,
                cold_recipe,
            )
            .await?;
        Ok(Sent {
            queued: delivery.queued,
            position: delivery.position,
            interrupted: delivery.interrupted,
        })
    }

    /// Start a brand-new claude session in `cwd` and resolve once its id is known.
    pub(super) async fn claude_start(self: &Arc<Self>, gate: &SpawnGate, at: StartAt<'_>) -> Result<String, InjectError> {
        let StartAt { cwd, text, options } = at;
        let id = new_uuid();
        let chosen = self.host.resolve_account(AccountProvider::Claude, options, None).await?;
        let chosen_is_local = match chosen.as_deref() {
            Some(account_id) => self
                .host
                .accounts
                .get(account_id)
                .await
                .is_some_and(|account| account.kind == AccountKind::Local),
            None => true,
        };
        let mut env = match (&chosen, chosen_is_local) {
            (Some(account_id), false) => {
                let env = self.owned_claude_env(Some(account_id)).await?;
                // Bound before the spawn: a crash mid-launch must not leave a
                // managed session nobody can resume.
                self.host
                    .accounts
                    .bind_session_account(&id, Some(account_id), AccountProvider::Claude)
                    .await?;
                env
            }
            (Some(account_id), true) => {
                let env = self.local_claude_env(account_id).await?;
                self.host
                    .accounts
                    .bind_session_account(&id, Some(account_id), AccountProvider::Claude)
                    .await?;
                // Local-login sessions write into `~/.claude/projects`; record
                // ownership before the spawn so resume knows this instance made it.
                if let Err(error) = crate::sessions::claude::ClaudeCodeSessions.record_owned(&self.host.paths, &id).await {
                    tracing::error!(session = %id, %error, "cannot record this claude session as ours; it will list as external");
                }
                env
            }
            (None, _) => {
                if let Err(error) = crate::sessions::claude::ClaudeCodeSessions.record_owned(&self.host.paths, &id).await {
                    tracing::error!(session = %id, %error, "cannot record this claude session as ours; it will list as external");
                }
                claude_env_bare()
            }
        };
        // Unlike a resume, a new session waits for the launch: there is no
        // session yet for a failure to be reported against. The resident's own
        // spawn is what is awaited — the id is ours either way, because a
        // session with no transcript is started with `--session-id`.
        self.notify_decorate(&id, &mut env).await;
        let login = self.login_of(chosen).await;
        let recipe = claude_recipe(&self.host.paths, Some(cwd), options, env, login);
        let (prompt, images, files) = claude_prompt_and_attachments(text, options);
        // A brand-new session's first message: nothing is ahead of it.
        self.deliver(
            gate,
            &id,
            super::Outbound {
                text: &prompt,
                images,
                files,
                qid: options.message_id.clone(),
                placement: Placement::default(),
            },
            recipe,
        )
        .await?;
        Ok(id)
    }
}

impl super::ClaudeCodeRuns {
    /// `recipe`, rebuilt to bill `to` instead of `from`.
    ///
    /// The command line and the working directory are the session's and stay as
    /// they are; the environment has `from`'s variables swapped for `to`'s (see
    /// [`swap_account_env`]) and the fingerprint names `to` and the credential
    /// it holds now, so the process this recipe starts is the one a message for
    /// `to` fits. A recipe that was not `from`'s to begin with, or a `from` the
    /// store no longer holds, is rebuilt from scratch the way the send path
    /// builds one instead.
    pub(super) async fn retarget_recipe(
        &self,
        session: &str,
        recipe: &resident::Recipe,
        from: &str,
        to: &str,
    ) -> Result<resident::Recipe, InjectError> {
        // Hard guard: never mid-session rotate onto or off a Claude `Local`
        // account (its transcript lives in `~/.claude`, not the managed root).
        if self.host.accounts.get(from).await.is_some_and(|a| a.kind == AccountKind::Local)
            || self.host.accounts.get(to).await.is_some_and(|a| a.kind == AccountKind::Local)
        {
            return Err(InjectError::LocalSessionAccount);
        }
        let new = self.host.accounts.account_env(to).await?;
        require_provider(&new, AccountProvider::Claude)?;
        let old = match recipe.fingerprint.account.as_deref() {
            Some(account) if account == from => self.host.accounts.account_env(from).await.ok(),
            _ => None,
        };
        let env = match old {
            Some(old) => {
                // The window too, when this process was started with one of
                // `from`'s: one cleared since is not in `from`'s launch any
                // more, and would otherwise outlive the account it came with.
                let mut old_vars = old.env;
                if recipe.fingerprint.compact_window.is_some() && !old_vars.iter().any(|(key, _)| key == AUTO_COMPACT_WINDOW_ENV) {
                    old_vars.push((AUTO_COMPACT_WINDOW_ENV.to_string(), String::new()));
                }
                swap_account_env(&recipe.env, &old_vars, &new.env, inherited_var)
            }
            None => self.account_spawn_env(session, to).await?,
        };
        let login = self.login_of(Some(to.to_string())).await;
        let mut fingerprint = recipe.fingerprint.clone();
        fingerprint.account = login.account;
        fingerprint.credential = login.credential;
        fingerprint.compact_window = login.compact_window;
        fingerprint.resolved = None;
        Ok(resident::Recipe {
            args: recipe.args.clone(),
            env,
            workdir: recipe.workdir.clone(),
            fingerprint,
        })
    }

    /// A recipe for a session's process under `account`, from the settings it
    /// was running with, for a driver that was never handed one: a resident
    /// inherited across a restart that no message has described yet. Built the
    /// way the send path builds one — see [`claude_recipe`].
    pub(super) async fn recipe_from_settings(
        &self,
        session: &str,
        live: &resident::Fingerprint,
        cwd: Option<&str>,
        account: &str,
    ) -> Result<resident::Recipe, InjectError> {
        let options = SendOptions {
            model: live.model.clone(),
            effort: live.effort.clone(),
            permission: live.permission.clone(),
            chat: live.chat,
            ..SendOptions::default()
        };
        let env = self.account_spawn_env(session, account).await?;
        let login = self.login_of(Some(account.to_string())).await;
        Ok(claude_recipe(&self.host.paths, cwd, &options, env, login))
    }

    /// The whole environment a spawn of `session` under `account` gets, built
    /// from nothing: the managed root, the account, the `rh-notify` decoration.
    async fn account_spawn_env(&self, session: &str, account: &str) -> Result<Env, InjectError> {
        let mut env = self.owned_claude_env(Some(account)).await?;
        self.notify_decorate(session, &mut env).await;
        Ok(env)
    }

    /// That account, plus a name for the credential it holds right now and
    /// the auto-compact window its launch sets.
    ///
    /// Read here rather than carried out of [`super::ClaudeCodeRuns::owned_claude_env`] because it is
    /// wanted on the path that does not build an environment at all — a local-login
    /// send — and because the store is the only thing that may answer it.
    async fn login_of(&self, account: Option<String>) -> ClaudeLogin {
        let (credential, compact_window) = match account.as_deref() {
            Some(id) => (
                self.host.accounts.credential_hash(id).await,
                self.host.accounts.auto_compact_window(id).await,
            ),
            None => (None, None),
        };
        ClaudeLogin {
            account,
            credential,
            compact_window,
        }
    }
}

#[cfg(test)]
mod tests;
