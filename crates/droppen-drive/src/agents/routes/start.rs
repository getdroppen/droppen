//! Starting a session for something other than a person at the composer: an
//! agent calling `start_session`, or a schedule whose time came.
//!
//! Both go through the same two steps, so what [`validate`] refuses is refused
//! with the same words either way, and a session started either way carries the
//! same defaults, lineage, audit entry, title, recorded choices and receipts.
//! A schedule is held to one thing more when it is saved: that its CLI has the
//! effort and the permission mode it names, which `start_session` leaves for
//! the CLI to say.
//!
//! * [`validate`] checks what was asked — the prompt, the title, the CLI and
//!   its flags, the login, the directory and `reportTo` — and starts nothing.
//!   A schedule runs it when it is saved and again when its time comes, since
//!   a directory or an account that was there in March can be gone in April.
//! * [`launch`] starts it: the defaults for what was left unset, the rate
//!   limit, the login, the first message's envelope, the spawn, and everything
//!   written down after it.
//!
//! [`Origin`] is the only difference between the two. It decides:
//!
//! * the ref recorded as the session's creator (`schedule/<id>` for a
//!   schedule), in the audit log and in `createdBy`;
//! * the envelope around the first message;
//! * the rate-limit bucket;
//! * where status receipts go when no `reportTo` is given: back to the calling
//!   agent, nowhere for a schedule;
//! * whose chain of automatic messages the first message belongs to: the
//!   calling agent's, which now waits for the session, or one of its own;
//! * whether the launch waits for the CLI to say what the session is called
//!   and what it runs on, which only an agent is told.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gotcha::axum::http::StatusCode;

use droppen_accounts::store::AccountProvider;
use droppen_base::time::iso8601;
use droppen_http::error::ApiError;
use droppen_instance::paths::Paths;
use droppen_provider::{AccountChoice, SendOptions};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::{SessionActivity, SessionStatus, SessionSummary, Source};

use crate::feed::global::GlobalFeed;
use crate::routes::{spawn_refusal, validate_flags};
use crate::Drive;

use super::super::bus::{wrap_initial_agent_prompt, wrap_schedule_prompt, ScheduleEnvelope, ScheduledRun, StartReservation, ThrottleError};
use super::super::store::{self, AgentAccount, AgentSessionMeta, AuditAction, LOCAL_ACCOUNT};
use super::super::token::AgentsCaller;
use super::approvals;
use super::resolve::{account_pick, is_chat_path, sender_display_name, AccountPick};
use super::types::{StartAgentSessionResponse, StartPermissionSource};
use super::{MAX_MESSAGE_BYTES, MAX_TITLE_CHARS};

/// What a start asks for, as the caller sent it.
pub(crate) struct Ask<'a> {
    /// What the request calls the prompt, for the refusal that names it.
    pub prompt_field: &'static str,
    /// The CLI.
    pub source: Source,
    /// The working directory, as given.
    pub cwd: &'a str,
    /// The first message.
    pub prompt: &'a str,
    /// The configured ACP agent; required for `acp`, refused otherwise.
    pub acp_agent: Option<&'a str>,
    /// The session's title.
    pub title: Option<&'a str>,
    /// `--model`.
    pub model: Option<&'a str>,
    /// Reasoning effort.
    pub effort: Option<&'a str>,
    /// Permission or sandbox mode.
    pub permission: Option<&'a str>,
    /// The login: absent for the default, `Some(None)` or `"local"` for the
    /// CLI's own, else a stored account's id or name.
    pub account: Option<Option<&'a str>>,
    /// The session the new one reports to.
    pub report_to: Option<&'a str>,
}

/// A start every check passed.
pub(crate) struct Checked {
    /// The CLI.
    pub source: Source,
    /// The working directory, resolved.
    pub cwd: String,
    /// The first message, trimmed.
    pub prompt: String,
    /// The configured ACP agent.
    pub acp_agent: Option<String>,
    /// The title, trimmed; `None` when blank.
    pub title: Option<String>,
    /// `--model`, trimmed; `None` when blank.
    pub model: Option<String>,
    /// Reasoning effort, trimmed; `None` when blank.
    pub effort: Option<String>,
    /// Permission or sandbox mode, trimmed; `None` when blank.
    pub permission: Option<String>,
    /// The login.
    pub(super) account: AccountPick,
    /// The session the new one reports to, trimmed; `None` when blank.
    pub report_to: Option<String>,
}

