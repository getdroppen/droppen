//! Spawning supervised agent sessions and listing selectable logins.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use gotcha::axum::http::StatusCode;
use gotcha::{Json, State};

use droppen_accounts::store::AccountProvider;
use droppen_base::time::iso8601;
use droppen_http::error::ApiError;
use droppen_http::extract::ApiJson;
use droppen_provider::receipts::Kind;
use droppen_provider::{AccountChoice, SendOptions};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::{ScopeFilter, SessionActivity, SessionStatus, SessionSummary, Source};

use crate::idempotent::{self, Begun, Key};
use crate::routes::{from_answer, spawn_refusal, to_answer, validate_flags, DriveState};

use super::super::bus::{wrap_initial_agent_prompt, ThrottleError};
use super::super::store::{self, AgentAccount, AgentSessionMeta, AuditAction, LOCAL_ACCOUNT};
use super::super::token::AgentsCaller;
use super::resolve::{
    account_pick, is_chat_path, preferred_agent_name, sender_display_name, validate_caller, validate_idempotency_key, AccountPick, AgentRequestCtx,
};
use super::types::{AgentAccountEntry, ListAgentAccountsResponse, StartAgentSessionBody, StartAgentSessionResponse, StartPermissionSource};
use super::{MAX_MESSAGE_BYTES, MAX_TITLE_CHARS};

#[cfg(not(test))]
const AGENT_NAME_POLL_ATTEMPTS: usize = 15;
#[cfg(not(test))]
const AGENT_NAME_POLL_STEP: Duration = Duration::from_millis(100);
#[cfg(test)]
const AGENT_NAME_POLL_ATTEMPTS: usize = 2;
#[cfg(test)]
const AGENT_NAME_POLL_STEP: Duration = Duration::from_millis(5);

