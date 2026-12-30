//! Target and caller resolution, peer projection, account selection, and input validation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use gotcha::axum::http::StatusCode;

use droppen_accounts::rest::iso_ms;
use droppen_accounts::store::{AccountKind, AccountProvider};
use droppen_http::error::ApiError;
use droppen_instance::paths::Paths;
use droppen_provider::permissions::Stored as StoredPermission;
use droppen_provider::questions::Stored as StoredQuestion;
use droppen_provider::SendOptions;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::{chats_cwd, ScopeFilter, SessionActivity, SessionScope, SessionStatus, SessionSummary, Source};

use super::super::store::{AgentSessionMeta, LOCAL_ACCOUNT};
use super::super::token::AgentsCaller;
use super::types::{AgentLiveState, AgentPeer};
use super::{MAX_REASON_CHARS, MAX_TITLE_CHARS};

/// Maximum character length of an `idempotencyKey`.
const MAX_IDEMPOTENCY_KEY_CHARS: usize = 128;

pub(in crate::agents) fn is_chat_path(paths: &Paths, candidate: &Path) -> bool {
    let chat_dir = chats_cwd(paths);
    if candidate == chat_dir {
        return true;
    }
    match (std::fs::canonicalize(candidate), std::fs::canonicalize(&chat_dir)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub(in crate::agents) fn is_chat(paths: &Paths, summary: &SessionSummary) -> bool {
    summary.cwd.0.as_deref().map(Path::new).is_some_and(|p| is_chat_path(paths, p))
}

/// Whether a listed summary is an owned, non-chat session driven by Droppen
/// (the reach shared by `validate_caller`, single-session `subscribe_status`,
/// and wildcard status subscriptions).
pub(in crate::agents) fn is_driven_readable_summary(paths: &Paths, summary: &SessionSummary) -> bool {
    summary.scope == SessionScope::Owned && !is_chat(paths, summary)
}

fn is_non_chat_resident(drive: &crate::Drive, source: Source, id: &str, meta: Option<&AgentSessionMeta>) -> bool {
    drive.providers.has_resident(source, id)
        && !meta
            .and_then(|m| m.cwd.as_deref())
            .is_some_and(|c| is_chat_path(&drive.paths, Path::new(c)))
}

async fn is_active_non_chat_resident(drive: &crate::Drive, source: Source, id: &str, meta: Option<&AgentSessionMeta>) -> bool {
    is_non_chat_resident(drive, source, id, meta) && !drive.transcripts.is_archived(&drive.paths, source, id).await
}

/// Whether `(source, id)` is an active, owned, non-chat session driven by
/// Droppen — either via a non-archived transcript summary or a freshly spawned
/// live resident whose transcript has not hit disk yet.
pub(in crate::agents) async fn is_driven_readable_session(drive: &crate::Drive, source: Source, id: &str) -> bool {
    if drive.transcripts.is_archived(&drive.paths, source, id).await {
        return false;
    }
    if let Some(summary) = drive.transcripts.find_summary(&drive.paths, source, id).await {
        return is_driven_readable_summary(&drive.paths, &summary);
    }
    let meta = super::super::store::get_meta(&drive.paths, source, id);
    is_non_chat_resident(drive, source, id, meta.as_ref())
}

pub(in crate::agents) fn can_receive(drive: &crate::Drive, summary: &SessionSummary) -> bool {
    if !is_driven_readable_summary(&drive.paths, summary) {
        return false;
    }
    drive.providers.send_block(summary).is_none()
}

pub(super) struct PendingIndex {
    perms: HashMap<String, i64>,
    questions: HashMap<String, i64>,
}

impl PendingIndex {
    pub(super) fn from_stores(perms: &[StoredPermission], questions: &[StoredQuestion]) -> Self {
        let mut perm_map = HashMap::new();
        for p in perms {
            perm_map
                .entry(p.session_id.clone())
                .and_modify(|ms: &mut i64| *ms = (*ms).min(p.created_ms))
                .or_insert(p.created_ms);
        }
        let mut q_map = HashMap::new();
        for q in questions {
            q_map
                .entry(q.session_id.clone())
                .and_modify(|ms: &mut i64| *ms = (*ms).min(q.created_ms))
                .or_insert(q.created_ms);
        }
        Self {
            perms: perm_map,
            questions: q_map,
        }
    }

    fn for_session(&self, drive: &crate::Drive, source: Source, id: &str) -> (bool, bool, Option<i64>) {
        let caps = drive.providers.capabilities(source);
        let perm_ms = caps.permissions.then(|| self.perms.get(id).copied()).flatten();
        let q_ms = caps.questions.then(|| self.questions.get(id).copied()).flatten();
        let waiting_ms = match (perm_ms, q_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        (perm_ms.is_some(), q_ms.is_some(), waiting_ms)
    }
}

fn live_state(status: SessionStatus, pending_permission: bool, pending_question: bool) -> AgentLiveState {
    if pending_permission {
        AgentLiveState::WaitingPermission
    } else if pending_question {
        AgentLiveState::WaitingQuestion
    } else {
        match status {
            SessionStatus::Running => AgentLiveState::Running,
            SessionStatus::Waiting => AgentLiveState::Waiting,
            SessionStatus::Idle => AgentLiveState::Idle,
        }
    }
}

/// What a cross-session message asks of the session it goes to.
///
/// No setting of its own: an unset one is "as it runs", which a running
/// process keeps through any replacement. What it does carry is the session's
/// own composer picks, for a provider that has no process to deliver to and
/// would otherwise start its CLI under the CLI's defaults
/// ([`SendOptions::picks`]). Only the session's own: the source default is the
/// latest pick from *some* session, and handing that to one that never chose
/// it is how a bypass picked in one session reached every other (#563).
///
/// None of this answers anything: delivering a message never routes through
/// `answer_question`, so it can never approve a tool permission or answer a
/// question meant for a person.
pub(in crate::agents) async fn bus_send_options(drive: &crate::Drive, source: Source, id: &str, file_path: Option<&Path>) -> SendOptions {
    let picks = drive.cold_picks_for(source, id, file_path, false).await;
    SendOptions {
        picks,
        ..SendOptions::default()
    }
}

pub(super) fn observe_owned_names(drive: &crate::Drive, sessions: &[&SessionSummary], _all_meta: &HashMap<String, AgentSessionMeta>) {
    for summary in sessions {
        if summary.scope == SessionScope::Owned && drive.providers.has_resident(summary.source, &summary.id) {
            if let Some(name) = summary.agent_name.as_deref() {
                droppen_sessions::agent_names::observe(&drive.paths, summary.source, &summary.id, name);
            }
        }
    }
}

pub(super) fn preferred_agent_name(
    summary: Option<&SessionSummary>,
    meta: Option<&AgentSessionMeta>,
    stored: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> Option<String> {
    stored
        .and_then(|names| names.primary())
        .map(str::to_owned)
        .or_else(|| meta.and_then(|m| m.agent_name.clone()).filter(|n| !n.is_empty()))
        .or_else(|| summary.and_then(|s| s.agent_name.clone()).filter(|n| !n.is_empty()))
}

pub(super) fn to_peer(
    drive: &crate::Drive,
    summary: &SessionSummary,
    pending: &PendingIndex,
    meta: Option<&AgentSessionMeta>,
    stored_names: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> (AgentPeer, Option<i64>) {
    let (pending_permission, pending_question, waiting_ms) = pending.for_session(drive, summary.source, &summary.id);
    let needs_user = pending_permission || pending_question;
    let state = live_state(summary.status, pending_permission, pending_question);
    let peer = AgentPeer {
        peer_ref: key_of(summary.source, &summary.id),
        source: summary.source,
        id: summary.id.clone(),
        scope: summary.scope,
        acp_agent: summary.acp_agent.clone(),
        agent_name: preferred_agent_name(Some(summary), meta, stored_names),
        title: summary.title.clone(),
        cwd: summary.cwd.0.clone().or_else(|| meta.and_then(|m| m.cwd.clone())),
        git_branch: summary.git_branch.0.clone(),
        status: summary.status,
        activity: summary.activity,
        state,
        pending_permission,
        pending_question,
        needs_user,
        waiting_since: waiting_ms.map(iso_ms),
        created_by: meta.map(|m| m.created_by.clone()),
        report_to: meta.map(|m| m.report_to.clone()),
        can_receive: can_receive(drive, summary),
        archived: false,
        updated_at: summary.updated_at.clone(),
    };
    (peer, waiting_ms)
}

pub(super) fn to_archived_peer(
    summary: &SessionSummary,
    meta: Option<&AgentSessionMeta>,
    stored_names: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> (AgentPeer, Option<i64>) {
    let peer = AgentPeer {
        peer_ref: key_of(summary.source, &summary.id),
        source: summary.source,
        id: summary.id.clone(),
        scope: summary.scope,
        acp_agent: summary.acp_agent.clone(),
        agent_name: preferred_agent_name(Some(summary), meta, stored_names),
        title: summary.title.clone(),
        cwd: summary.cwd.0.clone().or_else(|| meta.and_then(|m| m.cwd.clone())),
        git_branch: summary.git_branch.0.clone(),
        status: SessionStatus::Idle,
        activity: SessionActivity::Idle,
        state: AgentLiveState::Idle,
        pending_permission: false,
        pending_question: false,
        needs_user: false,
        waiting_since: None,
        created_by: meta.map(|m| m.created_by.clone()),
        report_to: meta.map(|m| m.report_to.clone()),
        can_receive: false,
        archived: true,
        updated_at: summary.updated_at.clone(),
    };
    (peer, None)
}

pub(super) fn fallback_self_peer(
    drive: &crate::Drive,
    caller: &AgentsCaller,
    pending: &PendingIndex,
    meta: Option<&AgentSessionMeta>,
    stored_names: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> AgentPeer {
    let (pending_permission, pending_question, waiting_ms) = pending.for_session(drive, caller.source(), caller.id());
    let needs_user = pending_permission || pending_question;
    let status = SessionStatus::Running;
    AgentPeer {
        peer_ref: caller.key(),
        source: caller.source(),
        id: caller.id().to_string(),
        scope: SessionScope::Owned,
        acp_agent: None,
        agent_name: preferred_agent_name(None, meta, stored_names),
        title: caller.key(),
        cwd: meta.and_then(|m| m.cwd.clone()),
        git_branch: None,
        status,
        activity: SessionActivity::Working,
        state: live_state(status, pending_permission, pending_question),
        pending_permission,
        pending_question,
        needs_user,
        waiting_since: waiting_ms.map(iso_ms),
        created_by: meta.map(|m| m.created_by.clone()),
        report_to: meta.map(|m| m.report_to.clone()),
        can_receive: true,
        archived: false,
        updated_at: meta.map(|m| m.created_at.clone()).unwrap_or_default(),
    }
}

/// The `from-name` a session's messages carry: its own name, never Droppen's.
///
/// `Droppen` is the name Droppen's own status receipts go by
/// ([`super::status`]), so a session that calls itself that — by agent name or
/// title — is named by its ref instead.
pub(super) fn sender_display_name(paths: &Paths, caller: &AgentsCaller, summary: Option<&SessionSummary>, meta: Option<&AgentSessionMeta>) -> String {
    let stored = droppen_sessions::agent_names::get(paths, caller.source(), caller.id());
    let name = chosen_display_name(caller, summary, meta, stored.as_ref());
    if super::status::is_reserved_name(&name) {
        caller.key()
    } else {
        name
    }
}

fn chosen_display_name(
    caller: &AgentsCaller,
    summary: Option<&SessionSummary>,
    meta: Option<&AgentSessionMeta>,
    stored: Option<&droppen_sessions::agent_names::StoredAgentNames>,
) -> String {
    if let Some(name) = preferred_agent_name(summary, meta, stored) {
        return name;
    }
    if let Some(summary) = summary {
        let prefix = summary
            .acp_agent
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| caller.source().as_str());
        let title = summary.title.trim();
        if !title.is_empty() {
            let short: String = title.chars().take(48).collect();
            return format!("{prefix}: {short}");
        }
        return prefix.to_string();
    }
    caller.key()
}

/// Target resolved across listed sessions or freshly spawned live residents.
pub(crate) enum ResolvedTarget {
    Summary(Box<SessionSummary>),
    FreshResident {
        source: Source,
        id: String,
        meta: Option<AgentSessionMeta>,
    },
}

impl ResolvedTarget {
    pub(crate) fn source(&self) -> Source {
        match self {
            ResolvedTarget::Summary(s) => s.source,
            ResolvedTarget::FreshResident { source, .. } => *source,
        }
    }

    pub(crate) fn id(&self) -> &str {
        match self {
            ResolvedTarget::Summary(s) => &s.id,
            ResolvedTarget::FreshResident { id, .. } => id,
        }
    }

    pub(crate) fn key(&self) -> String {
        key_of(self.source(), self.id())
    }

    pub(super) fn cwd(&self) -> Option<&str> {
        match self {
            ResolvedTarget::Summary(s) => s.cwd.0.as_deref(),
            ResolvedTarget::FreshResident { meta, .. } => meta.as_ref().and_then(|m| m.cwd.as_deref()),
        }
    }

    pub(super) fn file_path(&self) -> Option<&Path> {
        match self {
            ResolvedTarget::Summary(s) if !s.file_path.is_empty() => Some(Path::new(&s.file_path)),
            _ => None,
        }
    }
}

pub(super) fn stable_name_of<'a>(
    key: &str,
    all_names: &'a HashMap<String, droppen_sessions::agent_names::StoredAgentNames>,
    all_meta: &'a HashMap<String, AgentSessionMeta>,
) -> Option<&'a str> {
    all_names
        .get(key)
        .and_then(|stored| stored.primary())
        .or_else(|| all_meta.get(key).and_then(|m| m.agent_name.as_deref()).filter(|s| !s.is_empty()))
}

pub(super) fn is_live_name_claimed_by_other(
    key: &str,
    name: &str,
    all_names: &HashMap<String, droppen_sessions::agent_names::StoredAgentNames>,
    all_meta: &HashMap<String, AgentSessionMeta>,
) -> bool {
    all_names.iter().any(|(other_k, stored)| other_k != key && stored.primary() == Some(name))
        || all_meta
            .iter()
            .any(|(other_k, meta)| other_k != key && !all_names.contains_key(other_k) && meta.agent_name.as_deref() == Some(name))
}

/// Re-check disk for an active, non-chat live resident missed by [`listed`].
///
/// If no transcript exists yet, returns [`ResolvedTarget::FreshResident`].
/// If a transcript landed after [`listed`], admits it only when it satisfies
/// the list's eligibility rules (`scope`, non-chat, non-subagent) and applies
/// the live driver overlay. When the on-disk summary has no `cwd` yet (for
/// example a transcript whose opening lines precede its first `cwd` entry),
/// only a resident whose non-chat `meta.cwd` is already known is admitted so
/// an instant chat cannot slip through before its `cwd` is written.
async fn resolve_active_resident(
    drive: &crate::Drive,
    parsed: &AgentsCaller,
    trimmed: &str,
    scope: ScopeFilter,
    meta: Option<AgentSessionMeta>,
) -> Result<ResolvedTarget, ApiError> {
    let source = parsed.source();
    let id = parsed.id().to_string();
    if !is_active_non_chat_resident(drive, source, &id, meta.as_ref()).await {
        return Err(ApiError::not_found(format!("target session not found: {trimmed}")));
    }
    if let Some(mut summary) = drive.transcripts.find_summary(&drive.paths, source, &id).await {
        let has_known_non_chat_cwd = summary.cwd.0.as_deref().is_some_and(|c| !c.trim().is_empty())
            || meta.as_ref().and_then(|m| m.cwd.as_deref()).is_some_and(|c| !c.trim().is_empty());
        if has_known_non_chat_cwd && scope.admits(summary.scope) && !is_chat(&drive.paths, &summary) && summary.parent_id.0.is_none() {
            drive
                .providers
                .driver_states()
                .apply(&drive.transcripts, std::slice::from_mut(&mut summary));
            return Ok(ResolvedTarget::Summary(Box::new(summary)));
        }
        return Err(ApiError::not_found(format!("target session not found: {trimmed}")));
    }
    Ok(ResolvedTarget::FreshResident { source, id, meta })
}

/// Session snapshot and validated caller loaded once at the start of each
/// agent-bus handler.
pub(in crate::agents) struct AgentRequestCtx {
    pub(in crate::agents) scope: ScopeFilter,
    pub(in crate::agents) bindings: BTreeMap<String, String>,
    pub(in crate::agents) sessions: Vec<SessionSummary>,
    pub(in crate::agents) caller_summary: Option<SessionSummary>,
}

/// The sessions of `scope`, as the list has them, and the login each runs under.
pub(super) async fn listed(drive: &crate::Drive, scope: ScopeFilter) -> (BTreeMap<String, String>, Vec<SessionSummary>) {
    let bindings = drive.accounts.session_account_map().await;
    let drivers = drive.providers.driver_states();
    let sessions = drive
        .transcripts
        .list_and_filter(&drive.paths, &bindings, &drivers, None, None, scope)
        .await;
    (bindings, sessions)
}

impl AgentRequestCtx {
    pub(in crate::agents) async fn load(drive: &crate::Drive, caller: &AgentsCaller, scope: ScopeFilter) -> Result<Self, ApiError> {
        let (bindings, sessions) = listed(drive, scope).await;
        let caller_summary = validate_caller(drive, caller, Some(&sessions)).await?;
        Ok(Self {
            scope,
            bindings,
            sessions,
            caller_summary,
        })
    }
}

/// Unified target resolver supporting `<source>/<id>`, `agentName`, `@agentName`,
/// and freshly spawned live residents whose transcript has not hit disk yet.
pub(in crate::agents) async fn resolve_target(
    drive: &crate::Drive,
    target: &str,
    scope: ScopeFilter,
    sessions: &[&SessionSummary],
    all_meta: &HashMap<String, AgentSessionMeta>,
) -> Result<ResolvedTarget, ApiError> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("target is required"));
    }
    if let Some(parsed) = AgentsCaller::parse(trimmed) {
        if let Some(found) = sessions.iter().copied().find(|s| s.source == parsed.source() && s.id == parsed.id()) {
            return Ok(ResolvedTarget::Summary(Box::new(found.clone())));
        }
        let meta = all_meta.get(&key_of(parsed.source(), parsed.id())).cloned();
        return resolve_active_resident(drive, &parsed, trimmed, scope, meta).await;
    }

    let name = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if name.is_empty() {
        return Err(ApiError::bad_request("target is required"));
    }

    observe_owned_names(drive, sessions, all_meta);
    let all_names = droppen_sessions::agent_names::all(&drive.paths);

    // Tier 1: each session's single stable canonical name (`agent_names.primary`,
    // falling back to legacy `agent-meta.agent_name` when no canonical row
    // exists yet). Canonical names ALWAYS take precedence over ephemeral live
    // `<dir>-<2hex>` derived names (`unique canonical hit > unique live hit > 409`)
    // so another session rolling a colliding derived name in the same directory
    // can never silently hijack messages addressed to an offline canonical owner.
    let mut matches: Vec<ResolvedTarget> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    for summary in sessions {
        let k = key_of(summary.source, &summary.id);
        if stable_name_of(&k, &all_names, all_meta) == Some(name) && seen_keys.insert(k) {
            matches.push(ResolvedTarget::Summary(Box::new((*summary).clone())));
        }
    }

    // Fallback to `agent-meta` / persisted canonical name + live resident for
    // freshly spawned sessions whose transcript has not hit disk yet.
    for (k, meta) in all_meta {
        if stable_name_of(k, &all_names, all_meta) != Some(name) || seen_keys.contains(k) {
            continue;
        }
        let Some(parsed) = AgentsCaller::parse(k) else {
            continue;
        };
        if is_active_non_chat_resident(drive, parsed.source(), parsed.id(), Some(meta)).await {
            seen_keys.insert(k.clone());
            matches.push(ResolvedTarget::FreshResident {
                source: parsed.source(),
                id: parsed.id().to_string(),
                meta: Some(meta.clone()),
            });
        }
    }

    match matches.len() {
        1 => return Ok(matches.into_iter().next().expect("one canonical match")),
        n if n > 1 => {
            let mut refs: Vec<String> = matches.iter().map(ResolvedTarget::key).collect();
            refs.sort();
            return Err(ApiError::conflict(format!(
                "multiple sessions share agent name '{name}'; specify one of: {}",
                refs.join(", ")
            )));
        }
        _ => {}
    }

    // Tier 2: currently live derived peer name (`summary.agent_name`), ONLY
    // when no session (active OR archived) owns `name` as its canonical/meta
    // name. Allows reaching a running cold-resumed session by its current live
    // name without letting it shadow any active or archived canonical owner.
    let mut live_matches: Vec<ResolvedTarget> = Vec::new();
    let mut live_seen: HashSet<String> = HashSet::new();
    for summary in sessions {
        if summary.agent_name.as_deref() == Some(name) {
            let k = key_of(summary.source, &summary.id);
            if is_live_name_claimed_by_other(&k, name, &all_names, all_meta) {
                continue;
            }
            if live_seen.insert(k) {
                live_matches.push(ResolvedTarget::Summary(Box::new((*summary).clone())));
            }
        }
    }
    match live_matches.len() {
        1 => Ok(live_matches.into_iter().next().expect("one live match")),
        0 => Err(ApiError::not_found(format!("target agent not found: {trimmed}"))),
        _ => {
            let mut refs: Vec<String> = live_matches.iter().map(ResolvedTarget::key).collect();
            refs.sort();
            Err(ApiError::conflict(format!(
                "multiple live sessions share agent name '{name}'; specify one of: {}",
                refs.join(", ")
            )))
        }
    }
}

/// Verify that the authenticated caller belongs to an active, owned, non-chat
/// session on this Droppen instance.
pub(in crate::agents) async fn validate_caller(
    drive: &crate::Drive,
    caller: &AgentsCaller,
    listed: Option<&[SessionSummary]>,
) -> Result<Option<SessionSummary>, ApiError> {
    let forbidden = || ApiError::new(StatusCode::FORBIDDEN, "caller session is not allowed on the agent bus");
    if let Some(sessions) = listed {
        if let Some(summary) = sessions
            .iter()
            .find(|s| s.source == caller.source() && s.id == caller.id() && is_driven_readable_summary(&drive.paths, s))
        {
            return Ok(Some(summary.clone()));
        }
    }
    if let Some(summary) = drive.transcripts.find_summary(&drive.paths, caller.source(), caller.id()).await {
        if is_driven_readable_summary(&drive.paths, &summary) {
            return Ok(Some(summary));
        }
        return Err(forbidden());
    }
    if !drive.transcripts.is_archived(&drive.paths, caller.source(), caller.id()).await && drive.providers.has_resident(caller.source(), caller.id())
    {
        return Ok(None);
    }
    Err(forbidden())
}

pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

pub(super) fn parse_rfc3339_filter(raw: Option<&str>) -> Result<Option<chrono::DateTime<chrono::FixedOffset>>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(Some)
        .map_err(|_| ApiError::bad_request("invalid updatedSince: expected ISO-8601 / RFC 3339 timestamp"))
}