/// A value as a flag: trimmed, and nothing when blank.
fn trimmed(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|value| !value.is_empty()).map(str::to_string)
}

/// A first message, trimmed: something to say, and within the limit. `field`
/// is what the request calls it.
pub(crate) fn checked_prompt<'a>(field: &str, prompt: &'a str) -> Result<&'a str, ApiError> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(ApiError::bad_request(format!("{field} is empty")));
    }
    if prompt.len() > MAX_MESSAGE_BYTES {
        return Err(ApiError::bad_request(format!(
            "{field} exceeds the {} KiB limit",
            MAX_MESSAGE_BYTES / 1024
        )));
    }
    Ok(prompt)
}

/// The directory a session is to start in, resolved: one that is there, and
/// not where the instant chats live.
pub(crate) async fn checked_cwd(paths: &Paths, cwd: &str) -> Result<String, ApiError> {
    let cwd = cwd.trim();
    if cwd.is_empty() {
        return Err(ApiError::bad_request("cwd is required"));
    }
    let resolved = droppen_workbench::files::resolve_safe(paths, Some(cwd)).map_err(|e| e.into_api("invalid working directory"))?;
    if !tokio::fs::metadata(&resolved).await.map(|m| m.is_dir()).unwrap_or(false) {
        return Err(ApiError::bad_request(format!("not a directory: {}", resolved.display())));
    }
    if is_chat_path(paths, &resolved) {
        return Err(ApiError::bad_request("cannot start an agent session in the instant chats directory"));
    }
    Ok(resolved.to_string_lossy().into_owned())
}

/// Check everything a start asks for. Nothing is started.
pub(crate) async fn validate(drive: &Drive, ask: Ask<'_>) -> Result<Checked, ApiError> {
    let prompt = checked_prompt(ask.prompt_field, ask.prompt)?;

    let title = trimmed(ask.title);
    if title.as_ref().is_some_and(|title| title.chars().count() > MAX_TITLE_CHARS) {
        return Err(ApiError::bad_request(format!("title exceeds the {MAX_TITLE_CHARS} character limit")));
    }

    let source = ask.source;
    let model = trimmed(ask.model);
    let effort = trimmed(ask.effort);
    let permission = trimmed(ask.permission);
    drive.providers.check_start(source, ask.acp_agent)?;
    validate_flags(
        drive.providers.model_rule(source),
        model.as_deref(),
        effort.as_deref(),
        permission.as_deref(),
    )
    .map_err(ApiError::bad_request)?;
    let account = account_pick(drive, source, ask.account).await?;

    let cwd = checked_cwd(&drive.paths, ask.cwd).await?;

    let report_to = trimmed(ask.report_to);
    if report_to.as_ref().is_some_and(|to| to.chars().count() > MAX_TITLE_CHARS) {
        return Err(ApiError::bad_request(format!("reportTo exceeds the {MAX_TITLE_CHARS} character limit")));
    }

    Ok(Checked {
        source,
        cwd,
        prompt: prompt.to_string(),
        acp_agent: ask.acp_agent.map(str::to_string),
        title,
        model,
        effort,
        permission,
        account,
        report_to,
    })
}

/// The run a schedule starts a session for, or sends its message for.
#[derive(Debug, Clone)]
pub(crate) struct ScheduleRunRef {
    /// The schedule's id.
    pub schedule_id: String,
    /// Its name.
    pub name: String,
    /// The run's id.
    pub run_id: String,
    /// How the run came about: `timer`, `manual` or `catch_up`.
    pub trigger: &'static str,
    /// The time the run is for.
    pub scheduled_for: String,
    /// How late it is.
    pub late_by: Duration,
}

impl ScheduleRunRef {
    /// The schedule's ref: the `caller` of what it does.
    pub(crate) fn schedule_ref(&self) -> String {
        format!("schedule/{}", self.schedule_id)
    }