/// `POST /api/agents/sessions` — spawn a new owned session without escalating permissions.
pub async fn start_agent_session(
    State(state): State<DriveState>,
    caller: AgentsCaller,
    ApiJson(body): ApiJson<StartAgentSessionBody>,
) -> Result<Json<StartAgentSessionResponse>, ApiError> {
    let drive = &state.drive;
    let AgentRequestCtx {
        sessions: owned_sessions,
        caller_summary,
        ..
    } = AgentRequestCtx::load(drive, &caller, ScopeFilter::Owned).await?;

    let initial_prompt = body.initial_prompt.trim();
    if initial_prompt.is_empty() {
        return Err(ApiError::bad_request("initialPrompt is empty"));
    }
    if initial_prompt.len() > MAX_MESSAGE_BYTES {
        return Err(ApiError::bad_request(format!(
            "initialPrompt exceeds the {} KiB limit",
            MAX_MESSAGE_BYTES / 1024
        )));
    }

    let title = body.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
    if let Some(ref title) = title {
        if title.chars().count() > MAX_TITLE_CHARS {
            return Err(ApiError::bad_request(format!("title exceeds the {MAX_TITLE_CHARS} character limit")));
        }
    }

    let source = body.source.unwrap_or_else(|| Source::parse("claude").expect("default claude source"));
    let model = body.model.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let effort = body.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let permission = body.permission.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    drive.providers.check_start(source, body.acp_agent.as_deref())?;
    validate_flags(
        drive.providers.model_rule(source),
        model.as_deref(),
        effort.as_deref(),
        permission.as_deref(),
    )
    .map_err(ApiError::bad_request)?;
    let account = account_pick(drive, source, body.account.as_ref().map(Option::as_deref)).await?;

    let cwd_raw = body.cwd.trim();
    if cwd_raw.is_empty() {
        return Err(ApiError::bad_request("cwd is required"));
    }
    let resolved_cwd = droppen_workbench::files::resolve_safe(&drive.paths, Some(cwd_raw)).map_err(|e| e.into_api("invalid working directory"))?;
    if !tokio::fs::metadata(&resolved_cwd).await.map(|m| m.is_dir()).unwrap_or(false) {
        return Err(ApiError::bad_request(format!("not a directory: {}", resolved_cwd.display())));
    }
    if is_chat_path(&drive.paths, &resolved_cwd) {
        return Err(ApiError::bad_request("cannot start an agent session in the instant chats directory"));
    }

    let caller_ref = caller.key();
    let report_to = body
        .report_to
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(caller_ref.as_str())
        .to_string();
    if report_to.chars().count() > MAX_TITLE_CHARS {
        return Err(ApiError::bad_request(format!("reportTo exceeds the {MAX_TITLE_CHARS} character limit")));
    }

    let idempotency_key = match body.idempotency_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_idempotency_key(raw)?),
        None => None,
    };

    let ctx = StartSessionCtx {
        state: state.clone(),
        caller,
        caller_summary,
        owned_sessions,
        source,
        resolved_cwd: resolved_cwd.to_string_lossy().into_owned(),
        initial_prompt: initial_prompt.to_string(),
        acp_agent: body.acp_agent,
        title,
        model,
        effort,
        permission,
        account,
        report_to,
        status_receipts: body.status_receipts.unwrap_or(true),
    };

    let Some(key_raw) = idempotency_key else {
        // On a task of its own, as a start under a key is: an agent can take
        // minutes to start, and the session it starts for a caller that went
        // away meanwhile is started, and its first message run, all the same.
        return tokio::spawn(execute_start_session(ctx, None))
            .await
            .unwrap_or_else(|_| Err(ApiError::internal("failed to start the agent session")))
            .map(Json);
    };

    let fallback_cwd = ctx.resolved_cwd.clone();
    let fallback_report_to = ctx.report_to.clone();
    let fallback_title = ctx.title.clone();
    let fallback_model = ctx.model.clone();
    let fallback_effort = ctx.effort.clone();
    let fallback_permission = ctx.permission.clone();
    let namespaced = format!("agent-start:{caller_ref}:{key_raw}");
    let receipts = drive.injections.host.receipts().clone();
    let claim_key = Key {
        id: &namespaced,
        kind: Kind::NewSession,
        source,
        session: None,
    };
    let answer = match idempotent::begin(&receipts, claim_key, |_| false).await? {
        Begun::Replay(answer) => idempotent::duplicate(answer),
        Begun::Owned { qid } => {
            let work = async move {
                let started = execute_start_session(ctx, Some(qid)).await?;
                let id = started.id.clone();
                Ok((to_answer(&started)?, Some(id)))
            };
            idempotent::settle(receipts, namespaced, work).await?
        }
    };
    if let Ok(parsed) = serde_json::from_value::<StartAgentSessionResponse>(answer.clone()) {
        return Ok(Json(parsed));
    }
    // Crash recovery: if a mid-flight process died after the provider launched
    // the session, `idempotent::stranded_answer` replays a minimal
    // `NewSessionResult { id, duplicate }` shape. Reconstruct the full response
    // rather than failing with 500.
    if let Ok(recovered) = serde_json::from_value::<crate::routes::NewSessionResult>(answer.clone()) {
        let meta = store::get_meta(&drive.paths, source, &recovered.id);
        let summary = drive.transcripts.find_summary(&drive.paths, source, &recovered.id).await;
        let session_ref = key_of(source, &recovered.id);
        let title = summary
            .as_ref()
            .map(|s| s.title.clone())
            .filter(|t| !t.trim().is_empty())
            .or(fallback_title);
        let stored_names = droppen_sessions::agent_names::get(&drive.paths, source, &recovered.id);
        return Ok(Json(StartAgentSessionResponse {
            session_ref,
            source,
            id: recovered.id,
            agent_name: preferred_agent_name(summary.as_ref(), meta.as_ref(), stored_names.as_ref()),
            title,
            cwd: summary
                .as_ref()
                .and_then(|s| s.cwd.0.clone())
                .or_else(|| meta.as_ref().and_then(|m| m.cwd.clone()))
                .unwrap_or(fallback_cwd),
            git_branch: summary.and_then(|s| s.git_branch.0),
            account: meta.as_ref().and_then(|m| m.account.clone()),
            model: fallback_model,
            effort: fallback_effort,
            choice_confirmed: false,
            model_confirmed: false,
            permission: meta.as_ref().and_then(|m| m.permission.clone()).or_else(|| fallback_permission.clone()),
            permission_source: StartPermissionSource::from_meta(
                meta.as_ref().and_then(|m| m.permission_source.as_deref()),
                fallback_permission.is_some(),
            ),
            created_by: meta.as_ref().map(|m| m.created_by.clone()).unwrap_or(caller_ref),
            report_to: meta.as_ref().map(|m| m.report_to.clone()).unwrap_or(fallback_report_to),
            duplicate: true,
        }));
    }
    from_answer(answer).map(Json)
}