pub(super) fn validate_reason(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("reason is required"));
    }
    if trimmed.chars().count() > MAX_REASON_CHARS {
        return Err(ApiError::bad_request(format!("reason exceeds the {MAX_REASON_CHARS} character limit")));
    }
    Ok(trimmed.to_string())
}

pub(super) fn validate_idempotency_key(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_IDEMPOTENCY_KEY_CHARS {
        return Err(ApiError::bad_request(format!(
            "idempotencyKey must be 1..={MAX_IDEMPOTENCY_KEY_CHARS} characters"
        )));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_ascii_control()) {
        return Err(ApiError::bad_request("idempotencyKey must not contain whitespace or control characters"));
    }
    Ok(trimmed.to_string())
}

/// What `start_session`'s `account` asked for, checked against the stored accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AccountPick {
    /// Absent: wherever New Session starts a session that names no account.
    Unset,
    /// `null` or `"local"`: the CLI's own login.
    Local,
    /// A stored account of the session's CLI.
    Account { id: String, name: String },
}

/// `start_session`'s `account`, read the way `POST /api/sessions/new` reads
/// `accountId` — absent, `null` for the local login, or an account — and
/// refused up front for what that route's spawn would refuse: an account
/// nothing names, or one that logs in the other CLI. Refused before a start
/// slot is taken, so a typo costs the caller nothing.
///
/// A name stands for the id while exactly one account of the session's CLI
/// carries it; `local` always means the CLI's own login.
pub(super) async fn account_pick(drive: &crate::Drive, source: Source, raw: Option<Option<&str>>) -> Result<AccountPick, ApiError> {
    let provider = AccountProvider::of(source);
    let wanted = match raw {
        None => return Ok(AccountPick::Unset),
        Some(None) => {
            let Some(provider) = provider else {
                return Ok(AccountPick::Local);
            };
            let stored = drive.accounts.list().await;
            let Some(local_account) = stored
                .into_iter()
                .find(|account| account.provider == provider && account.kind == AccountKind::Local)
            else {
                return Err(ApiError::bad_request(format!(
                    "no local login account is configured for {}; add one in Settings or pick an account from list_accounts",
                    provider.label()
                )));
            };
            return Ok(AccountPick::Account {
                id: local_account.id,
                name: local_account.label,
            });
        }
        Some(Some(raw)) => raw.trim(),
    };
    // An empty pick is a malformed one, as the UI's `accountId` schema has it:
    // the default is asked for by leaving `account` out.
    if wanted.is_empty() {
        return Err(ApiError::bad_request(
            "account is empty: leave it out for the default account, or pass \"local\" or null for the CLI's own login",
        ));
    }
    let local = wanted.eq_ignore_ascii_case(LOCAL_ACCOUNT);
    let Some(provider) = provider else {
        return if local {
            Ok(AccountPick::Local)
        } else {
            Err(ApiError::bad_request(
                "an ACP agent runs on its own configuration: account is only for claude, codex, and agy sessions",
            ))
        };
    };
    let stored = drive.accounts.list().await;
    if local {
        // "local" is always an alias for the provider's `AccountKind::Local`
        // account (even after it is renamed). Once the local-login account is
        // removed, both `null` and `"local"` are refused with 400. If another
        // non-local account is also labelled "local", refuse as ambiguous so
        // callers disambiguate by UUID or pass `null` for the local-login account.
        let Some(local_account) = stored
            .iter()
            .find(|account| account.provider == provider && account.kind == AccountKind::Local)
        else {
            return Err(ApiError::bad_request(format!(
                "no local login account is configured for {}; add one in Settings or pick an account from list_accounts",
                provider.label()
            )));
        };
        let other_labelled: Vec<&str> = stored
            .iter()
            .filter(|account| {
                account.provider == provider && account.kind != AccountKind::Local && account.label.trim().eq_ignore_ascii_case(LOCAL_ACCOUNT)
            })
            .map(|account| account.id.as_str())
            .collect();
        if !other_labelled.is_empty() {
            return Err(ApiError::bad_request(format!(
                "\"local\" is ambiguous: it is an alias for the {} local-login account and also the name of {} account {}; pick that account by its id, or pass null for the local-login account",
                provider.label(),
                provider.label(),
                other_labelled.join(", ")
            )));
        }
        return Ok(AccountPick::Account {
            id: local_account.id.clone(),
            name: local_account.label.clone(),
        });
    }
    let shown = truncate_chars(wanted, MAX_TITLE_CHARS);
    let by_id = droppen_accounts::store::is_uuid(wanted);
    let (own, other): (Vec<_>, Vec<_>) = stored
        .into_iter()
        .filter(|account| {
            if by_id {
                account.id.eq_ignore_ascii_case(wanted)
            } else {
                account.label.trim().eq_ignore_ascii_case(wanted)
            }
        })
        .partition(|account| account.provider == provider);
    match own.as_slice() {
        [account] => Ok(AccountPick::Account {
            id: account.id.clone(),
            name: account.label.clone(),
        }),
        [] if !other.is_empty() => Err(droppen_accounts::provider_mismatch()),
        [] => Err(ApiError::bad_request(format!(
            "unknown account: {shown}; list_accounts names the accounts start_session can use"
        ))),
        several => Err(ApiError::bad_request(format!(
            "more than one {} account is named {shown}; pass its id instead: {}",
            provider.label(),
            several.iter().map(|account| account.id.as_str()).collect::<Vec<_>>().join(", ")
        ))),
    }
}