    /// The run, as its envelope names it.
    pub(super) fn named(&self) -> ScheduledRun<'_> {
        ScheduledRun {
            schedule_id: &self.schedule_id,
            schedule_name: &self.name,
            run_id: &self.run_id,
            trigger: self.trigger,
            scheduled_for: &self.scheduled_for,
            late_by: self.late_by,
        }
    }
}

/// Who is starting the session.
pub(crate) enum Origin {
    /// An agent session calling `start_session`.
    Agent {
        /// The calling session.
        caller: AgentsCaller,
        /// Its row in the session list, for the name the envelope gives it.
        caller_summary: Option<SessionSummary>,
        /// The owned sessions, for its count of active sessions it started.
        owned_sessions: Vec<SessionSummary>,
        /// The queue id of the start, when it runs under an idempotency key.
        qid: Option<String>,
    },
    /// A schedule's run.
    Schedule(ScheduleRunRef),
}

impl Origin {
    /// The ref the session's lineage and the audit log name as its creator.
    pub(crate) fn caller_ref(&self) -> String {
        match self {
            Origin::Agent { caller, .. } => caller.key(),
            Origin::Schedule(run) => run.schedule_ref(),
        }
    }

    /// Where the session's status receipts go: the `reportTo` asked for, else
    /// the calling agent, and for a schedule nowhere — an empty `reportTo` is
    /// one no receipt is sent to.
    pub(crate) fn report_to(&self, asked: Option<&str>) -> String {
        match (asked, self) {
            (Some(to), _) => to.to_string(),
            (None, Origin::Agent { caller, .. }) => caller.key(),
            (None, Origin::Schedule(_)) => String::new(),
        }
    }
}

#[cfg(not(test))]
const AGENT_NAME_POLL_ATTEMPTS: usize = 15;
#[cfg(not(test))]
const AGENT_NAME_POLL_STEP: Duration = Duration::from_millis(100);
#[cfg(test)]
const AGENT_NAME_POLL_ATTEMPTS: usize = 2;
#[cfg(test)]
const AGENT_NAME_POLL_STEP: Duration = Duration::from_millis(5);

async fn count_active_spawned(
    drive: &Drive,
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
pub(crate) async fn default_start_permission(drive: &Drive, source: Source, acp_agent: Option<&str>) -> Option<String> {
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
pub(crate) async fn ui_default_model(drive: &Drive, source: Source) -> Option<String> {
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
pub(crate) async fn ui_default_effort(drive: &Drive, source: Source) -> Option<String> {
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

/// The refusal for a start the rate limits turn away.
fn throttled(error: ThrottleError, limits: super::super::AgentsLimits) -> ApiError {
    match error {
        ThrottleError::StartRateLimited => ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!("start_session hourly limit ({}/hour) reached", limits.max_starts_per_hour.unwrap_or(0)),
        ),
        ThrottleError::ActiveSpawnLimitExceeded => ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!("active spawned session limit ({}) reached", limits.max_active_spawned.unwrap_or(0)),
        ),
        ThrottleError::ScheduledStartRateLimited => ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "the hourly limit on sessions started by schedules ({}/hour) is reached",
                limits.max_scheduled_starts_per_hour.unwrap_or(0)
            ),
        ),
        _ => ApiError::new(StatusCode::TOO_MANY_REQUESTS, "start_session rate limit reached"),
    }
}

/// Do `run`, which starts a session outside [`launch`], as one of the hour's
/// scheduled starts. It is one if it `started` a session.
pub(crate) async fn counted<T>(drive: &Drive, started: impl FnOnce(&T) -> bool, run: impl Future<Output = T>) -> Result<T, ApiError> {
    let reserved = drive
        .agents
        .reserve_scheduled_start(Instant::now())
        .map_err(|error| throttled(error, drive.agents.limits()))?;
    let done = run.await;
    match started(&done) {
        true => reserved.commit(),
        false => reserved.rollback(),
    }
    Ok(done)
}

/// Resolved model, effort and permission for a launch.
struct StartChoices {
    model_rule: droppen_provider::models::ModelRule,
    model: Option<String>,
    effort: Option<String>,
    permission: Option<String>,
    permission_source: StartPermissionSource,
}