struct StartSessionCtx {
    state: DriveState,
    caller: AgentsCaller,
    caller_summary: Option<SessionSummary>,
    owned_sessions: Vec<SessionSummary>,
    source: Source,
    resolved_cwd: String,
    initial_prompt: String,
    acp_agent: Option<String>,
    title: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    account: AccountPick,
    report_to: String,
    status_receipts: bool,
}

async fn count_active_spawned(
    drive: &crate::Drive,
    caller_ref: &str,
    owned_sessions: &[SessionSummary],
    all_meta: &HashMap<String, AgentSessionMeta>,
) -> usize {
    let owned_by_key: HashMap<String, &SessionSummary> = owned_sessions.iter().map(|s| (key_of(s.source, &s.id), s)).collect();
    let mut active = 0usize;
    for (session_ref, meta) in all_meta {
        if meta.created_by != caller_ref {
            continue;
        }
        let Some(parsed) = AgentsCaller::parse(session_ref) else {
            continue;
        };
        if drive.transcripts.is_archived(&drive.paths, parsed.source(), parsed.id()).await {
            continue;
        }
        let has_resident = drive.providers.has_resident(parsed.source(), parsed.id());
        let listed_active = owned_by_key
            .get(session_ref)
            .is_some_and(|s| s.status != SessionStatus::Idle || s.activity != SessionActivity::Idle);
        if has_resident || listed_active {
            active += 1;
        }
    }
    active
}

/// Select the safe default permission mode when `start_session` omits `permission`.
///
/// - CLI providers (`claude`, `codex`): pick `"auto"` whenever the provider knows it
///   (Claude `--permission-mode auto`, Codex `--sandbox workspace-write` via its `"auto"` mode).
/// - ACP agents: inspect the agent's published non-dangerous modes and pick `"auto"`
///   (e.g. `agy`), falling back to the closest non-dangerous auto-edit mode
///   (`auto-edit` / `accept-edits`), or `None` if the agent publishes none so it runs
///   under its own safe built-in default.
///
/// Never reads `composer_prefs.defaults`, so a dangerous or restrictive UI default
/// (e.g. `bypassPermissions`, `danger-full-access`, `plan`) can never silently alter
/// an agent-spawned session (#563).
pub(crate) async fn default_start_permission(drive: &crate::Drive, source: Source, acp_agent: Option<&str>) -> Option<String> {
    let models = drive.providers.models(source)?;
    if let Some(agent) = acp_agent {
        let query = droppen_provider::models::ModelsQuery {
            source,
            account_id: None,
            acp_agent: Some(agent.to_string()),
        };
        let list = models.list(&query).await.ok()?;
        let modes = list.permissions.0?;
        let safe_modes: Vec<&str> = modes
            .iter()
            .map(|m| m.id.as_str())
            .filter(|id| !id.is_empty() && droppen_provider::models::valid_permission(id) && !crate::composer_prefs::is_dangerous(id))
            .collect();
        if let Some(exact) = safe_modes.iter().find(|id| id.eq_ignore_ascii_case("auto")) {
            return Some((*exact).to_string());
        }
        const FALLBACK_AUTO_MODES: [&str; 4] = ["auto-edit", "autoedit", "accept-edits", "acceptedits"];
        for candidate in FALLBACK_AUTO_MODES {
            if let Some(matched) = safe_modes.iter().find(|id| id.eq_ignore_ascii_case(candidate)) {
                return Some((*matched).to_string());
            }
        }
        return None;
    }
    models.permission_is_known("auto").then(|| "auto".to_string())
}

/// The model a `start_session` that names none starts with on a CLI source:
/// New Session's stored default for it, when the CLI would take it. Also what
/// `list_accounts` places its defaults with, so that both name one login.
pub(crate) async fn ui_default_model(drive: &crate::Drive, source: Source) -> Option<String> {
    let rule = drive.providers.model_rule(source);
    drive
        .composer
        .read()
        .await
        .defaults
        .get(source.as_str())
        .and_then(|d| d.model.0.clone())
        .filter(|m| !m.is_empty() && rule.admits(m))
}

