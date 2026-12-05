//! How a claude resident is started: its command line, the environment and
//! the account it runs under, for a send, a start and a rotation.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use droppen_accounts::store::AccountProvider;
use crate::claude_roots;
use droppen_provider::common::{new_uuid, session_workdir, CHAT_SYSTEM_PROMPT};
use crate::resident;
use droppen_provider::{require_provider, AccountChoice, InjectError, Placement, SendOptions, SendTo, Sent, SpawnGate, StartAt, StdioMcpServer};
use crate::sessions::claude;
use droppen_sessions::context::{context_window, LARGE_CONTEXT_WINDOW};
use droppen_sessions::Source;
use droppen_base::process_env::{claude_env, claude_env_bare, clean_env_bare, Env};
use droppen_instance::paths::{ClaudeRoot, Paths};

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

/// Insert `--mcp-config <path>` ahead of `--permission-prompt-tool` so the
/// variadic `--mcp-config` option stops before later flags and never collides
/// with `--disallowedTools`.
pub(super) fn insert_mcp_config_arg(args: &mut Vec<String>, path: &Path) {
    let pair = ["--mcp-config".to_string(), path.to_string_lossy().into_owned()];
    if let Some(pos) = args
        .iter()
        .position(|a| a == "--permission-prompt-tool" || a == "--disallowedTools")
    {
        args.splice(pos..pos, pair);
    } else {
        args.extend(pair);
    }
}

fn claude_mcp_config_json(servers: &[StdioMcpServer]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for server in servers {
        let mut env = serde_json::Map::new();
        for (k, v) in &server.env {
            env.insert(k.clone(), serde_json::Value::String(v.clone()));
        }
        map.insert(
            server.name.clone(),
            serde_json::json!({
                "command": server.command.to_string_lossy(),
                "args": server.args,
                "env": env,
            }),
        );
    }
    serde_json::json!({ "mcpServers": map })
}

/// The variable the CLI's own compaction threshold is set through.
const AUTO_COMPACT_WINDOW_ENV: &str = droppen_accounts::store::CLAUDE_AUTO_COMPACT_WINDOW_ENV;

/// The variable an account declares the gateway's real window with.
const MAX_CONTEXT_TOKENS_ENV: &str = droppen_accounts::store::CLAUDE_MAX_CONTEXT_TOKENS_ENV;

/// The model variables an account maps the aliases to. The alias maps the CLI
/// asked for never appear here — `--model opus` names whatever this says.
const MAPPED_MODEL_ENV: [&str; 3] = [
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
];