async fn resolve_start_choices(drive: &Drive, checked: &Checked, origin: &Origin) -> StartChoices {
    // Full-featured parity with Droppen's New Session UI: any valid permission
    // mode (including dangerous modes) is accepted when explicitly provided.
    // Omitted model/effort inherit the UI's stored composer defaults for CLI
    // sources; omitted permission defaults to the provider's safe `auto` mode
    // (never inheriting stored UI defaults, dangerous or otherwise, #563), or
    // leaves an ACP agent's own as it is (`approvals::leaves_mode`).
    let model_rule = drive.providers.model_rule(checked.source);
    let model = match checked.model.clone() {
        Some(model) => Some(model),
        None if checked.acp_agent.is_none() => ui_default_model(drive, checked.source).await,
        None => None,
    };
    let effort = match checked.effort.clone() {
        Some(effort) => Some(effort),
        None if checked.acp_agent.is_none() => ui_default_effort(drive, checked.source).await,
        None => None,
    };
    let (permission, permission_source) = match checked.permission.clone() {
        Some(explicit) => (Some(explicit), StartPermissionSource::Explicit),
        None if approvals::leaves_mode(drive, checked, origin) => (None, StartPermissionSource::Default),
        None => (
            default_start_permission(drive, checked.source, checked.acp_agent.as_deref()).await,
            StartPermissionSource::Default,
        ),
    };
    StartChoices {
        model_rule,
        model,
        effort,
        permission,
        permission_source,
    }
}

async fn reserve_start_slot<'a>(drive: &'a Drive, origin: &Origin, caller_ref: &str) -> Result<StartReservation<'a>, ApiError> {
    // An agent's starts count against its own hourly and active limits; a
    // schedule's against the one bucket every schedule shares, so that no
    // session's quota is spent by a timer and no timer by a session.
    let limits = drive.agents.limits();
    match origin {
        Origin::Agent { owned_sessions, .. } => {
            let all_meta = store::all_meta(&drive.paths);
            let active_created = count_active_spawned(drive, caller_ref, owned_sessions, &all_meta).await;
            drive.agents.reserve_start(caller_ref, active_created, Instant::now())
        }
        Origin::Schedule(_) => drive.agents.reserve_scheduled_start(Instant::now()),
    }
    .map_err(|error| throttled(error, limits))
}

async fn resolve_start_account(
    drive: &Drive,
    source: Source,
    pick: AccountPick,
    effective_model: Option<&str>,
) -> Result<(AccountChoice, Option<AgentAccount>), ApiError> {
    // The login is settled before the envelope is written, so that what the
    // session is told, what is recorded and what it starts on are one login.
    // Absent, it is where New Session starts with nothing picked
    // (`RunHost::start_account`, the spawn's own rule), asked here rather than
    // left to the spawn. An ACP agent has no account; `null` asks for none.
    match (pick, AccountProvider::of(source)) {
        (AccountPick::Unset, None) => Ok((AccountChoice::Unset, None)),
        (AccountPick::Local, None) => Ok((AccountChoice::Local, None)),
        (AccountPick::Local, Some(_)) => Ok((AccountChoice::Local, Some(AgentAccount::local()))),
        (AccountPick::Account { id, name }, _) => Ok((AccountChoice::Account(id.clone()), Some(AgentAccount { id: Some(id), name }))),
        (AccountPick::Unset, Some(provider)) => match drive.injections.host.start_account(provider, effective_model).await {
            Some(id) => {
                let name = drive.accounts.get(&id).await.map_or_else(|| id.clone(), |found| found.label);
                Ok((AccountChoice::Account(id.clone()), Some(AgentAccount { id: Some(id), name })))
            }
            None => Err(ApiError::bad_request(format!(
                "no {} accounts configured; add an account (including local login) in Settings first",
                provider.label()
            ))),
        },
    }
}

struct DiscoveredSessionMeta {
    agent_name: Option<String>,
    git_branch: Option<String>,
    title: Option<String>,
}

struct SpawnedSession {
    id: String,
    session_ref: String,
    agent_name: Option<String>,
    git_branch: Option<String>,
    discovered_title: Option<String>,
}