/// The effort a `start_session` that names none starts with on a CLI source:
/// New Session's stored default for it, when it is one the CLI's flags admit.
pub(crate) async fn ui_default_effort(drive: &crate::Drive, source: Source) -> Option<String> {
    let rule = drive.providers.model_rule(source);
    drive
        .composer
        .read()
        .await
        .defaults
        .get(source.as_str())
        .and_then(|d| d.effort.0.clone())
        .filter(|e| !e.is_empty() && validate_flags(rule, None, Some(e), None).is_ok())
}

async fn execute_start_session(ctx: StartSessionCtx, qid: Option<String>) -> Result<StartAgentSessionResponse, ApiError> {
    let drive = &ctx.state.drive;
    let caller_ref = ctx.caller.key();

    // Full-featured parity with Droppen's New Session UI: any valid permission
    // mode (including dangerous modes) is accepted when explicitly provided.
    // Omitted model/effort inherit the UI's stored composer defaults for CLI
    // sources; omitted permission defaults to the provider's safe `auto` mode
    // (never inheriting stored UI defaults, dangerous or otherwise, #563).
    let model_rule = drive.providers.model_rule(ctx.source);
    let effective_model = match ctx.model {
        Some(model) => Some(model),
        None if ctx.acp_agent.is_none() => ui_default_model(drive, ctx.source).await,
        None => None,
    };
    let effective_effort = match ctx.effort {
        Some(effort) => Some(effort),
        None if ctx.acp_agent.is_none() => ui_default_effort(drive, ctx.source).await,
        None => None,
    };
    let (effective_permission, permission_source) = match ctx.permission {
        Some(explicit) => (Some(explicit), StartPermissionSource::Explicit),
        None => (
            default_start_permission(drive, ctx.source, ctx.acp_agent.as_deref()).await,
            StartPermissionSource::Default,
        ),
    };

    let all_meta = store::all_meta(&drive.paths);
    let active_created = count_active_spawned(drive, &caller_ref, &ctx.owned_sessions, &all_meta).await;
    let limits = drive.agents.limits();

    let mut reservation = drive
        .agents
        .reserve_start(&caller_ref, active_created, Instant::now())
        .map_err(|err| match err {
            ThrottleError::StartRateLimited => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                format!("start_session hourly limit ({}/hour) reached", limits.max_starts_per_hour.unwrap_or(0)),
            ),
            ThrottleError::ActiveSpawnLimitExceeded => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                format!("active spawned session limit ({}) reached", limits.max_active_spawned.unwrap_or(0)),
            ),
            _ => ApiError::new(StatusCode::TOO_MANY_REQUESTS, "start_session rate limit reached"),
        })?;

    // The login is settled before the envelope is written, so that what the
    // session is told, what is recorded and what it starts on are one login.
    // Absent, it is where New Session starts with nothing picked
    // (`RunHost::start_account`, the spawn's own rule), asked here rather than
    // left to the spawn. An ACP agent has no account; `null` asks for none.
    let (account_choice, account) = match (ctx.account, AccountProvider::of(ctx.source)) {
        (AccountPick::Unset, None) => (AccountChoice::Unset, None),
        (AccountPick::Local, None) => (AccountChoice::Local, None),
        (AccountPick::Local, Some(_)) => (AccountChoice::Local, Some(AgentAccount::local())),
        (AccountPick::Account { id, name }, _) => (AccountChoice::Account(id.clone()), Some(AgentAccount { id: Some(id), name })),
        (AccountPick::Unset, Some(provider)) => match drive.injections.host.start_account(provider, effective_model.as_deref()).await {
            Some(id) => {
                let name = drive.accounts.get(&id).await.map_or_else(|| id.clone(), |found| found.label);
                (AccountChoice::Account(id.clone()), Some(AgentAccount { id: Some(id), name }))
            }
            None => {
                reservation.rollback();
                return Err(ApiError::bad_request(format!(
                    "no {} accounts configured; add an account (including local login) in Settings first",
                    provider.label()
                )));
            }
        },
    };

    let caller_meta = store::get_meta(&drive.paths, ctx.caller.source(), ctx.caller.id());
    let from_name = sender_display_name(&drive.paths, &ctx.caller, ctx.caller_summary.as_ref(), caller_meta.as_ref());
    let wrapped = wrap_initial_agent_prompt(
        &caller_ref,
        &from_name,
        &ctx.report_to,
        account.as_ref(),
        effective_permission.as_deref(),
        permission_source.as_str(),
        &ctx.initial_prompt,
    );

    // The login the session runs under: an account's own model is what its
    // CLI runs when none is picked.
    let models_query = droppen_provider::models::ModelsQuery {
        source: ctx.source,
        account_id: account.as_ref().and_then(|account| account.id.clone()),
        acp_agent: ctx.acp_agent.clone(),
    };
    let options = SendOptions {
        model: effective_model.clone(),
        effort: effective_effort.clone(),
        permission: effective_permission.clone(),
        use_default_account: true,
        account: account_choice,
        message_id: qid,
        acp_agent: ctx.acp_agent,
        ..SendOptions::default()
    };

    let id = match drive.providers.start_new_session(ctx.source, &ctx.resolved_cwd, &wrapped, &options).await {
        Ok(id) => {
            reservation.mark_spawned();
            id
        }
        Err(error) => {
            reservation.rollback();
            return Err(spawn_refusal(error, "cannot start session"));
        }
    };
    // The new session's id is known only now, so its opening prompt goes on
    // record after the spawn; a first turn that ends before this is the one
    // `status::adopt` reports, and takes the record with it.
    super::status::note_bus_input(drive, ctx.source, &id, options.message_id.as_deref(), &caller_ref);

    if let Some(ref title) = ctx.title {
        if let Err(error) = drive.titles.set(ctx.source, &id, title).await {
            tracing::warn!(session = %id, %error, "agents: cannot set title on spawned session");
        }
    }
    if let Err(error) = drive
        .composer
        .record_start_choice(
            ctx.source,
            model_rule,
            &id,
            effective_model.as_deref(),
            effective_effort.as_deref(),
            effective_permission.as_deref(),
        )
        .await
    {
        tracing::warn!(session = %id, %error, "agents: cannot record start choices on spawned session");
    }

    // Short bounded poll for Claude CLI's peer `agent_name` (and `git_branch`)
    // so the returned `agentName` is immediately usable for addressing.
    let mut agent_name: Option<String> = None;
    let mut git_branch: Option<String> = None;
    let mut discovered_title: Option<String> = None;
    if drive.providers.capabilities(ctx.source).questions {
        for attempt in 0..AGENT_NAME_POLL_ATTEMPTS {
            if let Some(summary) = drive.transcripts.find_summary(&drive.paths, ctx.source, &id).await {
                if git_branch.is_none() {
                    git_branch = summary.git_branch.0.clone();
                }
                if discovered_title.is_none() && !summary.title.trim().is_empty() {
                    discovered_title = Some(summary.title.clone());
                }
                if let Some(name) = summary.agent_name.filter(|n| !n.is_empty()) {
                    if drive.providers.has_resident(ctx.source, &id) {
                        droppen_sessions::agent_names::observe(&drive.paths, ctx.source, &id, &name);
                    }
                    agent_name = Some(
                        droppen_sessions::agent_names::get(&drive.paths, ctx.source, &id)
                            .and_then(|s| s.primary)
                            .unwrap_or(name),
                    );
                    break;
                }
            }
            if attempt + 1 < AGENT_NAME_POLL_ATTEMPTS {
                tokio::time::sleep(AGENT_NAME_POLL_STEP).await;
            }
        }
    } else if let Some(summary) = drive.transcripts.find_summary(&drive.paths, ctx.source, &id).await {
        git_branch = summary.git_branch.0;
        if !summary.title.trim().is_empty() {
            discovered_title = Some(summary.title);
        }
    }

    let created_at = iso8601(std::time::SystemTime::now());
    let session_ref = key_of(ctx.source, &id);
    // Before the lineage, which is what makes the `reportTo` a watcher, so a
    // turn that ends in between finds both. Only sessions started from here
    // on are watched by default: lineage written before status receipts
    // existed has no such row.
    if ctx.status_receipts {
        super::status::set_receipts(&drive.paths, &session_ref, true);
    }
    store::save_meta(
        &drive.paths,
        ctx.source,
        &id,
        &AgentSessionMeta {
            created_by: caller_ref.clone(),
            report_to: ctx.report_to.clone(),
            created_at,
            cwd: Some(ctx.resolved_cwd.clone()),
            agent_name: agent_name.clone(),
            account: account.clone(),
            permission: effective_permission.clone(),
            permission_source: Some(permission_source.as_str().to_string()),
        },
    );
    reservation.commit();

    let account_note = account
        .as_ref()
        .map(|account| format!(", account={}", account.describe()))
        .unwrap_or_default();
    let account_line = account
        .as_ref()
        .map(|account| format!("account={}\n", account.id.as_deref().unwrap_or(LOCAL_ACCOUNT)))
        .unwrap_or_default();
    let perm_label = effective_permission.as_deref().unwrap_or("default");
    let perm_source = permission_source.as_str();
    let audit_payload = format!(
        "source={}\ncwd={}\npermission={perm_label}\npermission_source={perm_source}\n{account_line}prompt={}",
        ctx.source, ctx.resolved_cwd, ctx.initial_prompt
    );
    store::record_audit(
        &drive.paths,
        &AuditAction {
            caller_ref: &caller_ref,
            action: "start_session",
            target_ref: Some(&session_ref),
            request_id: None,
            summary: &format!(
                "started {} session in {} (permission={perm_label}, permission_source={perm_source}{account_note})",
                ctx.source, ctx.resolved_cwd
            ),
            reason: None,
            content: &audit_payload,
        },
    );
    ctx.state.global.request_refresh(Some((ctx.source, &id)));
    drive.agent_status.invalidate();
    // Off the response path: a first turn that hit a limit may wait for the
    // rotation's decision.
    tokio::spawn({
        let (drive, source, id) = (drive.clone(), ctx.source, id.clone());
        async move { super::status::adopt(&drive, source, &id).await }
    });

    // What the session runs on, as its CLI says: an ACP session's own word
    // once its first message set it, else what was picked — accepted, since
    // the start was — and an ACP agent's own default for what was not. Asked
    // last, as it may wait for that first message: a caller that gives up
    // meanwhile loses this answer, not the session's lineage or its record.
    let started_on = match drive.providers.models(ctx.source) {
        Some(models) => {
            models
                .started_on(&models_query, &id, effective_model.as_deref(), effective_effort.as_deref())
                .await
        }
        None => droppen_provider::models::StartedOn::picked(effective_model.as_deref(), effective_effort.as_deref()),
    };

    Ok(StartAgentSessionResponse {
        session_ref,
        source: ctx.source,
        id,
        agent_name,
        title: ctx.title.or(discovered_title),
        cwd: ctx.resolved_cwd,
        git_branch,
        account,
        model: started_on.model,
        effort: started_on.effort,
        choice_confirmed: started_on.confirmed,
        model_confirmed: started_on.model_confirmed,
        permission: effective_permission,
        permission_source,
        created_by: caller_ref,
        report_to: ctx.report_to,
        duplicate: false,
    })
}