/// Give the CLI a window to compact against when the model is a `[1m]` opt-in.
///
/// Claude Code survives a full window two ways: compact before the request, or
/// let the API refuse it as "Prompt is too long" and compact reactively. It
/// only does the first for a model it trusts. For an unknown model asked for
/// its long-context variant — a gateway's `deepseek-v4.1-flash[1m]` is the case
/// that failed — the window it resolved counts as its own guess (`source:
/// "auto"`), so the threshold check is skipped and the session is supposed to
/// wait for the refusal.
///
/// That refusal is only read when its text *starts with* "Prompt is too long".
/// A gateway that words it like DeepSeek does — "API Error: 400 This model's
/// maximum context length is …" — never matches, so nothing reacts: the
/// conversation runs past the window, one token over the limit fails a turn,
/// and the compaction that follows fails with it because the summarising
/// request carries the same oversized conversation.
///
/// Naming the window turns the source into `env`, which *is* enforced. The
/// value is the window the account already declared for the gateway, falling
/// back to the long-context size; the CLI clamps it to the model's own window,
/// so overstating it costs nothing. A value the account set itself is kept:
/// one in its block, and the auto-compact window of its settings, which the
/// account's launch puts in the environment under the same name.
pub(super) fn enforce_auto_compaction(env: &mut Env, asked: Option<&str>) {
    if env.contains_key(AUTO_COMPACT_WINDOW_ENV) {
        return;
    }
    let asked_long_context = std::iter::once(asked)
        .chain(MAPPED_MODEL_ENV.iter().map(|key| env.get(*key).map(String::as_str)))
        .flatten()
        .any(|model| context_window(Some(model)) == LARGE_CONTEXT_WINDOW);
    if !asked_long_context {
        return;
    }
    let window = env
        .get(MAX_CONTEXT_TOKENS_ENV)
        .and_then(|declared| declared.trim().parse::<u64>().ok())
        .filter(|declared| *declared > 0)
        .unwrap_or(LARGE_CONTEXT_WINDOW);
    env.insert(AUTO_COMPACT_WINDOW_ENV.to_string(), window.to_string());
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
            // Never written by this build; read only to replace a resident the
            // intermediate Read-enabled build left behind.
            chat_reads: false,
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
        let dir = claude_roots::ClaudeRoots::of(&self.host.paths).ensure_managed()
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
        let bound = self.host.accounts.session_account_id(id).await;
        let owned = found.map(|f| f.root) == Some(ClaudeRoot::Managed) || bound.is_some();

        if !owned {
            // An explicit account on a session in the user's own root is a mistake
            // worth reporting; `accountId: null` on one is simply what it already does.
            if options.account.named().is_some() {
                return Err(InjectError::LocalSessionAccount);
            }
            return Ok((claude_env_bare(), ClaudeLogin::default()));
        }

        // `accountId: null` means "no account token", which for an owned session is
        // the root's own login rather than the user's `~/.claude`; absent means
        // "whatever this session is already bound to".
        let account_id = match &options.account {
            AccountChoice::Local => None,
            // Only a new start carries a rule's account; on a resume it is a name.
            AccountChoice::Account(id) | AccountChoice::Rule(id) => Some(id.clone()),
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

    /// Write a private (`0600`) `--mcp-config` file for a non-chat Claude
    /// resident keyed by `shim_id` when the server offers injected MCP servers
    /// (`droppen-agents`).
    ///
    /// Deliberately infallible like [`Self::notify_decorate`]: an MCP config
    /// write failure degrades peer messaging rather than blocking the session.
    pub(super) async fn claude_mcp_config(&self, id: &str, shim_id: &str, chat: bool) -> Option<PathBuf> {
        if chat {
            return None;
        }
        let servers = self.decoration.mcp_servers(Source::Claude, id).await;
        if servers.is_empty() {
            return None;
        }
        if let Err(error) = droppen_base::fsutil::ensure_private_dir(&self.mcp_configs_dir) {
            tracing::warn!(session = %id, %error, "cannot secure MCP config directory; skipping droppen-agents");
            return None;
        }
        let payload = serde_json::to_vec(&claude_mcp_config_json(&servers)).ok()?;
        let path = self.mcp_configs_dir.join(format!("claude-{shim_id}.json"));
        match droppen_base::fsutil::write_private_reporting_path(&path, &payload) {
            Ok(()) => Some(path),
            Err(error) => {
                tracing::warn!(session = %id, %error, "cannot write Claude --mcp-config file; skipping droppen-agents");
                None
            }
        }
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
                &prompt,
                images,
                files,
                live_recipe,
                cold_recipe,
                options.message_id.clone(),
                options.placement(),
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
        // The local-login default for a claude spawn; an account overwrites it
        // below with a managed environment, which carries the marker too.
        let mut env = claude_env_bare();
        let id = new_uuid();
        let chosen = match &options.account {
            // The configured default (moved off a rest), or — with none, and
            // the local login known to be signed out — an account in the pool:
            // a chat or a scheduled task started there would fail its first turn.
            AccountChoice::Unset if options.use_default_account => {
                self.host.start_account(AccountProvider::Claude, options.model.as_deref()).await
            }
            AccountChoice::Unset | AccountChoice::Local => None,
            AccountChoice::Account(id) => Some(id.clone()),
            AccountChoice::Rule(named) => self.host.rule_account(AccountProvider::Claude, named, options.model.as_deref()).await,
        };
        match &chosen {
            Some(account_id) => {
                env = self.owned_claude_env(Some(account_id)).await?;
                // Bound before the spawn: a crash mid-launch must not leave a
                // managed session nobody can resume.
                self
                    .host.accounts
                    .bind_session_account(&id, Some(account_id), AccountProvider::Claude)
                    .await?;
            }
            // The local login writes into the user's own `~/.claude`, so this
            // session's own directory will say it belongs to nobody. It belongs
            // to us: we just made it, and refusing to send the *second* message
            // to a session this server started would be absurd. Recorded before
            // the spawn, like the binding above and for the same reason.
            None => {
                if let Err(error) = crate::sessions::claude::ClaudeCodeSessions.record_owned(&self.host.paths, &id).await {
                    tracing::error!(session = %id, %error, "cannot record this claude session as ours; it will list as external");
                }
            }
        }
        // Unlike a resume, a new session waits for the launch: there is no
        // session yet for a failure to be reported against. The resident's own
        // spawn is what is awaited — the id is ours either way, because a
        // session with no transcript is started with `--session-id`.
        self.notify_decorate(&id, &mut env).await;
        let login = self.login_of(chosen).await;
        let recipe = claude_recipe(&self.host.paths, Some(cwd), options, env, login);
        let (prompt, images, files) = claude_prompt_and_attachments(text, options);
        // A brand-new session's first message: nothing is ahead of it.
        self.deliver(gate, &id, &prompt, images, files, recipe, options.message_id.clone(), Placement::default())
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
    pub(super) async fn retarget_recipe(&self, session: &str, recipe: &resident::Recipe, from: &str, to: &str) -> Result<resident::Recipe, InjectError> {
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
mod tests {
    use super::*;

    /// A rotation keeps everything a session's environment holds but the
    /// account: the old account's variables go (back to the server's own value
    /// where it has one), the new one's come in, the rest is untouched.
    #[test]
    fn swapping_accounts_changes_only_the_account_in_an_environment() {
        let pair = |key: &str, value: &str| (key.to_string(), value.to_string());
        let env: Env = [
            pair("PATH", "/session-bin:/usr/bin"),
            pair("CLAUDE_CONFIG_DIR", "/data/instances/default/claude"),
            pair("DROPPEN_NOTIFY_TOKEN", "minted-for-this-session"),
            pair("ANTHROPIC_AUTH_TOKEN", "relay-token"),
            pair("ANTHROPIC_BASE_URL", "https://relay.example"),
            pair("HTTPS_PROXY", "http://account-proxy"),
        ]
        .into_iter()
        .collect();
        let old = [
            pair("ANTHROPIC_AUTH_TOKEN", "relay-token"),
            pair("ANTHROPIC_BASE_URL", "https://relay.example"),
            pair("HTTPS_PROXY", "http://account-proxy"),
        ];
        let new = [pair("CLAUDE_CODE_OAUTH_TOKEN", "oauth-token")];
        let server = |key: &str| (key == "HTTPS_PROXY").then(|| "http://server-proxy".to_string());

        let swapped = swap_account_env(&env, &old, &new, server);
        let expected: Env = [
            pair("PATH", "/session-bin:/usr/bin"),
            pair("CLAUDE_CONFIG_DIR", "/data/instances/default/claude"),
            pair("DROPPEN_NOTIFY_TOKEN", "minted-for-this-session"),
            pair("HTTPS_PROXY", "http://server-proxy"),
            pair("CLAUDE_CODE_OAUTH_TOKEN", "oauth-token"),
        ]
        .into_iter()
        .collect();
        assert_eq!(swapped, expected);
    }

    fn options() -> SendOptions {
        SendOptions::default()
    }

    fn paths() -> Paths {
        Paths::new(std::path::PathBuf::from("/home/me"))
    }

    /// The prompt is no longer on the command line at all — it goes in over
    /// stdin — and what is left is exactly the settings a resident is pinned
    /// to. Both halves matter: a prompt that leaked back into argv would make
    /// every message a new process again, and a settings flag that went missing
    /// would silently run the turn under the wrong model.
    #[test]
    fn a_resident_carries_its_settings_and_never_the_prompt() {
        let mut options = options();
        options.model = Some("opus".into());
        options.effort = Some("high".into());
        options.permission = Some("acceptEdits".into());
        options.images = vec!["/uploads/a.png".into()];
        let args = claude_resident_flags(&paths(), &options);
        assert_eq!(
            args,
            [
                "--model",
                "opus",
                "--effort",
                "high",
                "--permission-mode",
                "acceptEdits",
                "--permission-prompt-tool",
                "stdio",
                "--add-dir",
                "/home/me/.local/share/remote-hand/uploads",
                "--disallowedTools",
                "EnterPlanMode",
                "ExitPlanMode",
            ]
        );
        assert!(!args.iter().any(|arg| arg == "--"), "nothing positional is left to guard");
        assert!(!args.iter().any(|arg| arg.contains("hello")), "the prompt goes over stdin");
        // And the attachment still reaches claude, through the prompt text the
        // driver writes rather than through a flag.
        assert!(with_claude_attachments("hello", &options).starts_with("hello\n\n[1 attached file(s)"));
    }

    /// A replacement takes what its message left open from the process it
    /// replaces, and keeps everything the message did say — the settings it
    /// named, its login, its environment and where it runs.
    #[test]
    fn a_replacement_takes_the_settings_its_message_left_open_from_the_running_process() {
        let login = ClaudeLogin {
            account: Some("acct-b".into()),
            credential: Some("hash-b".into()),
            compact_window: Some(500_000),
        };
        let env = env_of(&[("CLAUDE_CODE_OAUTH_TOKEN", "token-b")]);
        let live = resident::Fingerprint {
            model: Some("opus".into()),
            resolved: Some("claude-opus-5-5".into()),
            effort: Some("xhigh".into()),
            permission: Some("auto".into()),
            account: Some("acct-a".into()),
            ..Default::default()
        };

        // A cross-session message: no settings at all.
        let bus = claude_recipe(&paths(), Some("/work"), &options(), env.clone(), login.clone());
        let settled = with_open_settings_from(&bus, &live);
        assert_eq!(
            settled.args,
            claude_resident_flags(
                &paths(),
                &SendOptions {
                    model: Some("opus".into()),
                    effort: Some("xhigh".into()),
                    permission: Some("auto".into()),
                    ..options()
                }
            ),
            "exactly the line a send naming all three would have built"
        );
        assert_eq!(
            (settled.fingerprint.model.as_deref(), settled.fingerprint.effort.as_deref(), settled.fingerprint.permission.as_deref()),
            (Some("opus"), Some("xhigh"), Some("auto"))
        );
        assert_eq!(settled.fingerprint.resolved, None, "only the CLI can say what it calls the model");
        assert_eq!(settled.fingerprint.account.as_deref(), Some("acct-b"), "the message's login, not the old process'");
        assert_eq!(settled.fingerprint.credential.as_deref(), Some("hash-b"));
        assert_eq!(settled.fingerprint.compact_window, Some(500_000), "and the window it starts with");
        assert_eq!(settled.env, env);
        assert_eq!(settled.workdir, bus.workdir);

        // A message that named a setting keeps it; the rest still come along.
        let named = SendOptions {
            permission: Some("acceptEdits".into()),
            ..options()
        };
        let named = with_open_settings_from(&claude_recipe(&paths(), None, &named, Env::new(), ClaudeLogin::default()), &live);
        assert_eq!(named.fingerprint.permission.as_deref(), Some("acceptEdits"));
        assert_eq!(named.fingerprint.model.as_deref(), Some("opus"));
        assert_eq!(named.args.iter().filter(|arg| *arg == "--permission-mode").count(), 1, "{:?}", named.args);

        // Nothing open, nothing to take: the recipe is the one it was.
        let full = SendOptions {
            model: Some("sonnet".into()),
            effort: Some("low".into()),
            permission: Some("plan".into()),
            ..options()
        };
        let full = claude_recipe(&paths(), None, &full, Env::new(), ClaudeLogin::default());
        let kept = with_open_settings_from(&full, &live);
        assert_eq!((kept.args, kept.fingerprint), (full.args, full.fingerprint));

        // A chat takes no permission mode from anything.
        let chat_live = resident::Fingerprint {
            chat: true,
            permission: None,
            ..live.clone()
        };
        let chat = claude_recipe(&paths(), None, &SendOptions { chat: true, ..options() }, Env::new(), ClaudeLogin::default());
        let chat = with_open_settings_from(&chat, &chat_live);
        assert_eq!(chat.fingerprint.permission, None);
        assert!(!chat.args.contains(&"--permission-mode".to_string()), "{:?}", chat.args);
        assert_eq!(chat.fingerprint.model.as_deref(), Some("opus"));
    }

    /// Both chats and sessions keep queued prompt text clean (no baked-in
    /// upload suffix) and carry upload paths to delivery time.
    #[test]
    fn a_chat_prompt_names_no_upload_path() {
        let attached = SendOptions {
            chat: true,
            images: vec!["/uploads/a.png".into()],
            files: vec!["/uploads/a.txt".into()],
            ..options()
        };
        let (prompt, images, files) = claude_prompt_and_attachments("look", &attached);
        assert_eq!(prompt, "look");
        assert!(!prompt.contains("/uploads"), "no path for the model to read: {prompt}");
        assert_eq!(images, ["/uploads/a.png"]);
        assert_eq!(files, ["/uploads/a.txt"]);

        let session = SendOptions {
            images: vec!["/uploads/a.png".into()],
            files: vec!["/uploads/a.txt".into()],
            ..options()
        };
        let (prompt, images, files) = claude_prompt_and_attachments("look", &session);
        assert_eq!(prompt, "look");
        assert!(!prompt.contains("/uploads"), "session queued prompt stays clean until delivery");
        assert_eq!(images, ["/uploads/a.png"]);
        assert_eq!(files, ["/uploads/a.txt"]);
    }

    #[test]
    fn chat_flags_replace_the_persona_and_disable_every_tool() {
        let mut options = options();
        options.chat = true;
        let args = claude_resident_flags(&paths(), &options);
        assert!(args.contains(&"--disallowedTools".to_string()));
        assert_eq!(args.iter().filter(|a| *a == "*").count(), 1);
        assert!(!args.contains(&"--tools".to_string()), "a chat never gets a tool list: {args:?}");
        assert!(args.contains(&CHAT_SYSTEM_PROMPT.to_string()));
        // The variadic flags are last, which is what replaces the `--` guard:
        // with no positional argument there is nothing left for them to eat.
        assert_eq!(args.last().expect("a flag"), "*");
        // One `--disallowedTools`, not a second for the plan tools: `*` covers
        // them, and two of a variadic flag is a question for the CLI's parser
        // nobody needs to ask.
        assert_eq!(args.iter().filter(|a| *a == "--disallowedTools").count(), 1);
    }

    /// The prompt tool is what lets claude ask a question at all, and the plan
    /// tools go with it: `EnterPlanMode` runs unasked and only a permission
    /// prompt — which a resident always refuses — leads back out.
    ///
    /// Recorded in the fingerprint, and never the reason for a restart: a
    /// resident started before the flag existed takes a message that wants it,
    /// and picks the flag up the next time it is replaced for a reason of its
    /// own.
    #[test]
    fn every_resident_can_ask_and_none_can_shut_itself_in_plan_mode() {
        for chat in [false, true] {
            let recipe = claude_recipe(&paths(), None, &SendOptions { chat, ..options() }, Env::new(), ClaudeLogin::default());
            assert!(recipe.args.windows(2).any(|pair| pair == ["--permission-prompt-tool", "stdio"]));
            assert!(recipe.fingerprint.questions);
            // Whichever variadic flag ends the line, the flag and its values
            // are the end of it: nothing after can be swallowed.
            let disallowed = recipe.args.iter().position(|arg| arg == "--disallowedTools").expect("a deny list");
            let listed = &recipe.args[disallowed + 1..];
            assert!(
                listed.iter().all(|arg| !arg.starts_with("--")),
                "the variadic list is the end of the line: {listed:?}"
            );
            if chat {
                assert_eq!(listed, ["*"]);
                assert!(!recipe.args.contains(&"--tools".to_string()));
            } else {
                assert_eq!(listed, ["EnterPlanMode", "ExitPlanMode"]);
            }
        }
        let wants = claude_recipe(&paths(), None, &options(), Env::new(), ClaudeLogin::default()).fingerprint;
        let older = resident::Fingerprint {
            questions: false,
            ..wants.clone()
        };
        assert!(wants.satisfied_by(&older), "a resident from before the flag is not restarted for it");
    }

    /// A chat resident from the intermediate build that ran `--tools Read` is
    /// replaced, even though it carries the chat persona and the same account:
    /// Read there is bounded by the user's own CLI settings, not by uploads.
    /// Main's zero-tool chats and this build's chats fit.
    #[test]
    fn a_chat_from_the_read_enabled_build_is_replaced() {
        let wants = claude_recipe(&paths(), None, &SendOptions { chat: true, ..options() }, Env::new(), ClaudeLogin::default()).fingerprint;
        assert!(!wants.chat_reads, "this build never writes the tombstone");
        let intermediate = resident::Fingerprint {
            chat_reads: true,
            ..wants.clone()
        };
        assert!(!wants.satisfied_by(&intermediate), "the Read tool must not survive the upgrade");
        let main = resident::Fingerprint {
            chat_reads: false,
            ..wants.clone()
        };
        assert!(wants.satisfied_by(&main), "main's chats have no tools either");

        // The tombstone is read and never written, so rows of this build stay
        // the bytes they always were.
        let row = serde_json::to_value(&wants).expect("encode");
        assert!(row.get("chat_reads").is_none(), "the tombstone is not serialized");
        let old = serde_json::from_str::<resident::Fingerprint>(r#"{"chat":true,"chat_reads":true}"#).expect("read an old row");
        assert!(old.chat_reads, "an old row still says it had Read");
    }

    /// A chat never fits a process started with a permission mode, whatever
    /// the body asked for: the route drops it, and a resident an earlier build
    /// started with one is replaced by a process that has none.
    #[test]
    fn a_chat_never_fits_a_process_with_a_permission_mode() {
        let wants = claude_recipe(&paths(), None, &SendOptions { chat: true, ..options() }, Env::new(), ClaudeLogin::default()).fingerprint;
        let escalated = resident::Fingerprint {
            permission: Some("bypassPermissions".into()),
            ..wants.clone()
        };
        assert!(!wants.satisfied_by(&escalated));
        assert!(
            wants.differences(&escalated).contains("no permission mode"),
            "and the report says so: {}",
            wants.differences(&escalated)
        );
        let session = claude_recipe(&paths(), None, &options(), Env::new(), ClaudeLogin::default()).fingerprint;
        assert!(session.satisfied_by(&resident::Fingerprint {
            permission: Some("acceptEdits".into()),
            ..session.clone()
        }), "sessions keep their permission modes exactly as they were");
    }

    #[test]
    fn uploads_are_a_startup_capability_not_a_per_message_setting() {
        let paths = paths();
        for chat in [false, true] {
            let plain = SendOptions { chat, ..options() };
            let first = claude_recipe(&paths, None, &plain, Env::new(), ClaudeLogin::default());
            assert_eq!(first.fingerprint.uploads, !chat);
            assert_eq!(
                first
                    .args
                    .windows(2)
                    .any(|pair| pair == ["--add-dir", "/home/me/.local/share/remote-hand/uploads"]),
                !chat
            );
            for attached in [
                SendOptions {
                    images: vec!["/uploads/a.png".into()],
                    ..plain.clone()
                },
                SendOptions {
                    files: vec!["/uploads/a.txt".into()],
                    ..plain.clone()
                },
            ] {
                let next = claude_recipe(&paths, None, &attached, Env::new(), ClaudeLogin::default());
                assert_eq!(first.args, next.args);
                assert_eq!(first.fingerprint, next.fingerprint);
            }
        }
    }

    fn env_of(pairs: &[(&str, &str)]) -> Env {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    fn enforced(env: &mut Env, asked: Option<&str>) -> Option<String> {
        enforce_auto_compaction(env, asked);
        env.get(AUTO_COMPACT_WINDOW_ENV).cloned()
    }

    /// A `[1m]` on an alias the account maps is what a gateway session looks
    /// like: the ask is `opus` and only the environment names the real model.
    /// The window is made explicit so the CLI compacts before the request
    /// rather than waiting for a refusal it will not recognise.
    #[test]
    fn a_long_context_model_gets_the_cli_compacting_on_its_own() {
        let mut env = env_of(&[(MAPPED_MODEL_ENV[0], "deepseek-v4.1-flash[1m]")]);
        assert_eq!(enforced(&mut env, Some("opus")), Some(LARGE_CONTEXT_WINDOW.to_string()));
        // On the ask itself too, in any case.
        assert_eq!(
            enforced(&mut Env::new(), Some("DeepSeek-V4.1-Flash[1M]")),
            Some(LARGE_CONTEXT_WINDOW.to_string())
        );
        // A long-context generation with no marker is the same window.
        assert_eq!(enforced(&mut Env::new(), Some("fable")), Some(LARGE_CONTEXT_WINDOW.to_string()));
    }

    /// The window the account already declared for the gateway is the true
    /// one, so that is the threshold — not the long-context default.
    #[test]
    fn the_declared_gateway_window_is_the_one_enforced() {
        let mut env = env_of(&[(MAX_CONTEXT_TOKENS_ENV, "500000"), (MAPPED_MODEL_ENV[1], "deepseek[1m]")]);
        assert_eq!(enforced(&mut env, Some("sonnet")), Some("500000".to_string()));
        // A declaration that is not a number is no declaration.
        let mut env = env_of(&[(MAX_CONTEXT_TOKENS_ENV, "lots"), (MAPPED_MODEL_ENV[1], "deepseek[1m]")]);
        assert_eq!(enforced(&mut env, Some("sonnet")), Some(LARGE_CONTEXT_WINDOW.to_string()));
    }

    #[test]
    fn an_auto_compact_window_the_account_named_is_kept() {
        let mut env = env_of(&[
            (AUTO_COMPACT_WINDOW_ENV, "300000"),
            (MAPPED_MODEL_ENV[0], "deepseek[1m]"),
            (MAX_CONTEXT_TOKENS_ENV, "1000000"),
        ]);
        assert_eq!(enforced(&mut env, Some("opus")), Some("300000".to_string()));
    }

    /// The window an account's settings name is the window, for every model:
    /// it reaches the spawn as the account's own variable, which the
    /// long-context fill-in leaves alone. Cleared, the fill-in is back to what
    /// it always was.
    #[tokio::test]
    async fn an_accounts_window_setting_wins_over_the_long_context_fill_in() {
        use droppen_accounts::store::{AccountPatch, AccountsStore, Credential};
        let home = tempfile::tempdir().expect("tempdir");
        let store = AccountsStore::new(Arc::new(Paths::new(home.path().to_path_buf())), droppen_accounts::login::Logins::stand_ins());
        let account = store
            .create("Work", AccountProvider::Claude, Credential::Oauth("sk-ant-token-one".into()))
            .await
            .expect("account");
        let set = |window: Option<u64>| AccountPatch {
            auto_compact_window: Some(window),
            ..Default::default()
        };
        store.update(&account.id, set(Some(500_000))).await.expect("update").expect("found");
        let launched: Env = store.account_env(&account.id).await.expect("launch").env.into_iter().collect();
        for asked in [Some("fable"), Some("claude-opus-5-5"), Some("opus[1m]"), Some("sonnet"), None] {
            assert_eq!(enforced(&mut launched.clone(), asked), Some("500000".to_string()), "{asked:?}");
        }

        store.update(&account.id, set(None)).await.expect("update").expect("found");
        let launched: Env = store.account_env(&account.id).await.expect("launch").env.into_iter().collect();
        assert_eq!(enforced(&mut launched.clone(), Some("fable")), Some(LARGE_CONTEXT_WINDOW.to_string()));
        assert_eq!(enforced(&mut launched.clone(), Some("sonnet")), None);
    }

    /// An ordinary 200k model already compacts on its own: the CLI recognises
    /// it, so there is nothing to correct and no environment churn.
    #[test]
    fn an_ordinary_model_is_left_to_the_cli() {
        assert_eq!(enforced(&mut Env::new(), Some("sonnet")), None);
        assert_eq!(enforced(&mut Env::new(), Some("claude-sonnet-5")), None);
        assert_eq!(enforced(&mut Env::new(), None), None);
    }

    #[test]
    fn mcp_config_is_inserted_before_permission_prompt_tool() {
        let cfg = Path::new("/tmp/claude-shim.json");
        let mut session_args = claude_resident_flags(&paths(), &options());
        insert_mcp_config_arg(&mut session_args, cfg);
        let mcp_pos = session_args.iter().position(|a| a == "--mcp-config").expect("--mcp-config");
        let prompt_pos = session_args
            .iter()
            .position(|a| a == "--permission-prompt-tool")
            .expect("--permission-prompt-tool");
        assert_eq!(session_args[mcp_pos + 1], "/tmp/claude-shim.json");
        assert!(mcp_pos < prompt_pos, "--mcp-config must precede --permission-prompt-tool");
        assert_eq!(session_args.last().map(String::as_str), Some("ExitPlanMode"));

        let chat_args = claude_resident_flags(&paths(), &SendOptions { chat: true, ..options() });
        assert!(!chat_args.iter().any(|a| a == "--mcp-config"), "chats never receive MCP config");
    }
}