impl SpawnedSession {
    fn new(source: Source, id: String, discovered: DiscoveredSessionMeta) -> Self {
        let session_ref = key_of(source, &id);
        Self {
            id,
            session_ref,
            agent_name: discovered.agent_name,
            git_branch: discovered.git_branch,
            discovered_title: discovered.title,
        }
    }
}

async fn discover_spawned_metadata(drive: &Drive, source: Source, id: &str, wait_for_cli_answer: bool) -> DiscoveredSessionMeta {
    // Short bounded poll for Claude CLI's peer `agent_name` (and `git_branch`)
    // so the returned `agentName` is immediately usable for addressing.
    let mut agent_name: Option<String> = None;
    let mut git_branch: Option<String> = None;
    let mut title: Option<String> = None;
    if drive.providers.capabilities(source).questions {
        let attempts = if wait_for_cli_answer { AGENT_NAME_POLL_ATTEMPTS } else { 1 };
        for attempt in 0..attempts {
            if let Some(summary) = drive.transcripts.find_summary(&drive.paths, source, id).await {
                if git_branch.is_none() {
                    git_branch = summary.git_branch.0.clone();
                }
                if title.is_none() && !summary.title.trim().is_empty() {
                    title = Some(summary.title.clone());
                }
                if let Some(name) = summary.agent_name.filter(|n| !n.is_empty()) {
                    if drive.providers.has_resident(source, id) {
                        droppen_sessions::agent_names::observe(&drive.paths, source, id, &name);
                    }
                    agent_name = Some(
                        droppen_sessions::agent_names::get(&drive.paths, source, id)
                            .and_then(|s| s.primary)
                            .unwrap_or(name),
                    );
                    break;
                }
            }
            if attempt + 1 < attempts {
                tokio::time::sleep(AGENT_NAME_POLL_STEP).await;
            }
        }
    } else if let Some(summary) = drive.transcripts.find_summary(&drive.paths, source, id).await {
        git_branch = summary.git_branch.0;
        if !summary.title.trim().is_empty() {
            title = Some(summary.title);
        }
    }
    DiscoveredSessionMeta {
        agent_name,
        git_branch,
        title,
    }
}

/// Settled launch inputs shared across envelope building, spawn request
/// construction, post-spawn registration, lineage persistence, audit logging,
/// `started_on` lookup and response assembly.
struct LaunchPlan {
    source: Source,
    cwd: String,
    prompt: String,
    title: Option<String>,
    status_receipts: bool,
    caller_ref: String,
    report_to: String,
    choices: StartChoices,
    account: Option<AgentAccount>,
}

impl LaunchPlan {
    fn wrap_prompt(&self, drive: &Drive, origin: &Origin) -> (String, Option<String>) {
        match origin {
            Origin::Agent {
                caller, caller_summary, qid, ..
            } => {
                let caller_meta = store::get_meta(&drive.paths, caller.source(), caller.id());
                let from_name = sender_display_name(&drive.paths, caller, caller_summary.as_ref(), caller_meta.as_ref());
                let wrapped = wrap_initial_agent_prompt(
                    &self.caller_ref,
                    &from_name,
                    &self.report_to,
                    self.account.as_ref(),
                    self.choices.permission.as_deref(),
                    self.choices.permission_source.as_str(),
                    &self.prompt,
                );
                (wrapped, qid.clone())
            }
            Origin::Schedule(run) => {
                let envelope = ScheduleEnvelope {
                    run: run.named(),
                    report_to: (!self.report_to.is_empty()).then_some(self.report_to.as_str()),
                    account: self.account.as_ref(),
                    permission: self.choices.permission.as_deref(),
                    permission_source: self.choices.permission_source.as_str(),
                };
                (wrap_schedule_prompt(&envelope, &self.prompt), None)
            }
        }
    }