/// `GET /api/agents/accounts` — the stored logins `start_session` can name, by id and name only.
pub async fn list_agent_accounts(State(state): State<DriveState>, caller: AgentsCaller) -> Result<Json<ListAgentAccountsResponse>, ApiError> {
    let drive = &state.drive;
    validate_caller(drive, &caller, None).await?;
    let stored = drive.accounts.list().await;
    let mut defaults = BTreeMap::new();
    for provider in [AccountProvider::Claude, AccountProvider::Codex, AccountProvider::Agy] {
        let model = ui_default_model(drive, provider.source()).await;
        let start = droppen_accounts::rotation::start_for(&drive.accounts, &drive.quota, provider, model.as_deref()).await;
        if let Some(id) = start.account_id.0 {
            let name = stored
                .iter()
                .find(|account| account.id == id)
                .map_or_else(|| id.clone(), |account| account.label.clone());
            defaults.insert(provider.source().as_str().to_string(), AgentAccount { id: Some(id), name });
        }
    }
    let accounts = stored
        .into_iter()
        .map(|account| AgentAccountEntry {
            id: account.id,
            name: account.label,
            provider: account.provider,
            kind: account.kind,
        })
        .collect();
    Ok(Json(ListAgentAccountsResponse { accounts, defaults }))
}