    fn spawn_request(
        &self,
        account_choice: AccountChoice,
        acp_agent: Option<String>,
        message_id: Option<String>,
    ) -> (droppen_provider::models::ModelsQuery, SendOptions) {
        // The login the session runs under: an account's own model is what its
        // CLI runs when none is picked.
        let models_query = droppen_provider::models::ModelsQuery {
            source: self.source,
            account_id: self.account.as_ref().and_then(|account| account.id.clone()),
            acp_agent: acp_agent.clone(),
        };
        let options = SendOptions {
            model: self.choices.model.clone(),
            effort: self.choices.effort.clone(),
            permission: self.choices.permission.clone(),
            use_default_account: true,
            account: account_choice,
            message_id,
            acp_agent,
            ..SendOptions::default()
        };
        (models_query, options)
    }

    async fn register_spawned(&self, drive: &Drive, origin: &Origin, id: &str, message_id: Option<&str>) {
        // The new session's id is known only now, so its opening prompt goes on
        // record after the spawn; a first turn that ends before this is the one
        // `status::adopt` reports, and takes the record with it. A schedule is no
        // session waiting on the new one: its prompt starts a chain of its own.
        match origin {
            Origin::Agent { .. } => {
                super::status::note_bus_input(drive, self.source, id, message_id, &self.caller_ref);
            }
            Origin::Schedule(_) => {
                drive.agent_status.note_plugin_input(self.source, id, None);
            }
        }

        if let Some(ref title) = self.title {
            if let Err(error) = drive.titles.set(self.source, id, title).await {
                tracing::warn!(session = %id, %error, "agents: cannot set title on spawned session");
            }
        }
        if let Err(error) = drive
            .composer
            .record_start_choice(
                self.source,
                self.choices.model_rule,
                id,
                self.choices.model.as_deref(),
                self.choices.effort.as_deref(),
                self.choices.permission.as_deref(),
            )
            .await
        {
            tracing::warn!(session = %id, %error, "agents: cannot record start choices on spawned session");
        }
    }

    fn persist_lineage(&self, drive: &Drive, spawned: &SpawnedSession, created_at: String) {
        // Before the lineage, which is what makes the `reportTo` a watcher, so a
        // turn that ends in between finds both. Only sessions started from here
        // on are watched by default: lineage written before status receipts
        // existed has no such row.
        if self.status_receipts {
            super::status::set_receipts(&drive.paths, &spawned.session_ref, true);
        }
        store::save_meta(
            &drive.paths,
            self.source,
            &spawned.id,
            &AgentSessionMeta {
                created_by: self.caller_ref.clone(),
                report_to: self.report_to.clone(),
                created_at,
                cwd: Some(self.cwd.clone()),
                agent_name: spawned.agent_name.clone(),
                account: self.account.clone(),
                permission: self.choices.permission.clone(),
                permission_source: Some(self.choices.permission_source.as_str().to_string()),
            },
        );
    }

    fn record_audit(&self, drive: &Drive, session_ref: &str) {
        let account_note = self
            .account
            .as_ref()
            .map(|account| format!(", account={}", account.describe()))
            .unwrap_or_default();
        let account_line = self
            .account
            .as_ref()
            .map(|account| format!("account={}\n", account.id.as_deref().unwrap_or(LOCAL_ACCOUNT)))
            .unwrap_or_default();
        let perm_label = self.choices.permission.as_deref().unwrap_or("default");
        let perm_source = self.choices.permission_source.as_str();
        let audit_payload = format!(
            "source={}\ncwd={}\npermission={perm_label}\npermission_source={perm_source}\n{account_line}prompt={}",
            self.source, self.cwd, self.prompt
        );
        store::record_audit(
            &drive.paths,
            &AuditAction {
                caller_ref: &self.caller_ref,
                action: "start_session",
                target_ref: Some(session_ref),
                request_id: None,
                summary: &format!(
                    "started {} session in {} (permission={perm_label}, permission_source={perm_source}{account_note})",
                    self.source, self.cwd
                ),
                reason: None,
                content: &audit_payload,
            },
        );
    }

    async fn resolve_started_on(
        &self,
        drive: &Drive,
        models_query: &droppen_provider::models::ModelsQuery,
        id: &str,
        wait_for_cli_answer: bool,
    ) -> droppen_provider::models::StartedOn {
        // What the session runs on, as its CLI says: an ACP session's own word
        // once its first message set it, else what was picked — accepted, since
        // the start was — and an ACP agent's own default for what was not. Asked
        // last, as it may wait for that first message: a caller that gives up
        // meanwhile loses this answer, not the session's lineage or its record.
        match drive.providers.models(self.source).filter(|_| wait_for_cli_answer) {
            Some(models) => {
                models
                    .started_on(models_query, id, self.choices.model.as_deref(), self.choices.effort.as_deref())
                    .await
            }
            None => droppen_provider::models::StartedOn::picked(self.choices.model.as_deref(), self.choices.effort.as_deref()),
        }
    }

    fn into_response(self, spawned: SpawnedSession, started_on: droppen_provider::models::StartedOn) -> StartAgentSessionResponse {
        StartAgentSessionResponse {
            session_ref: spawned.session_ref,
            source: self.source,
            id: spawned.id,
            agent_name: spawned.agent_name,
            title: self.title.or(spawned.discovered_title),
            cwd: self.cwd,
            git_branch: spawned.git_branch,
            account: self.account,
            model: started_on.model,
            effort: started_on.effort,
            choice_confirmed: started_on.confirmed,
            model_confirmed: started_on.model_confirmed,
            permission: self.choices.permission,
            permission_source: self.choices.permission_source,
            created_by: self.caller_ref,
            report_to: self.report_to,
            duplicate: false,
        }
    }
}

/// Start the session `checked` describes, for `origin`.
pub(crate) async fn launch(
    drive: Arc<Drive>,
    global: Arc<GlobalFeed>,
    checked: Checked,
    status_receipts: bool,
    origin: Origin,
) -> Result<StartAgentSessionResponse, ApiError> {
    let drive = &drive;
    let caller_ref = origin.caller_ref();
    let report_to = origin.report_to(checked.report_to.as_deref());
    let choices = resolve_start_choices(drive, &checked, &origin).await;
    let mut reservation = reserve_start_slot(drive, &origin, &caller_ref).await?;

    let (account_choice, account) = match resolve_start_account(drive, checked.source, checked.account, choices.model.as_deref()).await {
        Ok(resolved) => resolved,
        Err(error) => {
            reservation.rollback();
            return Err(error);
        }
    };

    let plan = LaunchPlan {
        source: checked.source,
        cwd: checked.cwd,
        prompt: checked.prompt,
        title: checked.title,
        status_receipts,
        caller_ref,
        report_to,
        choices,
        account,
    };
    let (wrapped, qid) = plan.wrap_prompt(drive, &origin);
    let (models_query, options) = plan.spawn_request(account_choice, checked.acp_agent, qid);

    let id = match drive.providers.start_new_session(plan.source, &plan.cwd, &wrapped, &options).await {
        Ok(id) => {
            reservation.mark_spawned();
            id
        }
        Err(error) => {
            reservation.rollback();
            return Err(spawn_refusal(error, "cannot start session"));
        }
    };
    plan.register_spawned(drive, &origin, &id, options.message_id.as_deref()).await;

    // An agent waits for an answer that says what the session is called and
    // what it runs on, which its CLI may take seconds to say. A schedule has
    // no use for either, and its run is written down when this returns: it
    // asks once and waits for nothing, so that a stop meanwhile does not leave
    // a session no run knows of.
    let wait_for_cli_answer = matches!(origin, Origin::Agent { .. });
    let discovered = discover_spawned_metadata(drive, plan.source, &id, wait_for_cli_answer).await;
    let created_at = iso8601(std::time::SystemTime::now());
    let spawned = SpawnedSession::new(plan.source, id, discovered);
    plan.persist_lineage(drive, &spawned, created_at);
    reservation.commit();

    plan.record_audit(drive, &spawned.session_ref);
    global.request_refresh(Some((plan.source, &spawned.id)));
    drive.agent_status.invalidate();
    // Off the response path: a first turn that hit a limit may wait for the
    // rotation's decision.
    tokio::spawn({
        let (drive, source, id) = (drive.clone(), plan.source, spawned.id.clone());
        async move { super::status::adopt(&drive, source, &id).await }
    });

    let started_on = plan.resolve_started_on(drive, &models_query, &spawned.id, wait_for_cli_answer).await;
    Ok(plan.into_response(spawned, started_on))
}
