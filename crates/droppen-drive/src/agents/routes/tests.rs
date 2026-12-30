//! Comprehensive unit tests for the local agent bus HTTP handlers and guardrails.

use super::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use droppen_accounts::login::Logins;
use droppen_auth::{Auth, LoopbackCredentials};
use droppen_base::text::sha256_hex;
use droppen_http::config::AuthSettings;
use droppen_http::openapi_ext::Optional;
use droppen_instance::instance::{InstanceDirs, DEFAULT_INSTANCE};
use droppen_instance::paths::ClaudeRoot;
use droppen_provider::models::{ModelList, ModelListSource, ModelRule, Models, ModelsQuery, PermissionModeInfo};
use droppen_provider::permissions::{PermissionSpec, CLAUDE_ALLOW, CLAUDE_ALLOW_ALWAYS, CLAUDE_DENY};
use droppen_provider::{
    AnswerOutcome, Capabilities, DriverStatesBuilder, InjectError, InjectionRegistry, PermissionOutcome, PermissionReply, Phase, Provider,
    ProviderRegistry, ProviderRuns, QueueOutcome, Reply, ResidentState, Run, RunHost, SendTo, Sent, SpawnGate, StartAt,
};
use droppen_sessions::context::ContextUsage;
use droppen_sessions::delivery::{PermissionOption, PermissionOptionKind, PermissionState, QuestionState};
use droppen_sessions::util::TranscriptItem;
use droppen_sessions::{CliChoice, Injection, TranscriptSources, Transcripts};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

use crate::composer_prefs::ComposerChoice;
use crate::routes::{answer_question, send_message, AnswerQuestion, AnswerValue, QuestionPath, SendMessage};
use crate::Drive;

/// `[agents] approvals`, on and off.
mod approvals;
/// A send's delivery, settled whatever becomes of its caller.
mod delivery;
/// Who hears that a schedule's runs fail, and what archiving a session leaves
/// of the schedules that go to it, on this harness.
mod schedule_failures;
/// Schedules that send a message to a session, on this harness.
mod scheduled_messages;
/// A session's schedules, on this harness.
mod schedules;
/// Status receipts, on this harness.
mod status;

#[derive(Clone)]
struct MockSession {
    source: Source,
    id: String,
    scope: SessionScope,
    cwd: Option<String>,
    parent_id: Option<String>,
    file: PathBuf,
    agent_name: Option<String>,
    status: SessionStatus,
    updated_at: String,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct RecordedStart {
    source: Source,
    cwd: String,
    text: String,
    permission: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    account: droppen_provider::AccountChoice,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct RecordedPermissionReply {
    session_id: String,
    request_id: String,
    reply: PermissionReply,
    by: Option<String>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct RecordedQuestionReply {
    session_id: String,
    request_id: String,
    reply: Reply,
    by: Option<String>,
}

/// The model, effort and permission a send asked for.
type Settings = (Option<String>, Option<String>, Option<String>);

/// What a send asked for, and the picks it carried for a start.
type Delivered = (String, Settings, droppen_provider::Picks);

struct UnarchiveGate {
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
    outcome: MockUnarchiveOutcome,
}

enum MockUnarchiveOutcome {
    Ok,
    Err(String),
    Panic(&'static str),
}

#[derive(Default)]
struct HarnessConfig {
    sessions: HashMap<(Source, String), MockSession>,
    archived: HashSet<(Source, String)>,
    residents: HashSet<(Source, String)>,
    busy_sessions: HashSet<(Source, String)>,
    queues: HashMap<(Source, String), Vec<droppen_sessions::QueuedMessage>>,
    refuse_steer_for: HashMap<(Source, String), String>,
    /// Sessions `Run::send_block` refuses, and why: their agent was removed.
    blocked: HashMap<(Source, String), String>,
    /// What `TranscriptReader::live_block` says of a session no driver holds:
    /// it is open in a terminal.
    live_block: Option<String>,
    interrupted_sessions: Vec<(Source, String)>,
    acp_permissions: HashMap<String, Vec<String>>,
    /// The modes of an ACP agent its provider claims to know; the real one, none.
    acp_known: Vec<String>,
    open_questions: HashMap<String, String>,
    fail_send: bool,
    fail_start: bool,
    next_start_seq: usize,
    spawn_creates_transcript: bool,
    spawn_agent_name: Option<String>,
    delivered_texts: Vec<(String, String)>,
    /// What each delivered send asked for, by session.
    delivered_settings: Vec<Delivered>,
    starts: Vec<RecordedStart>,
    permission_replies: Vec<RecordedPermissionReply>,
    question_replies: Vec<RecordedQuestionReply>,
    /// Whether the provider moves sessions between accounts on a limit.
    rotations: bool,
    /// Sessions minding a background task between turns.
    background: HashSet<(Source, String)>,
    /// Sessions for which `Run::archive` was invoked.
    archive_calls: Vec<(Source, String)>,
    /// Sessions whose `Run::archive` succeeds even when the stale summary /
    /// mirror still reports busy (simulating turn-end wrap-up or finish).
    archive_allow_stale_busy: HashSet<(Source, String)>,
    /// Non-resident sessions with a running legacy injection (`is_running == true`
    /// while `resident() == None`).
    legacy_running_runs: HashSet<(Source, String)>,
    /// Optional synchronization gate per session for `MockProvider::archive_inner`,
    /// mirroring a real detached provider completion that outlives a cancelled
    /// HTTP/MCP handler. Tuple is `(entered_tx, release_rx)`.
    archive_gates: HashMap<(Source, String), (tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>,
    /// Optional synchronization gate per session for `MockProvider::unarchive`,
    /// pausing inside the provider future while `SpawnGate` is held.
    unarchive_gates: HashMap<(Source, String), UnarchiveGate>,
    /// A gate per session for `MockProvider::send`, `(entered_tx, release_rx)`:
    /// the send says it began, and hands the message over once released, as a
    /// target whose agent has to start first does — or is refused then, when
    /// sends fail by that time. Its future dropped before then, nothing is
    /// handed over.
    send_gates: HashMap<(Source, String), (tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>,
    /// A gate per session for `MockReader::find`, `(entered_tx, release_rx)`:
    /// the next lookup of the session says it began, and finds it once
    /// released, as a slow read of its transcript does.
    find_gates: HashMap<(Source, String), (tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>,
}

struct MockReader {
    source: Source,
    cfg: Arc<Mutex<HarnessConfig>>,
}

impl MockReader {
    fn summary(&self, id: &str) -> Option<SessionSummary> {
        self.summary_filtered(id, false)
    }

    fn summary_filtered(&self, id: &str, only_archived: bool) -> Option<SessionSummary> {
        let cfg = self.cfg.lock().unwrap();
        let is_archived = cfg.archived.contains(&(self.source, id.to_string()));
        if is_archived != only_archived {
            return None;
        }
        let s = cfg.sessions.get(&(self.source, id.to_string()))?;
        let size = std::fs::metadata(&s.file).ok()?.len();
        let row = serde_json::json!({
            "pinned": false,
            "id": s.id,
            "source": s.source.as_str(),
            "scope": match s.scope { SessionScope::Owned => "owned", SessionScope::External => "external" },
            "server": "local",
            "title": format!("session {}", s.id),
            "cwd": s.cwd,
            "repoKey": null,
            "gitBranch": "main",
            "updatedAt": s.updated_at,
            "createdAt": "2026-10-10T00:00:00.000Z",
            "sizeBytes": size,
            "filePath": s.file.to_string_lossy(),
            "status": match s.status {
                SessionStatus::Idle => "idle",
                SessionStatus::Running => "running",
                SessionStatus::Waiting => "waiting",
            },
            "activity": match s.status {
                SessionStatus::Running => "working",
                _ => "idle",
            },
            "resident": null,
            "claudeRoot": null,
            "accountId": null,
            "attentionAt": null,
            "unread": false,
            "unreadCount": 0,
            "acpAgent": null,
            "agentName": s.agent_name,
            "parentId": s.parent_id,
        });
        Some(serde_json::from_value(row).expect("summary"))
    }
}

impl Transcripts for MockReader {
    fn source(&self) -> Source {
        self.source
    }
    fn list<'a>(&'a self, _: &'a Paths, _: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        let ids: Vec<String> = self
            .cfg
            .lock()
            .unwrap()
            .sessions
            .keys()
            .filter(|(src, _)| *src == self.source)
            .map(|(_, id)| id.clone())
            .collect();
        let out = ids
            .into_iter()
            .filter_map(|id| self.summary(&id))
            .filter(|summary| summary.parent_id.0.is_none())
            .collect();
        Box::pin(std::future::ready(out))
    }
    fn list_archived<'a>(&'a self, _: &'a Paths, _: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        let ids: Vec<String> = self
            .cfg
            .lock()
            .unwrap()
            .sessions
            .keys()
            .filter(|(src, _)| *src == self.source)
            .map(|(_, id)| id.clone())
            .collect();
        let out = ids.into_iter().filter_map(|id| self.summary_filtered(&id, true)).collect();
        Box::pin(std::future::ready(out))
    }
    fn find<'a>(&'a self, _: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<SessionSummary>> {
        let gate = self.cfg.lock().unwrap().find_gates.remove(&(self.source, id.to_string()));
        Box::pin(async move {
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.await;
            }
            self.summary(id)
        })
    }
    fn is_archived<'a>(&'a self, _: &'a Paths, id: &'a str) -> BoxFuture<'a, bool> {
        let archived = self.cfg.lock().unwrap().archived.contains(&(self.source, id.to_string()));
        Box::pin(std::future::ready(archived))
    }
    fn find_root<'a>(&'a self, _: &'a Paths, _: &'a str) -> BoxFuture<'a, Option<ClaudeRoot>> {
        Box::pin(std::future::ready(None))
    }
    fn parse<'a>(&'a self, _: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, std::io::Result<Vec<TranscriptItem>>> {
        Box::pin(async move {
            let text = tokio::fs::read_to_string(file_path).await?;
            Ok(text.lines().map(|l| TranscriptItem::user_text(l, None)).collect())
        })
    }
    fn cli_choice<'a>(&'a self, _: &'a Path) -> BoxFuture<'a, Option<CliChoice>> {
        Box::pin(std::future::ready(None))
    }
    fn context<'a>(&'a self, _: &'a Path) -> BoxFuture<'a, Option<ContextUsage>> {
        Box::pin(std::future::ready(None))
    }
    /// A line `{"assistant": "<text>"}` is the assistant speaking; every other
    /// line, the plain text the harness writes above all, says nothing.
    fn spoken_texts(&self, entry: &Map<String, Value>) -> Vec<String> {
        entry
            .get("assistant")
            .and_then(Value::as_str)
            .map(|text| vec![text.to_string()])
            .unwrap_or_default()
    }
    fn external_reason(&self) -> String {
        "external".to_string()
    }
    fn live_block(&self, _: SessionStatus) -> Option<String> {
        self.cfg.lock().unwrap().live_block.clone()
    }
    fn foreign_sessions(&self) -> bool {
        false
    }
    fn on_owned<'a>(&'a self, _: &'a Paths, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }
    fn watch_dirs<'a>(&'a self, _: &'a Paths) -> BoxFuture<'a, Vec<PathBuf>> {
        Box::pin(std::future::ready(Vec::new()))
    }
    fn has_own_sessions<'a>(&'a self, _: &'a Paths) -> BoxFuture<'a, bool> {
        Box::pin(std::future::ready(true))
    }
}

struct MockRuns {
    source: Source,
    host: Arc<RunHost>,
    cfg: Arc<Mutex<HarnessConfig>>,
}

impl ProviderRuns for MockRuns {
    fn source(&self) -> Source {
        self.source
    }
    fn host(&self) -> &Arc<RunHost> {
        &self.host
    }
    fn add_to(&self, builder: &mut DriverStatesBuilder) {
        let cfg = self.cfg.lock().unwrap();
        for (source, id) in &cfg.residents {
            if *source != self.source {
                continue;
            }
            let key = (*source, id.clone());
            let queued_messages = cfg.queues.get(&key).cloned().unwrap_or_default();
            let phase = if cfg.busy_sessions.contains(&key) { Phase::Working } else { Phase::Idle };
            let state = ResidentState {
                phase,
                stalled: false,
                queued: queued_messages.len(),
                queued_messages,
                background: usize::from(cfg.background.contains(&key)),
                tasks: Vec::new(),
                awaiting_background: false,
                turn_started_at: None,
                question: None,
                permission: None,
                model: None,
                turbo: None,
                permission_mode: None,
                requested_permission_mode: None,
                scheduled: None,
            };
            builder.resident(self.host.key_of(*source, id), state.into());
        }
    }
    fn cli_name(&self) -> &'static str {
        "mock"
    }
}

struct MockProvider {
    source: Source,
    runs: Arc<MockRuns>,
    cfg: Arc<Mutex<HarnessConfig>>,
}

impl Provider for MockProvider {
    fn source(&self) -> Source {
        self.source
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            questions: self.source == Source::Claude,
            permissions: matches!(self.source, Source::Claude | Source::Acp),
            rotations: self.cfg.lock().unwrap().rotations,
            schedules: true,
            ..Capabilities::default()
        }
    }
    fn run(&self) -> &dyn Run {
        self
    }
    fn runs(&self) -> Arc<dyn ProviderRuns> {
        self.runs.clone()
    }
    fn models(&self) -> &dyn Models {
        self
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Models for MockProvider {
    fn list<'a>(&'a self, query: &'a ModelsQuery) -> BoxFuture<'a, Result<ModelList, String>> {
        if let Some(agent) = query.acp_agent.as_deref() {
            let cfg = self.cfg.lock().unwrap();
            if let Some(modes) = cfg.acp_permissions.get(agent) {
                let permissions = modes
                    .iter()
                    .map(|id| PermissionModeInfo {
                        id: id.clone(),
                        label: Optional(None),
                        description: Optional(None),
                        dangerous: Optional(droppen_provider::models::is_dangerous_permission(id).then_some(true)),
                    })
                    .collect();
                return Box::pin(std::future::ready(Ok(ModelList {
                    models: Vec::new(),
                    source: ModelListSource::Cache,
                    hidden: None.into(),
                    permissions: Some(permissions).into(),
                    default_permission: None.into(),
                })));
            }
        }
        Box::pin(std::future::ready(Err("none".into())))
    }
    fn ids<'a>(&'a self, _: Option<&'a str>) -> BoxFuture<'a, Vec<String>> {
        Box::pin(std::future::ready(Vec::new()))
    }
    fn accepted_efforts<'a>(&'a self, _: Option<&'a str>) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(std::future::ready(None))
    }
    // As each CLI's own provider names them, so that a test here sees what a
    // server does: Claude's without `default`, an ACP agent's not at all.
    fn permission_is_known(&self, permission: &str) -> bool {
        if self.source == Source::Acp {
            return self.cfg.lock().unwrap().acp_known.iter().any(|known| known == permission);
        }
        let known: &[&str] = match self.source {
            Source::Claude => &["acceptEdits", "auto", "plan", "dontAsk", "bypassPermissions"],
            Source::Codex => &["auto", "workspace-write", "read-only", "full-access", "danger-full-access", "bypass-all"],
            Source::Agy => &["accept-edits", "auto", "plan", "default", "turbo"],
            Source::Acp => &[],
        };
        known.contains(&permission)
    }
    fn permission_asks_every_time(&self, permission: &str) -> bool {
        self.source == Source::Claude && permission == "default"
    }
    fn account_model<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(std::future::ready(None))
    }
    fn model_rule(&self) -> ModelRule {
        ModelRule::NAMED
    }
}

impl MockProvider {
    /// Hand `to` over, as the target's process takes it: refused when sends
    /// fail, queued behind a busy session's turn.
    fn send_now(&self, to: &SendTo<'_>) -> Result<Sent, InjectError> {
        let mut cfg = self.cfg.lock().unwrap();
        if cfg.fail_send {
            return Err(InjectError::message("simulated send failure"));
        }
        cfg.delivered_texts.push((to.id.to_string(), to.text.to_string()));
        cfg.delivered_settings.push((
            to.id.to_string(),
            (to.options.model.clone(), to.options.effort.clone(), to.options.permission.clone()),
            to.options.picks.clone(),
        ));
        let key = (self.source, to.id.to_string());
        if cfg.busy_sessions.contains(&key) {
            cfg.residents.insert(key.clone());
            let qid = to.options.message_id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            // As a driver does: the head is behind what the CLI already has,
            // and the turn in flight is stopped as the message lands.
            let queue = cfg.queues.entry(key.clone()).or_default();
            let head = queue.iter().take_while(|msg| msg.steered).count();
            let at = to.options.placement().index(head, queue.len());
            queue.insert(
                at,
                droppen_sessions::QueuedMessage {
                    id: qid,
                    text: to.text.to_string(),
                    steered: false,
                },
            );
            if to.options.interrupt {
                cfg.interrupted_sessions.push(key);
            }
            return Ok(Sent {
                queued: true,
                position: Some(at + 1),
                interrupted: to.options.interrupt,
            });
        }
        Ok(Sent::default())
    }
}

impl Run for MockProvider {
    fn check_start(&self, acp_agent: Option<&str>) -> Result<(), ApiError> {
        match (self.source, acp_agent) {
            (Source::Acp, Some(a)) if !a.trim().is_empty() => Ok(()),
            (Source::Acp, _) => Err(ApiError::bad_request("acpAgent is required for ACP sessions")),
            (_, None) => Ok(()),
            (_, Some(_)) => Err(ApiError::bad_request("acpAgent is only for ACP sessions")),
        }
    }
    fn send_block(&self, summary: &SessionSummary) -> Option<String> {
        let key = (summary.source, summary.id.clone());
        self.cfg.lock().unwrap().blocked.get(&key).cloned()
    }
    fn send<'a>(&'a self, _: &'a SpawnGate, to: SendTo<'a>) -> BoxFuture<'a, Result<Sent, InjectError>> {
        let gate = self.cfg.lock().unwrap().send_gates.remove(&(self.source, to.id.to_string()));
        if let Some((entered_tx, release_rx)) = gate {
            return Box::pin(async move {
                let _ = entered_tx.send(());
                let _ = release_rx.await;
                self.send_now(&to)
            });
        }
        Box::pin(std::future::ready(self.send_now(&to)))
    }
    fn start<'a>(&'a self, _: &'a SpawnGate, at: StartAt<'a>) -> BoxFuture<'a, Result<String, InjectError>> {
        let mut cfg = self.cfg.lock().unwrap();
        if cfg.fail_start {
            return Box::pin(std::future::ready(Err(InjectError::message("simulated start failure"))));
        }
        cfg.next_start_seq += 1;
        let id = format!("spawned-{}", cfg.next_start_seq);
        cfg.starts.push(RecordedStart {
            source: self.source,
            cwd: at.cwd.to_string(),
            text: at.text.to_string(),
            permission: at.options.permission.clone(),
            model: at.options.model.clone(),
            effort: at.options.effort.clone(),
            account: at.options.account.clone(),
        });
        cfg.residents.insert((self.source, id.clone()));
        if cfg.spawn_creates_transcript {
            let file = self.runs.host.paths.home.join(format!("{id}.jsonl"));
            let _ = std::fs::write(&file, format!("{}\n", at.text));
            let agent_name = cfg.spawn_agent_name.clone();
            cfg.sessions.insert(
                (self.source, id.clone()),
                MockSession {
                    source: self.source,
                    id: id.clone(),
                    scope: SessionScope::Owned,
                    cwd: Some(at.cwd.to_string()),
                    parent_id: None,
                    file,
                    agent_name,
                    status: SessionStatus::Running,
                    updated_at: "2026-10-10T00:00:00.000Z".to_string(),
                },
            );
        }
        Box::pin(std::future::ready(Ok(id)))
    }
    fn injection(&self, id: &str) -> Option<Injection> {
        let cfg = self.cfg.lock().unwrap();
        let key = (self.source, id.to_string());
        cfg.legacy_running_runs.contains(&key).then(|| Injection {
            state: droppen_sessions::InjectionRunState::Running,
            error: droppen_http::openapi_ext::Nullable(None),
            interrupted: false,
            started_at: "2026-10-10T01:01:00.000Z".to_string(),
            finished_at: droppen_http::openapi_ext::Nullable(None),
        })
    }
    fn resident(&self, id: &str) -> Option<ResidentState> {
        let cfg = self.cfg.lock().unwrap();
        let key = (self.source, id.to_string());
        cfg.residents.contains(&key).then(|| {
            let queued_messages = cfg.queues.get(&key).cloned().unwrap_or_default();
            let phase = if cfg.busy_sessions.contains(&key) { Phase::Working } else { Phase::Idle };
            ResidentState {
                phase,
                stalled: false,
                queued: queued_messages.len(),
                queued_messages,
                background: usize::from(cfg.background.contains(&key)),
                tasks: Vec::new(),
                awaiting_background: false,
                turn_started_at: None,
                question: None,
                permission: None,
                model: None,
                turbo: None,
                permission_mode: None,
                requested_permission_mode: None,
                scheduled: None,
            }
        })
    }
    fn open_question(&self, id: &str) -> Option<String> {
        self.cfg.lock().unwrap().open_questions.get(id).cloned()
    }
    fn answer_question<'a>(&'a self, id: &'a str, request_id: &'a str, reply: Reply, by: Option<String>) -> BoxFuture<'a, AnswerOutcome> {
        self.cfg.lock().unwrap().question_replies.push(RecordedQuestionReply {
            session_id: id.to_string(),
            request_id: request_id.to_string(),
            reply: reply.clone(),
            by: by.clone(),
        });
        let answer = match reply {
            Reply::Answer(a) => Some(a),
            Reply::Dismiss => None,
        };
        let store = self.runs.host.questions();
        let now = droppen_provider::questions::now_ms();
        let outcome = match store.resolve(
            request_id,
            &[QuestionState::Pending],
            QuestionState::Answered,
            answer.as_ref(),
            droppen_provider::questions::Resolution {
                delivery: None,
                by: by.as_deref(),
                now,
            },
        ) {
            Ok(q) => {
                self.cfg.lock().unwrap().open_questions.remove(id);
                AnswerOutcome::Delivered(q.wire())
            }
            Err(Some(q)) => AnswerOutcome::Resolved(q.wire()),
            Err(None) => AnswerOutcome::Unknown,
        };
        Box::pin(std::future::ready(outcome))
    }
    fn respond_permission<'a>(
        &'a self,
        id: &'a str,
        request_id: &'a str,
        reply: PermissionReply,
        by: Option<String>,
    ) -> BoxFuture<'a, PermissionOutcome> {
        self.cfg.lock().unwrap().permission_replies.push(RecordedPermissionReply {
            session_id: id.to_string(),
            request_id: request_id.to_string(),
            reply: reply.clone(),
            by: by.clone(),
        });
        let (to, selected) = match &reply {
            PermissionReply::Select(opt) => (PermissionState::Resolved, Some(opt.as_str())),
            PermissionReply::DenyWithReason { option_id: Some(opt), .. } => (PermissionState::Resolved, Some(opt.as_str())),
            PermissionReply::DenyWithReason { option_id: None, .. } | PermissionReply::Cancel => (PermissionState::Cancelled, None),
        };
        let store = self.runs.host.permissions();
        let now = droppen_provider::permissions::now_ms();
        let outcome = match store.resolve(
            request_id,
            to,
            selected,
            droppen_provider::permissions::Resolution {
                delivery: None,
                by: by.as_deref(),
                now,
            },
        ) {
            Ok(p) => PermissionOutcome::Delivered(p.wire()),
            Err(Some(p)) => PermissionOutcome::Resolved(p.wire()),
            Err(None) => PermissionOutcome::Unknown,
        };
        Box::pin(std::future::ready(outcome))
    }
    fn schedule_busy(&self, _: &str) -> Option<&'static str> {
        None
    }
    fn drop_queued<'a>(&'a self, id: &'a str, qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        let mut cfg = self.cfg.lock().unwrap();
        let key = (self.source, id.to_string());
        if !cfg.residents.contains(&key) {
            return Box::pin(std::future::ready(QueueOutcome::NoResident));
        }
        let outcome = match cfg.queues.get_mut(&key) {
            Some(queue) => match queue.iter().position(|msg| msg.id == qid) {
                Some(idx) if queue[idx].steered => QueueOutcome::AlreadySteered,
                Some(idx) => {
                    queue.remove(idx);
                    QueueOutcome::Done
                }
                None => QueueOutcome::Unknown,
            },
            None => QueueOutcome::Unknown,
        };
        Box::pin(std::future::ready(outcome))
    }
    fn steer_queued<'a>(&'a self, id: &'a str, qid: &'a str) -> BoxFuture<'a, QueueOutcome> {
        let mut cfg = self.cfg.lock().unwrap();
        let key = (self.source, id.to_string());
        if !cfg.residents.contains(&key) {
            return Box::pin(std::future::ready(QueueOutcome::NoResident));
        }
        if let Some(reason) = cfg.refuse_steer_for.get(&key).cloned() {
            return Box::pin(std::future::ready(QueueOutcome::Refused { reason }));
        }
        let outcome = match cfg.queues.get_mut(&key) {
            Some(queue) => match queue.iter_mut().find(|msg| msg.id == qid) {
                Some(msg) if msg.steered => QueueOutcome::AlreadySteered,
                Some(msg) => {
                    msg.steered = true;
                    QueueOutcome::Done
                }
                None => QueueOutcome::Unknown,
            },
            None => QueueOutcome::Unknown,
        };
        Box::pin(std::future::ready(outcome))
    }
    fn interrupt(&self, id: &str) -> bool {
        let mut cfg = self.cfg.lock().unwrap();
        let key = (self.source, id.to_string());
        if cfg.busy_sessions.remove(&key) {
            cfg.interrupted_sessions.push(key);
            true
        } else {
            false
        }
    }
    fn archive_checks_busy(&self) -> bool {
        self.source == Source::Claude
    }
    fn archive<'a>(&'a self, _: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<droppen_provider::ArchiveCleanup, String>> {
        Box::pin(async move { self.archive_inner(id).await.map_err(droppen_provider::ArchiveRefusal::into_message) })
    }
    fn archive_checked<'a>(
        &'a self,
        _: &'a SpawnGate,
        id: &'a str,
    ) -> Option<BoxFuture<'a, Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal>>> {
        Some(self.archive_inner(id))
    }
    fn unarchive<'a>(&'a self, gate: &'a SpawnGate, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        let key = (self.source, id.to_string());
        let pause = self.cfg.lock().unwrap().unarchive_gates.remove(&key);
        if let Some(UnarchiveGate {
            entered: entered_tx,
            release: release_rx,
            outcome,
        }) = pause
        {
            let cfg = self.cfg.clone();
            return Box::pin(async move {
                let _permit = gate.permit().await;
                let _ = entered_tx.send(());
                let _ = release_rx.await;
                match outcome {
                    MockUnarchiveOutcome::Ok => {
                        let mut guard = cfg.lock().unwrap();
                        if guard.archived.remove(&key) {
                            Ok(())
                        } else {
                            Err("session is not archived".to_string())
                        }
                    }
                    MockUnarchiveOutcome::Err(msg) => Err(msg),
                    MockUnarchiveOutcome::Panic(msg) => panic!("{msg}"),
                }
            });
        }
        let mut cfg = self.cfg.lock().unwrap();
        if cfg.archived.remove(&key) {
            Box::pin(std::future::ready(Ok(())))
        } else {
            Box::pin(std::future::ready(Err("session is not archived".to_string())))
        }
    }
}

impl MockProvider {
    fn archive_inner<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<droppen_provider::ArchiveCleanup, droppen_provider::ArchiveRefusal>> {
        let key = (self.source, id.to_string());
        let gate = {
            let mut cfg = self.cfg.lock().unwrap();
            cfg.archive_calls.push(key.clone());
            cfg.archive_gates.remove(&key)
        };
        if let Some((entered_tx, release_rx)) = gate {
            let cfg = self.cfg.clone();
            let (result_tx, result_rx) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let _ = entered_tx.send(());
                let _ = release_rx.await;
                let outcome = {
                    let mut guard = cfg.lock().unwrap();
                    let allow_stale = guard.archive_allow_stale_busy.contains(&key);
                    if !allow_stale && (guard.busy_sessions.contains(&key) || guard.queues.get(&key).is_some_and(|q| !q.is_empty())) {
                        Err(droppen_provider::ArchiveRefusal::Busy(
                            "Claude session is running or has queued messages, pending prompts, or background tasks; stop it and clear the queue before archiving".to_string(),
                        ))
                    } else {
                        guard.archived.insert(key);
                        Ok(droppen_provider::ArchiveCleanup::default())
                    }
                };
                let _ = result_tx.send(outcome);
            });
            return Box::pin(async move {
                result_rx
                    .await
                    .unwrap_or_else(|_| Err(droppen_provider::ArchiveRefusal::Other("archive task aborted".to_string())))
            });
        }
        let mut cfg = self.cfg.lock().unwrap();
        let allow_stale = cfg.archive_allow_stale_busy.contains(&key);
        let has_pending_prompt = !self.runs.host.permissions().pending_for(id).is_empty() || !self.runs.host.questions().pending_for(id).is_empty();
        if !allow_stale && (cfg.busy_sessions.contains(&key) || cfg.queues.get(&key).is_some_and(|q| !q.is_empty()) || has_pending_prompt) {
            return Box::pin(std::future::ready(Err(droppen_provider::ArchiveRefusal::Busy(
                "Claude session is running or has queued messages, pending prompts, or background tasks; stop it and clear the queue before archiving".to_string(),
            ))));
        }
        cfg.archived.insert(key);
        Box::pin(std::future::ready(Ok(droppen_provider::ArchiveCleanup::default())))
    }
}

thread_local! {
    static PENDING_CFG: std::cell::RefCell<Option<Arc<Mutex<HarnessConfig>>>> = const { std::cell::RefCell::new(None) };
}

fn register_mock(providers: &mut ProviderRegistry, registry: &Arc<InjectionRegistry>) {
    let cfg = PENDING_CFG
        .with(|slot| slot.borrow_mut().take())
        .expect("test harness cfg installed before Drive::new");
    for source in [Source::Claude, Source::Codex, Source::Agy, Source::Acp] {
        providers.register(Arc::new(MockProvider {
            source,
            runs: Arc::new(MockRuns {
                source,
                host: registry.host.clone(),
                cfg: cfg.clone(),
            }),
            cfg: cfg.clone(),
        }));
    }
}

fn build_harness() -> (tempfile::TempDir, DriveState, Arc<Mutex<HarnessConfig>>) {
    let dir = tempfile::tempdir().expect("tempdir");
    // Seed local CLI credential markers so startup flattening creates a Local
    // account for each provider in the test harness (matching a logged-in host).
    let claude_dir = dir.path().join(".claude");
    std::fs::create_dir_all(&claude_dir).expect("claude dir");
    std::fs::write(claude_dir.join(".credentials.json"), "{}").expect("claude creds");
    let codex_dir = dir.path().join(".codex");
    std::fs::create_dir_all(&codex_dir).expect("codex dir");
    std::fs::write(codex_dir.join("auth.json"), "{}").expect("codex creds");
    let gemini_dir = dir.path().join(".gemini").join("antigravity-cli");
    std::fs::create_dir_all(&gemini_dir).expect("gemini dir");
    std::fs::write(gemini_dir.join("antigravity-oauth-token"), "tok").expect("agy creds");
    let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
    let instance = InstanceDirs::new(&paths.data_dir(), DEFAULT_INSTANCE).expect("instance");
    let auth = Auth::new(&paths, &instance, &AuthSettings::default(), false, LoopbackCredentials::none());
    let cfg = Arc::new(Mutex::new(HarnessConfig::default()));
    let mut sources = TranscriptSources::default();
    for source in [Source::Claude, Source::Codex, Source::Agy, Source::Acp] {
        sources.register(Arc::new(MockReader { source, cfg: cfg.clone() }));
    }
    PENDING_CFG.with(|slot| *slot.borrow_mut() = Some(cfg.clone()));
    let drive = Drive::new(
        paths.clone(),
        &instance,
        auth,
        sources,
        register_mock,
        Logins::stand_ins(),
        droppen_provider::testing::no_decoration(),
    );
    let global = feed::global::GlobalFeed::new();
    let state = DriveState {
        paths: drive.paths.clone(),
        drive,
        refresh: droppen_http::refresh::Refresh::new(global.clone()),
        global,
    };
    (dir, state, cfg)
}

#[allow(clippy::too_many_arguments)]
fn add_session_full(
    dir: &Path,
    cfg: &Arc<Mutex<HarnessConfig>>,
    source: Source,
    id: &str,
    scope: SessionScope,
    cwd: &str,
    agent_name: Option<&str>,
    status: SessionStatus,
    updated_at: &str,
) {
    let file = dir.join(format!("{}-{id}.jsonl", source.as_str()));
    std::fs::write(&file, format!("hello from {id}\n")).expect("write transcript");
    cfg.lock().unwrap().sessions.insert(
        (source, id.to_string()),
        MockSession {
            source,
            id: id.to_string(),
            scope,
            cwd: Some(cwd.to_string()),
            parent_id: None,
            file,
            agent_name: agent_name.map(str::to_owned),
            status,
            updated_at: updated_at.to_string(),
        },
    );
}

fn add_session(dir: &Path, cfg: &Arc<Mutex<HarnessConfig>>, id: &str, scope: SessionScope, cwd: &str) {
    add_session_full(
        dir,
        cfg,
        Source::Claude,
        id,
        scope,
        cwd,
        None,
        SessionStatus::Idle,
        "2026-10-10T00:00:00.000Z",
    );
}

fn caller_of(id: &str) -> AgentsCaller {
    AgentsCaller::parse(&format!("claude/{id}")).expect("caller")
}

fn make_perm_spec(request_id: &str, session_id: &str, title: &str) -> PermissionSpec {
    PermissionSpec {
        request_id: request_id.to_string(),
        session_id: session_id.to_string(),
        tool_call_id: None,
        title: title.to_string(),
        tool_name: Some("Bash".to_string()),
        reason: Some("needs approval".to_string()),
        input: Some("{\"command\":\"cargo test\"}".to_string()),
        options: vec![
            PermissionOption {
                id: CLAUDE_ALLOW.to_string(),
                name: "Allow".to_string(),
                kind: PermissionOptionKind::AllowOnce,
            },
            PermissionOption {
                id: CLAUDE_ALLOW_ALWAYS.to_string(),
                name: "Always allow".to_string(),
                kind: PermissionOptionKind::AllowAlways,
            },
            PermissionOption {
                id: CLAUDE_DENY.to_string(),
                name: "Deny".to_string(),
                kind: PermissionOptionKind::RejectOnce,
            },
        ],
    }
}

fn make_question(prompt: &str) -> Value {
    serde_json::json!([{
        "question": prompt,
        "header": "Choice",
        "options": [{ "label": "Yes", "description": "Proceed" }, { "label": "No", "description": "Stop" }],
        "multiSelect": false
    }])
}

#[tokio::test]
async fn caller_validation_rejects_archived_deleted_chat_and_external_on_all_routes() {
    let (dir, state, cfg) = build_harness();
    let chat_cwd = chats_cwd(&state.paths).to_string_lossy().into_owned();

    add_session(dir.path(), &cfg, "owned-a", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "owned-b", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "archived-s", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "chat-s", SessionScope::Owned, &chat_cwd);
    add_session(dir.path(), &cfg, "external-s", SessionScope::External, "/repo");
    {
        let mut guard = cfg.lock().unwrap();
        guard.archived.insert((Source::Claude, "archived-s".to_string()));
        guard.residents.insert((Source::Claude, "archived-s".to_string()));
        guard.residents.insert((Source::Claude, "chat-s".to_string()));
        guard.residents.insert((Source::Claude, "fresh-live".to_string()));
    }

    for rejected in ["archived-s", "deleted-s", "chat-s", "external-s"] {
        let list_err = list_agents(
            State(state.clone()),
            caller_of(rejected),
            ApiQuery(ListAgentsQuery {
                include_external: Some(true),
                ..Default::default()
            }),
        )
        .await
        .expect_err(&format!("list should reject {rejected}"));
        assert_eq!(list_err.status(), StatusCode::FORBIDDEN, "list {rejected}");

        let send_err = send_agent_message(
            State(state.clone()),
            caller_of(rejected),
            ApiJson(SendAgentMessageBody {
                target: "claude/owned-b".to_string(),
                message: "hi".to_string(),
                delivery: SendDeliveryMode::Queue,
                queue_position: None,
                reason: None,
                idempotency_key: None,
            }),
        )
        .await
        .expect_err(&format!("send should reject {rejected}"));
        assert_eq!(send_err.status(), StatusCode::FORBIDDEN, "send {rejected}");

        let read_err = read_agent_transcript(
            State(state.clone()),
            caller_of(rejected),
            ApiPath((Source::Claude, "owned-b".to_string())),
            ApiQuery(ReadAgentTranscriptQuery::default()),
        )
        .await
        .expect_err(&format!("read should reject {rejected}"));
        assert_eq!(read_err.status(), StatusCode::FORBIDDEN, "read {rejected}");
    }

    let fresh_list = list_agents(State(state.clone()), caller_of("fresh-live"), ApiQuery(ListAgentsQuery::default()))
        .await
        .expect("fresh live resident admitted")
        .0;
    assert_eq!(fresh_list.caller.peer_ref, "claude/fresh-live");

    assert!(
        list_agents(State(state.clone()), caller_of("owned-a"), ApiQuery(ListAgentsQuery::default()))
            .await
            .is_ok()
    );
    assert!(read_agent_transcript(
        State(state.clone()),
        caller_of("owned-a"),
        ApiPath((Source::Claude, "owned-b".to_string())),
        ApiQuery(ReadAgentTranscriptQuery::default()),
    )
    .await
    .is_ok());
}

#[tokio::test]
async fn cwd_prefix_uses_path_boundaries_and_chat_targets_return_404() {
    let (dir, state, cfg) = build_harness();
    let chat_cwd = chats_cwd(&state.paths).to_string_lossy().into_owned();
    let chat_cwd_slash = format!("{chat_cwd}/");

    add_session(dir.path(), &cfg, "caller", SessionScope::Owned, "/workspace");
    add_session(dir.path(), &cfg, "in-repo", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "in-sub", SessionScope::Owned, "/repo/sub");
    add_session(dir.path(), &cfg, "sibling", SessionScope::Owned, "/repo-2");
    add_session(dir.path(), &cfg, "chat-target", SessionScope::Owned, &chat_cwd_slash);
    // Regression: a live resident for an instant chat must still be excluded.
    cfg.lock().unwrap().residents.insert((Source::Claude, "chat-target".to_string()));

    let listed = list_agents(
        State(state.clone()),
        caller_of("caller"),
        ApiQuery(ListAgentsQuery {
            cwd: Some("/repo".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("list")
    .0;
    let ids: HashSet<String> = listed.agents.into_iter().map(|p| p.id).collect();
    assert_eq!(ids, HashSet::from(["in-repo".to_string(), "in-sub".to_string()]));

    let send_err = send_agent_message(
        State(state.clone()),
        caller_of("caller"),
        ApiJson(SendAgentMessageBody {
            target: "claude/chat-target".to_string(),
            message: "hello".to_string(),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect_err("chat target rejected");
    assert_eq!(send_err.status(), StatusCode::NOT_FOUND);

    let read_err = read_agent_transcript(
        State(state.clone()),
        caller_of("caller"),
        ApiPath((Source::Claude, "chat-target".to_string())),
        ApiQuery(ReadAgentTranscriptQuery::default()),
    )
    .await
    .expect_err("chat read rejected");
    assert_eq!(read_err.status(), StatusCode::NOT_FOUND);
}

/// A cross-session message names no settings, so a running process keeps
/// its own, and carries the session's own composer picks for a provider
/// that has to start one. The source default is nobody's pick for the
/// session and is never among them.
#[tokio::test]
async fn a_cross_session_message_carries_the_sessions_own_picks_and_names_no_settings() {
    use droppen_provider::Picks;

    let (dir, state, cfg) = build_harness();
    for id in ["caller", "picked", "unpicked"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    let composer = &state.drive.composer;
    let picks = ComposerChoice {
        effort: Optional(Some("xhigh".into())),
        permission: Optional(Some("auto".into())),
        ..Default::default()
    };
    composer
        .update(Source::Claude, ModelRule::NAMED, Some("picked"), &picks)
        .await
        .expect("pick");
    // The latest pick anywhere, which `unpicked` never made.
    let elsewhere = ComposerChoice {
        model: Optional(Some("opus".into())),
        permission: Optional(Some("bypassPermissions".into())),
        ..Default::default()
    };
    composer
        .update(Source::Claude, ModelRule::NAMED, None, &elsewhere)
        .await
        .expect("default");

    for target in ["picked", "unpicked"] {
        send_agent_message(
            State(state.clone()),
            caller_of("caller"),
            ApiJson(SendAgentMessageBody {
                target: format!("claude/{target}"),
                message: "hi".to_string(),
                delivery: SendDeliveryMode::Queue,
                queue_position: None,
                reason: None,
                idempotency_key: None,
            }),
        )
        .await
        .unwrap_or_else(|_| panic!("send to {target}"));
    }
    let delivered = cfg.lock().unwrap().delivered_settings.clone();
    assert_eq!(
        delivered,
        vec![
            (
                "picked".to_string(),
                (None, None, None),
                Picks {
                    model: None,
                    effort: Some("xhigh".into()),
                    permission: Some("auto".into()),
                }
            ),
            ("unpicked".to_string(), (None, None, None), Picks::default()),
        ]
    );
}

#[tokio::test]
async fn failed_send_rolls_back_rate_quota_and_hop_state() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "sender", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "target", SessionScope::Owned, "/repo");
    cfg.lock().unwrap().fail_send = true;

    for _ in 0..8 {
        let err = send_agent_message(
            State(state.clone()),
            caller_of("sender"),
            ApiJson(SendAgentMessageBody {
                target: "claude/target".to_string(),
                message: "retry me".to_string(),
                delivery: SendDeliveryMode::Queue,
                queue_position: None,
                reason: None,
                idempotency_key: None,
            }),
        )
        .await
        .expect_err("simulated provider failure");
        assert_eq!(err.status(), StatusCode::CONFLICT, "must not trip 429 on failed sends");
        assert_eq!(state.drive.agents.hop_for("claude/target"), None);
    }

    cfg.lock().unwrap().fail_send = false;
    let ok = send_agent_message(
        State(state.clone()),
        caller_of("sender"),
        ApiJson(SendAgentMessageBody {
            target: "claude/target".to_string(),
            message: "now succeeds".to_string(),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect("delivery succeeds once provider recovers")
    .0;
    assert_eq!(ok.hop, 1);
    assert_eq!(state.drive.agents.hop_for("claude/target"), Some(1));

    let audit = store::list_audit(&state.paths, Some("claude/target"), 5);
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].action, "send_message");
    assert_eq!(audit[0].content_sha256, sha256_hex(b"now succeeds"));
}

/// `from` sends `to` a message over the bus; the hop it was stamped with.
async fn send_hop(state: &DriveState, from: &str, to: &str) -> Result<u32, ApiError> {
    send_agent_message(
        State(state.clone()),
        caller_of(from),
        ApiJson(SendAgentMessageBody {
            target: format!("claude/{to}"),
            message: format!("{from} to {to}"),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .map(|sent| sent.0.hop)
}

/// No hop count is refused: a chain of agent messages through new sessions
/// goes on past six hops, each one counted on its envelope.
#[tokio::test]
async fn a_chain_of_agent_messages_goes_on_past_six_hops() {
    let (dir, state, cfg) = build_harness();
    for i in 0..=12 {
        add_session(dir.path(), &cfg, &format!("s{i}"), SessionScope::Owned, "/repo");
    }
    for hop in 1..=12u32 {
        let (from, to) = (format!("s{}", hop - 1), format!("s{hop}"));
        assert_eq!(send_hop(&state, &from, &to).await.expect("no hop ceiling"), hop, "{from} -> {to}");
    }
    let delivered = cfg.lock().unwrap().delivered_texts.clone();
    assert_eq!(delivered.len(), 12);
    let (to, text) = delivered.last().expect("the last hop");
    assert_eq!(to, "s12");
    assert!(text.starts_with("<cross-session-message from=\"claude/s11\" "), "{text}");
    assert!(text.contains(" hop=\"12\">"), "{text}");
    assert_eq!(state.drive.agents.hop_for("claude/s12"), Some(12));
}

/// Two sessions replying to each other go past six hops too, and are held to
/// their pair's rate limit, which refuses them with its own error.
#[tokio::test]
async fn two_sessions_replying_to_each_other_are_held_to_the_pair_rate_limit() {
    let (dir, state, cfg) = build_harness();
    for id in ["ping", "pong"] {
        add_session(dir.path(), &cfg, id, SessionScope::Owned, "/repo");
    }
    for round in 0..6u32 {
        assert_eq!(send_hop(&state, "ping", "pong").await.expect("within the pair's rate"), 2 * round + 1);
        assert_eq!(send_hop(&state, "pong", "ping").await.expect("within the pair's rate"), 2 * round + 2);
    }
    for (from, to) in [("ping", "pong"), ("pong", "ping")] {
        let err = send_hop(&state, from, to).await.expect_err("six a minute each way");
        assert_eq!(err.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(
            err.body().to_string().contains("cross-session rate limit reached for this target"),
            "{}",
            err.body()
        );
    }
    assert_eq!(cfg.lock().unwrap().delivered_texts.len(), 12, "nothing past the limit was delivered");
}

/// `start_session` never asked for a hop count and still does not: a session
/// far down a chain starts one, which starts the next, and every caller is
/// held to its own start quota, which still refuses.
#[tokio::test]
async fn start_session_ignores_hops_and_each_caller_stays_held_to_its_start_quota() {
    let (dir, state, cfg) = build_harness();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    cfg.lock().unwrap().spawn_creates_transcript = true;
    state.drive.agents.set_limits(crate::agents::AgentsLimits {
        max_starts_per_hour: Some(1),
        max_active_spawned: Some(15),
        max_answers_per_minute: Some(20),
        max_scheduled_starts_per_hour: None,
        max_scheduled_messages_per_hour: None,
        schedules: droppen_http::config::AgentSchedules::Manage,
        approvals: droppen_http::config::AgentApprovals::On,
    });
    state.drive.agents.record_hop_for_test(Source::Claude, "boss", 40, Instant::now());
    let start = |caller: String| {
        let state = state.clone();
        let cwd = repo.to_string_lossy().into_owned();
        async move {
            start_agent_session(
                State(state),
                caller_of(&caller),
                ApiJson(StartAgentSessionBody {
                    cwd,
                    initial_prompt: "pass it on".to_string(),
                    ..Default::default()
                }),
            )
            .await
        }
    };
    let mut caller = "boss".to_string();
    for _ in 0..3 {
        let started = start(caller.clone()).await.expect("no hop ceiling on start_session").0;
        let err = start(caller.clone()).await.expect_err("one start an hour");
        assert_eq!(err.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(
            err.body().to_string().contains("start_session hourly limit (1/hour) reached"),
            "{}",
            err.body()
        );
        caller = started.id;
    }
}

#[tokio::test]
async fn human_answers_to_pending_and_expired_questions_reset_hops() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "sess-1", SessionScope::Owned, "/repo");

    let now = droppen_provider::questions::now_ms();
    state
        .drive
        .injections
        .host
        .questions()
        .open("req-composer", "sess-1", None, &make_question("Continue?"), now);
    cfg.lock()
        .unwrap()
        .open_questions
        .insert("sess-1".to_string(), "req-composer".to_string());
    state.drive.agents.record_hop_for_test(Source::Claude, "sess-1", 6, Instant::now());

    let resp = send_message(
        State(state.clone()),
        droppen_auth::MaybeIdentity(None),
        None,
        ApiPath((Source::Claude, "sess-1".to_string())),
        ApiJson(SendMessage {
            text: "Yes, go ahead".to_string(),
            model: Default::default(),
            effort: Default::default(),
            permission: Default::default(),
            account_id: None,
            images: Default::default(),
            files: Default::default(),
            client_message_id: Default::default(),
        }),
    )
    .await
    .expect("composer answer")
    .0;
    assert_eq!(resp.answered.0, Some(true));
    assert_eq!(state.drive.agents.hop_for("claude/sess-1"), None);

    state
        .drive
        .injections
        .host
        .questions()
        .open("req-pending", "sess-1", None, &make_question("Ship it?"), now);
    state.drive.agents.record_hop_for_test(Source::Claude, "sess-1", 5, Instant::now());
    let mut answers = HashMap::new();
    answers.insert("Ship it?".to_string(), AnswerValue::One("Yes".to_string()));
    answer_question(
        State(state.clone()),
        droppen_auth::MaybeIdentity(None),
        ApiPath(QuestionPath {
            source: Source::Claude,
            id: "sess-1".to_string(),
            request_id: "req-pending".to_string(),
        }),
        ApiJson(AnswerQuestion {
            answers,
            notes: Default::default(),
            response: Default::default(),
        }),
    )
    .await
    .expect("pending question answer");
    assert_eq!(state.drive.agents.hop_for("claude/sess-1"), None);

    state
        .drive
        .injections
        .host
        .questions()
        .open("req-expired", "sess-1", None, &make_question("Retry?"), now);
    state
        .drive
        .injections
        .host
        .questions()
        .close("req-expired", QuestionState::Expired, now + 1);
    state.drive.agents.record_hop_for_test(Source::Claude, "sess-1", 6, Instant::now());
    let mut answers = HashMap::new();
    answers.insert("Retry?".to_string(), AnswerValue::One("Yes".to_string()));
    answer_question(
        State(state.clone()),
        droppen_auth::MaybeIdentity(None),
        ApiPath(QuestionPath {
            source: Source::Claude,
            id: "sess-1".to_string(),
            request_id: "req-expired".to_string(),
        }),
        ApiJson(AnswerQuestion {
            answers,
            notes: Default::default(),
            response: Default::default(),
        }),
    )
    .await
    .expect("expired question answer");
    assert_eq!(state.drive.agents.hop_for("claude/sess-1"), None);
}

#[tokio::test]
async fn list_agents_paginates_over_60_sessions_and_annotates_pending_and_lineage() {
    let (dir, state, cfg) = build_harness();
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "boss",
        SessionScope::Owned,
        "/repo",
        Some("chief"),
        SessionStatus::Running,
        "2026-10-10T10:00:00.000Z",
    );
    for i in 0..60 {
        let id = format!("s-{i:02}");
        let ts = format!("2026-10-10T01:{:02}:00.000Z", i);
        let status = if i == 5 { SessionStatus::Running } else { SessionStatus::Idle };
        add_session_full(dir.path(), &cfg, Source::Claude, &id, SessionScope::Owned, "/repo", None, status, &ts);
    }
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "ext-1",
        SessionScope::External,
        "/repo",
        Some("terminal-peer"),
        SessionStatus::Idle,
        "2026-10-10T09:00:00.000Z",
    );

    // Open a permission on s-02 (older) and a question on s-03 (newer).
    state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("p1", "s-02", "Bash: ls"), 10_000);
    state
        .drive
        .injections
        .host
        .questions()
        .open("q1", "s-03", None, &make_question("Deploy?"), 20_000);
    store::save_meta(
        &state.paths,
        Source::Claude,
        "s-02",
        &AgentSessionMeta {
            created_by: "claude/boss".to_string(),
            report_to: "claude/boss".to_string(),
            created_at: "2026-10-10T00:00:00.000Z".to_string(),
            cwd: Some("/repo".to_string()),
            agent_name: None,
            account: None,
            permission: None,
            permission_source: None,
        },
    );

    // Page 1 (default limit 50, external excluded).
    let page1 = list_agents(State(state.clone()), caller_of("boss"), ApiQuery(ListAgentsQuery::default()))
        .await
        .expect("page1")
        .0;
    assert_eq!(page1.total, 60);
    assert_eq!(page1.agents.len(), 50);
    assert!(page1.has_more);
    // Ordering: s-02 (needs_user, waiting_since 10_000) -> s-03 (needs_user, 20_000) -> s-05 (running) -> newest idle.
    assert_eq!(page1.agents[0].id, "s-02");
    assert_eq!(page1.agents[0].state, AgentLiveState::WaitingPermission);
    assert!(page1.agents[0].pending_permission && page1.agents[0].needs_user);
    assert_eq!(page1.agents[0].created_by.as_deref(), Some("claude/boss"));
    assert_eq!(page1.agents[1].id, "s-03");
    assert_eq!(page1.agents[1].state, AgentLiveState::WaitingQuestion);
    assert!(page1.agents[1].pending_question && page1.agents[1].needs_user);
    assert_eq!(page1.agents[2].id, "s-05");
    assert_eq!(page1.agents[2].state, AgentLiveState::Running);

    // Page 2 reaches the remaining 10 sessions.
    let page2 = list_agents(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ListAgentsQuery {
            offset: Some(50),
            limit: Some(50),
            ..Default::default()
        }),
    )
    .await
    .expect("page2")
    .0;
    assert_eq!(page2.total, 60);
    assert_eq!(page2.agents.len(), 10);
    assert!(!page2.has_more);

    // Filters: needsUser, createdBy, updatedSince, includeExternal.
    let only_needs = list_agents(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ListAgentsQuery {
            needs_user: Some(true),
            ..Default::default()
        }),
    )
    .await
    .expect("needs_user")
    .0;
    assert_eq!(only_needs.total, 2);

    let by_self = list_agents(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ListAgentsQuery {
            created_by: Some("self".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("created_by")
    .0;
    assert_eq!(by_self.total, 1);
    assert_eq!(by_self.agents[0].id, "s-02");

    let recent = list_agents(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ListAgentsQuery {
            updated_since: Some("2026-10-10T01:55:00.000Z".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("updated_since")
    .0;
    assert_eq!(recent.total, 5);

    let with_ext = list_agents(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ListAgentsQuery {
            include_external: Some(true),
            limit: Some(200),
            ..Default::default()
        }),
    )
    .await
    .expect("include_external")
    .0;
    assert_eq!(with_ext.total, 61);
    let ext_row = with_ext.agents.iter().find(|p| p.id == "ext-1").expect("external row");
    assert_eq!(ext_row.scope, SessionScope::External);
    assert!(!ext_row.can_receive);
}

#[tokio::test]
async fn read_session_supports_unified_addressing_external_readonly_and_duplicate_conflict() {
    let (dir, state, cfg) = build_harness();
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "boss",
        SessionScope::Owned,
        "/repo",
        Some("boss-a"),
        SessionStatus::Running,
        "2026-10-10T00:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "w1",
        SessionScope::Owned,
        "/repo",
        Some("unique-worker"),
        SessionStatus::Idle,
        "2026-10-10T00:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "ext-1",
        SessionScope::External,
        "/repo",
        Some("term-1f"),
        SessionStatus::Idle,
        "2026-10-10T00:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "dup-1",
        SessionScope::Owned,
        "/repo",
        Some("twin"),
        SessionStatus::Idle,
        "2026-10-10T00:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "dup-2",
        SessionScope::Owned,
        "/repo",
        Some("twin"),
        SessionStatus::Idle,
        "2026-10-10T00:00:00.000Z",
    );

    // Address by bare agentName and @agentName.
    for target in ["unique-worker", "@unique-worker", "claude/w1"] {
        let resp = read_agent_transcript_by_target(
            State(state.clone()),
            caller_of("boss"),
            ApiQuery(ReadAgentTranscriptByTargetQuery {
                target: target.to_string(),
                ..Default::default()
            }),
        )
        .await
        .expect(target)
        .0;
        assert_eq!(resp.id, "w1");
        assert_eq!(resp.scope, SessionScope::Owned);
    }

    // External non-chat session is readable by agentName.
    let ext = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "term-1f".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect("read external")
    .0;
    assert_eq!(ext.id, "ext-1");
    assert_eq!(ext.scope, SessionScope::External);

    // Duplicate agentName -> 409 Conflict.
    let err = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "twin".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect_err("duplicate agentName");
    assert_eq!(err.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn start_session_enforces_permission_non_escalation_cwd_idempotency_quotas_and_zero_latency_addressing() {
    let (dir, state, cfg) = build_harness();
    let repo_dir = dir.path().join("project");
    std::fs::create_dir_all(&repo_dir).expect("mkdir");
    let chat_dir = chats_cwd(&state.paths);
    std::fs::create_dir_all(&chat_dir).expect("mkdir chats");

    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "boss",
        SessionScope::Owned,
        &repo_dir.to_string_lossy(),
        Some("chief"),
        SessionStatus::Running,
        "2026-10-10T00:00:00.000Z",
    );

    // 1. Explicit dangerous permission mode is allowed regardless of caller's own mode,
    //    recorded in composer_prefs, lineage meta, initial prompt envelope, and audit log.
    state
        .drive
        .composer
        .update(
            Source::Claude,
            ModelRule::NAMED,
            Some("boss"),
            &ComposerChoice {
                model: Optional(Some("opus".to_string())),
                effort: Optional(Some("medium".to_string())),
                permission: Optional(Some("plan".to_string())),
                ..Default::default()
            },
        )
        .await
        .expect("set caller/ui defaults");

    let started = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "Audit the service".to_string(),
            source: Some(Source::Claude),
            acp_agent: None,
            title: Some("Service audit".to_string()),
            model: Some("sonnet".to_string()),
            effort: Some("high".to_string()),
            permission: Some("bypassPermissions".to_string()),
            report_to: None,
            idempotency_key: Some("job-001".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("start_session")
    .0;
    assert_eq!(started.session_ref, "claude/spawned-1");
    assert_eq!(started.created_by, "claude/boss");
    assert_eq!(started.report_to, "claude/boss");
    assert_eq!(started.title.as_deref(), Some("Service audit"));
    assert_eq!(started.model.as_deref(), Some("sonnet"));
    assert_eq!(started.effort.as_deref(), Some("high"));
    assert_eq!(started.permission.as_deref(), Some("bypassPermissions"));
    assert_eq!(started.permission_source, StartPermissionSource::Explicit);
    assert!(!started.duplicate);
    assert_eq!(
        state
            .drive
            .composer
            .session(Source::Claude, &started.id)
            .and_then(|c| c.permission.0)
            .as_deref(),
        Some("bypassPermissions")
    );
    assert_eq!(
        store::get_meta(&state.paths, Source::Claude, &started.id)
            .and_then(|m| m.permission)
            .as_deref(),
        Some("bypassPermissions")
    );
    assert_eq!(
        store::get_meta(&state.paths, Source::Claude, &started.id)
            .and_then(|m| m.permission_source)
            .as_deref(),
        Some("explicit")
    );

    {
        let guard = cfg.lock().unwrap();
        assert_eq!(guard.starts.len(), 1);
        assert_eq!(
            guard.starts[0].permission.as_deref(),
            Some("bypassPermissions"),
            "explicit dangerous permission mode must pass through"
        );
        assert!(guard.starts[0].text.starts_with("<cross-session-message from=\"claude/boss\""));
        assert!(guard.starts[0]
            .text
            .contains("permission=\"bypassPermissions\" permission-source=\"explicit\""));
        assert!(guard.starts_with_created_by("claude/boss"));
    }

    // Zero-latency addressing before transcript hits disk (resident + agent-meta fallback)!
    let fresh_read = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: started.session_ref.clone(),
            ..Default::default()
        }),
    )
    .await
    .expect("fresh resident readable without 404")
    .0;
    assert!(fresh_read.items.is_empty());
    assert_eq!(fresh_read.created_by.as_deref(), Some("claude/boss"));

    let fresh_send = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: started.session_ref.clone(),
            message: "follow-up immediately".to_string(),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect("fresh resident sendable without 404")
    .0;
    assert!(fresh_send.accepted);

    // 2. Idempotency replay returns duplicate=true and does NOT spawn a second session.
    let replay = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "Audit the service".to_string(),
            source: Some(Source::Claude),
            acp_agent: None,
            title: Some("Service audit".to_string()),
            model: Some("sonnet".to_string()),
            effort: Some("high".to_string()),
            permission: Some("bypassPermissions".to_string()),
            report_to: None,
            idempotency_key: Some("job-001".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("idempotent replay")
    .0;
    assert!(replay.duplicate);
    assert_eq!(replay.id, started.id);
    assert_eq!(replay.permission.as_deref(), Some("bypassPermissions"));
    assert_eq!(cfg.lock().unwrap().starts.len(), 1);

    // 3. Omitted model/effort inherit UI composer defaults for the target CLI source,
    //    while omitted permission defaults to `auto` (never inheriting stored UI defaults).
    let claude_defaulted = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "use ui defaults".to_string(),
            source: Some(Source::Claude),
            acp_agent: None,
            title: None,
            model: None,
            effort: None,
            permission: None,
            report_to: None,
            idempotency_key: None,
            ..Default::default()
        }),
    )
    .await
    .expect("claude defaulted")
    .0;
    assert_eq!(claude_defaulted.model.as_deref(), Some("opus"));
    assert_eq!(claude_defaulted.effort.as_deref(), Some("medium"));
    assert_eq!(claude_defaulted.permission.as_deref(), Some("auto"));
    assert_eq!(claude_defaulted.permission_source, StartPermissionSource::Default);

    let codex_start = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "codex task".to_string(),
            source: Some(Source::Codex),
            acp_agent: None,
            title: None,
            model: None,
            effort: None,
            permission: Some("danger-full-access".to_string()),
            report_to: None,
            idempotency_key: None,
            ..Default::default()
        }),
    )
    .await
    .expect("codex start")
    .0;
    assert_eq!(codex_start.source, Source::Codex);
    assert_eq!(codex_start.permission.as_deref(), Some("danger-full-access"));
    assert_eq!(codex_start.permission_source, StartPermissionSource::Explicit);
    {
        let guard = cfg.lock().unwrap();
        assert_eq!(guard.starts[1].model.as_deref(), Some("opus"));
        assert_eq!(guard.starts[1].effort.as_deref(), Some("medium"));
        assert_eq!(guard.starts[1].permission.as_deref(), Some("auto"));
        assert!(guard.starts[1].text.contains("permission=\"auto\" permission-source=\"default\""));
        assert_eq!(guard.starts[2].permission.as_deref(), Some("danger-full-access"));
        assert!(guard.starts[2]
            .text
            .contains("permission=\"danger-full-access\" permission-source=\"explicit\""));
    }

    // Reject CLI flag injection in permission mode.
    let bad_perm = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "bad flag".to_string(),
            source: Some(Source::Claude),
            acp_agent: None,
            title: None,
            model: None,
            effort: None,
            permission: Some("--dangerously-skip-permissions".to_string()),
            report_to: None,
            idempotency_key: None,
            ..Default::default()
        }),
    )
    .await
    .expect_err("flag-like permission rejected");
    assert_eq!(bad_perm.status(), StatusCode::BAD_REQUEST);

    // 4. Reject invalid cwds: outside home, missing dir, chats_cwd.
    for bad_cwd in [
        "/etc".to_string(),
        dir.path().join("missing-dir").to_string_lossy().into_owned(),
        chat_dir.to_string_lossy().into_owned(),
    ] {
        let err = start_agent_session(
            State(state.clone()),
            caller_of("boss"),
            ApiJson(StartAgentSessionBody {
                cwd: bad_cwd.clone(),
                initial_prompt: "nope".to_string(),
                source: Some(Source::Claude),
                acp_agent: None,
                title: None,
                model: None,
                effort: None,
                permission: None,
                report_to: None,
                idempotency_key: None,
                ..Default::default()
            }),
        )
        .await
        .expect_err(&format!("bad cwd {bad_cwd} rejected"));
        assert!(
            err.status() == StatusCode::BAD_REQUEST || err.status() == StatusCode::FORBIDDEN,
            "unexpected status for {bad_cwd}: {}",
            err.status()
        );
    }

    // 5. Configurable quotas: default is unlimited; once configured via AgentsLimits,
    //    failed spawns roll back quota and exceeding the cap returns 429.
    state.drive.agents.set_limits(crate::agents::AgentsLimits {
        max_starts_per_hour: Some(5),
        max_active_spawned: None,
        max_answers_per_minute: Some(60),
        max_scheduled_starts_per_hour: None,
        max_scheduled_messages_per_hour: None,
        schedules: droppen_http::config::AgentSchedules::Manage,
        approvals: droppen_http::config::AgentApprovals::On,
    });

    cfg.lock().unwrap().fail_start = true;
    for _ in 0..5 {
        let err = start_agent_session(
            State(state.clone()),
            caller_of("boss"),
            ApiJson(StartAgentSessionBody {
                cwd: repo_dir.to_string_lossy().into_owned(),
                initial_prompt: "fail me".to_string(),
                source: Some(Source::Claude),
                acp_agent: None,
                title: None,
                model: None,
                effort: None,
                permission: None,
                report_to: None,
                idempotency_key: None,
                ..Default::default()
            }),
        )
        .await
        .expect_err("simulated start failure");
        assert_eq!(err.status(), StatusCode::CONFLICT);
    }
    cfg.lock().unwrap().fail_start = false;

    // Already started 3; fill remaining 2 up to configured hourly cap (5).
    for i in 0..2 {
        start_agent_session(
            State(state.clone()),
            caller_of("boss"),
            ApiJson(StartAgentSessionBody {
                cwd: repo_dir.to_string_lossy().into_owned(),
                initial_prompt: format!("batch {i}"),
                source: Some(Source::Claude),
                acp_agent: None,
                title: None,
                model: None,
                effort: None,
                permission: None,
                report_to: None,
                idempotency_key: None,
                ..Default::default()
            }),
        )
        .await
        .expect("within configured hourly quota");
    }
    let rate_err = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "6th".to_string(),
            source: Some(Source::Claude),
            acp_agent: None,
            title: None,
            model: None,
            effort: None,
            permission: None,
            report_to: None,
            idempotency_key: None,
            ..Default::default()
        }),
    )
    .await
    .expect_err("configured hourly quota exceeded");
    assert_eq!(rate_err.status(), StatusCode::TOO_MANY_REQUESTS);

    // Verify audit log recorded start_session with permission, permission_source, and SHA-256.
    let audit = store::list_audit(&state.paths, Some("claude/spawned-1"), 10);
    let start_entry = audit.iter().find(|e| e.action == "start_session").expect("start audit");
    assert!(start_entry.summary.contains("permission=bypassPermissions, permission_source=explicit"));
    let claude_local_id = state
        .drive
        .accounts
        .local_account_id(AccountProvider::Claude)
        .expect("seeded claude local");
    let expected_payload = format!(
        "source=claude\ncwd={}\npermission=bypassPermissions\npermission_source=explicit\naccount={claude_local_id}\nprompt=Audit the service",
        repo_dir.to_string_lossy()
    );
    assert_eq!(start_entry.content_sha256, sha256_hex(expected_payload.as_bytes()));
}

trait StartTextCheck {
    fn starts_with_created_by(&self, caller: &str) -> bool;
}

impl StartTextCheck for HarnessConfig {
    fn starts_with_created_by(&self, caller: &str) -> bool {
        self.starts.first().is_some_and(|s| s.text.contains(&format!("created-by=\"{caller}\"")))
    }
}

#[tokio::test]
async fn list_pending_and_answer_permission_enforce_all_guardrails() {
    let (dir, state, cfg) = build_harness();
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "boss",
        SessionScope::Owned,
        "/repo",
        Some("chief"),
        SessionStatus::Running,
        "2026-10-10T00:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "worker",
        SessionScope::Owned,
        "/repo",
        Some("worker-1"),
        SessionStatus::Running,
        "2026-10-10T00:00:00.000Z",
    );

    let perms = state.drive.injections.host.permissions().clone();
    perms.open(&make_perm_spec("perm-self", "boss", "Bash: self"), 100);
    perms.open(&make_perm_spec("perm-allow", "worker", "Bash: cargo test"), 200);
    perms.open(&make_perm_spec("perm-deny", "worker", "Bash: rm -rf /tmp/x"), 300);

    // 1. list_pending returns oldest first and marks isSelf accurately.
    let pending = list_pending(State(state.clone()), caller_of("boss"), ApiQuery(ListPendingQuery::default()))
        .await
        .expect("list_pending")
        .0;
    assert_eq!(pending.total, 3);
    assert_eq!(pending.permissions[0].request_id, "perm-self");
    assert!(pending.permissions[0].is_self);
    assert_eq!(pending.permissions[1].request_id, "perm-allow");
    assert!(!pending.permissions[1].is_self);

    // 2. Self-answering is strictly forbidden (400).
    let self_err = answer_agent_permission(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentPermissionBody {
            target: "chief".to_string(),
            request_id: "perm-self".to_string(),
            decision: Some("allow".to_string()),
            option_id: None,
            reason: "self approve".to_string(),
        }),
    )
    .await
    .expect_err("self-answer rejected");
    assert_eq!(self_err.status(), StatusCode::BAD_REQUEST);

    // 3. Empty reason rejected (400).
    let empty_reason = answer_agent_permission(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentPermissionBody {
            target: "worker-1".to_string(),
            request_id: "perm-allow".to_string(),
            decision: Some("allow".to_string()),
            option_id: None,
            reason: "   ".to_string(),
        }),
    )
    .await
    .expect_err("empty reason rejected");
    assert_eq!(empty_reason.status(), StatusCode::BAD_REQUEST);

    // 4. AllowAlways strictly rejected (400).
    let always_err = answer_agent_permission(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentPermissionBody {
            target: "worker-1".to_string(),
            request_id: "perm-allow".to_string(),
            decision: None,
            option_id: Some(CLAUDE_ALLOW_ALWAYS.to_string()),
            reason: "trying to escalate".to_string(),
        }),
    )
    .await
    .expect_err("allow_always rejected");
    assert_eq!(always_err.status(), StatusCode::BAD_REQUEST);

    // 5. Record hop=5 on worker before answering; answering MUST NOT reset hops.
    state.drive.agents.record_hop_for_test(Source::Claude, "worker", 5, Instant::now());

    // AllowOnce succeeds, stamps answeredBy, writes audit log, preserves hops.
    let allowed = answer_agent_permission(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentPermissionBody {
            target: "worker-1".to_string(),
            request_id: "perm-allow".to_string(),
            decision: Some("allow".to_string()),
            option_id: None,
            reason: "running unit tests is safe".to_string(),
        }),
    )
    .await
    .expect("allow_once")
    .0;
    assert_eq!(allowed.answered_by, "agent:chief (claude/boss)");
    assert_eq!(allowed.permission.answered_by.0.as_deref(), Some("agent:chief (claude/boss)"));
    assert_eq!(allowed.permission.selected_option_id.0.as_deref(), Some(CLAUDE_ALLOW));
    assert_eq!(state.drive.agents.hop_for("claude/worker"), Some(5), "agent answer must not reset hops");

    // 6. Answering an already settled permission returns 409 Conflict.
    let conflict = answer_agent_permission(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentPermissionBody {
            target: "worker-1".to_string(),
            request_id: "perm-allow".to_string(),
            decision: Some("deny".to_string()),
            option_id: None,
            reason: "too late".to_string(),
        }),
    )
    .await
    .expect_err("already settled");
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    // 7. Deny delivers custom denial message with caller attribution and reason.
    let denied = answer_agent_permission(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentPermissionBody {
            target: "worker-1".to_string(),
            request_id: "perm-deny".to_string(),
            decision: Some("deny".to_string()),
            option_id: None,
            reason: "wait for human approval".to_string(),
        }),
    )
    .await
    .expect("deny")
    .0;
    assert_eq!(denied.permission.selected_option_id.0.as_deref(), Some(CLAUDE_DENY));
    {
        let guard = cfg.lock().unwrap();
        let last = guard.permission_replies.last().expect("recorded reply");
        assert_eq!(
            last.reply,
            PermissionReply::DenyWithReason {
                option_id: Some(CLAUDE_DENY.to_string()),
                reason: "Permission for Bash denied by agent chief (claude/boss): wait for human approval".to_string(),
            }
        );
    }

    // Verify audit log entries.
    let audit = store::list_audit(&state.paths, Some("claude/worker"), 10);
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[0].action, "answer_permission");
    assert_eq!(audit[0].request_id.as_deref(), Some("perm-deny"));
    assert_eq!(audit[0].reason.as_deref(), Some("wait for human approval"));
    assert_eq!(audit[0].content_sha256, sha256_hex(b"deny:perm-deny:wait for human approval"));
}

#[tokio::test]
async fn answer_question_injects_attribution_preserves_hops_and_rate_limits() {
    let (dir, state, cfg) = build_harness();
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "boss",
        SessionScope::Owned,
        "/repo",
        Some("chief"),
        SessionStatus::Running,
        "2026-10-10T00:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "worker",
        SessionScope::Owned,
        "/repo",
        Some("worker-1"),
        SessionStatus::Running,
        "2026-10-10T00:00:00.000Z",
    );

    let qs = state.drive.injections.host.questions().clone();
    qs.open("q-self", "boss", None, &make_question("Self?"), 100);
    qs.open("q-1", "worker", None, &make_question("Proceed?"), 200);
    qs.open("q-expired", "worker", None, &make_question("Old?"), 300);
    qs.close("q-expired", QuestionState::Expired, 301);

    // Self-answering rejected (400).
    let self_err = answer_agent_question(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentQuestionBody {
            target: "chief".to_string(),
            request_id: "q-self".to_string(),
            answers: None,
            notes: None,
            response: Some("Yes".to_string()),
            reason: "self".to_string(),
        }),
    )
    .await
    .expect_err("self question rejected");
    assert_eq!(self_err.status(), StatusCode::BAD_REQUEST);

    // Missing answer/response rejected (400) even with non-empty reason.
    let empty_ans = answer_agent_question(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentQuestionBody {
            target: "worker-1".to_string(),
            request_id: "q-1".to_string(),
            answers: None,
            notes: None,
            response: None,
            reason: "reason alone is not an answer".to_string(),
        }),
    )
    .await
    .expect_err("empty answer rejected");
    assert_eq!(empty_ans.status(), StatusCode::BAD_REQUEST);

    // Expired question rejected with 409 Conflict (agents only answer live pending questions).
    let expired_err = answer_agent_question(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentQuestionBody {
            target: "worker-1".to_string(),
            request_id: "q-expired".to_string(),
            answers: Some(HashMap::from([("Old?".to_string(), AnswerValue::One("Yes".to_string()))])),
            notes: None,
            response: None,
            reason: "answering expired".to_string(),
        }),
    )
    .await
    .expect_err("expired rejected");
    assert_eq!(expired_err.status(), StatusCode::CONFLICT);

    // Valid answer succeeds, injects Chinese attribution line, stamps answeredBy, preserves hops.
    state.drive.agents.record_hop_for_test(Source::Claude, "worker", 4, Instant::now());
    let answered = answer_agent_question(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentQuestionBody {
            target: "@worker-1".to_string(),
            request_id: "q-1".to_string(),
            answers: Some(HashMap::from([("Proceed?".to_string(), AnswerValue::One("Yes".to_string()))])),
            notes: None,
            response: None,
            reason: "boss approved rollout".to_string(),
        }),
    )
    .await
    .expect("answer_question")
    .0;
    assert_eq!(answered.answered_by, "agent:chief (claude/boss)");
    assert_eq!(answered.question.answered_by.0.as_deref(), Some("agent:chief (claude/boss)"));
    assert_eq!(state.drive.agents.hop_for("claude/worker"), Some(4), "hop count preserved");
    {
        let guard = cfg.lock().unwrap();
        let rec = guard.question_replies.last().expect("recorded question reply");
        match &rec.reply {
            Reply::Answer(ans) => {
                assert_eq!(ans.answers.get("Proceed?").map(String::as_str), Some("Yes"));
                assert_eq!(ans.response.as_deref(), Some("[由 chief (claude/boss) 代答：boss approved rollout]"));
            }
            other => panic!("expected Answer, got {other:?}"),
        }
    }

    // Second answer to same question -> 409 Conflict.
    let dup = answer_agent_question(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentQuestionBody {
            target: "worker-1".to_string(),
            request_id: "q-1".to_string(),
            answers: None,
            notes: None,
            response: Some("No".to_string()),
            reason: "race".to_string(),
        }),
    )
    .await
    .expect_err("already answered");
    assert_eq!(dup.status(), StatusCode::CONFLICT);

    // Verify configurable per-minute answer rate limit (set cap to 5 -> 6th returns 429).
    state.drive.agents.set_limits(crate::agents::AgentsLimits {
        max_starts_per_hour: None,
        max_active_spawned: None,
        max_answers_per_minute: Some(5),
        max_scheduled_starts_per_hour: None,
        max_scheduled_messages_per_hour: None,
        schedules: droppen_http::config::AgentSchedules::Manage,
        approvals: droppen_http::config::AgentApprovals::On,
    });
    for i in 2..=5 {
        let req_id = format!("q-rate-{i}");
        qs.open(&req_id, "worker", None, &make_question("Proceed?"), 500 + i as i64);
        answer_agent_question(
            State(state.clone()),
            caller_of("boss"),
            ApiJson(AnswerAgentQuestionBody {
                target: "worker-1".to_string(),
                request_id: req_id,
                answers: None,
                notes: None,
                response: Some("Yes".to_string()),
                reason: "batch".to_string(),
            }),
        )
        .await
        .expect("within answer rate limit");
    }
    qs.open("q-rate-over", "worker", None, &make_question("Proceed?"), 999);
    let over = answer_agent_question(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(AnswerAgentQuestionBody {
            target: "worker-1".to_string(),
            request_id: "q-rate-over".to_string(),
            answers: None,
            notes: None,
            response: Some("Yes".to_string()),
            reason: "over limit".to_string(),
        }),
    )
    .await
    .expect_err("answer rate limited");
    assert_eq!(over.status(), StatusCode::TOO_MANY_REQUESTS);

    let audit = store::list_audit(&state.paths, Some("claude/worker"), 30);
    assert!(audit
        .iter()
        .any(|e| e.action == "answer_question" && e.request_id.as_deref() == Some("q-1")));
}

#[tokio::test]
async fn send_message_delivery_modes_queue_steer_interrupt_and_audit() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "worker", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "no-steer", SessionScope::Owned, "/repo");

    // 1. Idle target -> immediate delivery (`delivered`, `queued == false`, no queuePosition).
    let direct = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: "claude/worker".to_string(),
            message: "start initial task".to_string(),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect("idle send")
    .0;
    assert!(direct.accepted);
    assert!(!direct.queued);
    assert_eq!(direct.delivery_status, SendDeliveryStatus::Delivered);
    assert_eq!(direct.queue_position, None);
    assert!(!direct.interrupted);
    assert!(!direct.qid.is_empty());

    // 2. Mark worker busy -> `delivery=queue` queues at position 1, second at position 2.
    cfg.lock().unwrap().busy_sessions.insert((Source::Claude, "worker".to_string()));
    let q1 = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: "claude/worker".to_string(),
            message: "queued message 1".to_string(),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect("queued 1")
    .0;
    assert!(q1.queued);
    assert_eq!(q1.delivery_status, SendDeliveryStatus::Queued);
    assert_eq!(q1.queue_position, Some(1));

    let q2 = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: "claude/worker".to_string(),
            message: "queued message 2".to_string(),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect("queued 2")
    .0;
    assert!(q2.queued);
    assert_eq!(q2.delivery_status, SendDeliveryStatus::Queued);
    assert_eq!(q2.queue_position, Some(2));

    // 3. `delivery=steer` succeeds on Claude/Codex -> `steered`, `queued == false`, audited with reason.
    let steered = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: "claude/worker".to_string(),
            message: "urgent spec change".to_string(),
            delivery: SendDeliveryMode::Steer,
            queue_position: None,
            reason: Some("boss changed requirements".to_string()),
            idempotency_key: None,
        }),
    )
    .await
    .expect("steered")
    .0;
    assert!(!steered.queued);
    assert_eq!(steered.delivery_status, SendDeliveryStatus::Steered);
    assert_eq!(steered.queue_position, None);
    assert!(steered.steer_note.is_none());

    // 4. `read_session` surfaces queuedMessages (including steered flag and 1-based positions):
    //    the steered message went to the head of the queue, ahead of the two it jumped.
    let read = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "claude/worker".to_string(),
            limit: None,
            include_tools: None,
        }),
    )
    .await
    .expect("read queuedMessages")
    .0;
    assert_eq!(read.queued_messages.len(), 3);
    assert_eq!(read.queued_messages[0].qid, steered.qid);
    assert_eq!(read.queued_messages[0].position, 1);
    assert!(read.queued_messages[0].steered);
    assert_eq!(read.queued_messages[1].qid, q1.qid);
    assert_eq!(read.queued_messages[1].position, 2);
    assert!(!read.queued_messages[1].steered);
    assert_eq!(read.queued_messages[2].qid, q2.qid);
    assert_eq!(read.queued_messages[2].position, 3);

    // 5. `delivery=steer` refused by provider (e.g. ACP) falls back safely to `queued` + `steerNote`.
    {
        let mut c = cfg.lock().unwrap();
        c.busy_sessions.insert((Source::Claude, "no-steer".to_string()));
        c.refuse_steer_for.insert(
            (Source::Claude, "no-steer".to_string()),
            "acp agent takes the next message when the turn in flight ends".to_string(),
        );
    }
    let fallback = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: "claude/no-steer".to_string(),
            message: "try steering acp".to_string(),
            delivery: SendDeliveryMode::Steer,
            queue_position: None,
            reason: Some("prefer immediate".to_string()),
            idempotency_key: None,
        }),
    )
    .await
    .expect("steer refusal falls back to queued")
    .0;
    assert!(fallback.queued);
    assert_eq!(fallback.delivery_status, SendDeliveryStatus::Queued);
    assert_eq!(fallback.queue_position, Some(1));
    assert!(
        fallback.steer_note.as_deref().is_some_and(|n| n.contains("delivery='interrupt'")),
        "expected steer_note explaining refusal and interrupt option: {:?}",
        fallback.steer_note
    );

    // 6. `delivery=interrupt` stops the active turn as the message lands at the head of the
    //    queue, ahead of the message queued before it, and audits reason.
    let interrupted = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: "claude/no-steer".to_string(),
            message: "abort old work, do this instead".to_string(),
            delivery: SendDeliveryMode::Interrupt,
            queue_position: None,
            reason: Some("old instruction superseded".to_string()),
            idempotency_key: None,
        }),
    )
    .await
    .expect("interrupt send")
    .0;
    assert!(interrupted.interrupted);
    assert!(interrupted.queued);
    assert_eq!(interrupted.delivery_status, SendDeliveryStatus::Queued);
    assert_eq!(interrupted.queue_position, Some(1), "it runs next");
    assert_eq!(interrupted.queue_end, Some(QueuePosition::Head));
    assert_eq!(cfg.lock().unwrap().interrupted_sessions, vec![(Source::Claude, "no-steer".to_string())]);

    let worker_audit = store::list_audit(&state.paths, Some("claude/worker"), 10);
    assert!(worker_audit.iter().any(|e| {
        e.action == "send_message"
            && e.request_id.as_deref() == Some(steered.qid.as_str())
            && e.summary.contains("delivery=steer")
            && e.summary.contains("status=steered")
            && e.reason.as_deref() == Some("boss changed requirements")
    }));
    let no_steer_audit = store::list_audit(&state.paths, Some("claude/no-steer"), 10);
    assert!(no_steer_audit.iter().any(|e| {
        e.action == "send_message"
            && e.request_id.as_deref() == Some(interrupted.qid.as_str())
            && e.summary.contains("delivery=interrupt")
            && e.summary.contains("queue=head")
            && e.summary.contains("interrupted=true")
            && e.reason.as_deref() == Some("old instruction superseded")
    }));
}

/// `caller` sends `message` to `claude/worker` the way `send_message` does.
async fn send_to_worker(
    state: &DriveState,
    caller: &str,
    message: &str,
    delivery: SendDeliveryMode,
    queue_position: Option<QueuePosition>,
) -> SendAgentMessageResponse {
    send_agent_message(
        State(state.clone()),
        caller_of(caller),
        ApiJson(SendAgentMessageBody {
            target: "claude/worker".to_string(),
            message: message.to_string(),
            delivery,
            queue_position,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect("send_message")
    .0
}

/// The qids of `claude/worker`'s queue as `read_session` lists them, with
/// their positions checked.
async fn worker_queue(state: &DriveState) -> Vec<String> {
    let read = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "claude/worker".to_string(),
            limit: None,
            include_tools: None,
        }),
    )
    .await
    .expect("read_session")
    .0;
    for (index, queued) in read.queued_messages.iter().enumerate() {
        assert_eq!(queued.position, index + 1, "{:?}", read.queued_messages);
    }
    read.queued_messages.into_iter().map(|queued| queued.qid).collect()
}

/// `queuePosition` picks the end of the queue a waiting message goes to:
/// `tail` by default for `queue`, `head` by default for `interrupt` and
/// `steer`, and either when named. The response says where it landed, and
/// `read_session` and `cancel_queued_message` agree with it.
#[tokio::test]
async fn send_message_puts_a_waiting_message_at_the_head_or_the_tail_of_the_queue() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "worker", SessionScope::Owned, "/repo");
    // A second sender: one pair may send six messages a minute.
    add_session(dir.path(), &cfg, "lead", SessionScope::Owned, "/repo");
    let worker = (Source::Claude, "worker".to_string());

    // An idle target takes the message at once, whatever end it asked for,
    // and an interrupt finds nothing to stop.
    let idle = send_to_worker(&state, "boss", "right away", SendDeliveryMode::Interrupt, None).await;
    assert_eq!(idle.delivery_status, SendDeliveryStatus::Delivered);
    assert_eq!((idle.queue_position, idle.queue_end, idle.interrupted), (None, None, false));
    assert!(cfg.lock().unwrap().interrupted_sessions.is_empty());

    cfg.lock().unwrap().busy_sessions.insert(worker.clone());
    let first = send_to_worker(&state, "boss", "first", SendDeliveryMode::Queue, None).await;
    let second = send_to_worker(&state, "boss", "second", SendDeliveryMode::Queue, Some(QueuePosition::Tail)).await;
    assert_eq!(
        (first.queue_position, first.queue_end),
        (Some(1), Some(QueuePosition::Tail)),
        "tail by default"
    );
    assert_eq!((second.queue_position, second.queue_end), (Some(2), Some(QueuePosition::Tail)));

    // Named, the head: ahead of both, listed first, and still cancellable.
    let jumped = send_to_worker(&state, "boss", "jumped", SendDeliveryMode::Queue, Some(QueuePosition::Head)).await;
    assert_eq!(jumped.delivery_status, SendDeliveryStatus::Queued);
    assert_eq!((jumped.queue_position, jumped.queue_end), (Some(1), Some(QueuePosition::Head)));
    assert!(!jumped.interrupted, "only an interrupt stops the turn");
    assert_eq!(worker_queue(&state).await, [jumped.qid.clone(), first.qid.clone(), second.qid.clone()]);
    cancel_agent_queued_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(CancelQueuedMessageBody {
            target: "claude/worker".to_string(),
            qid: jumped.qid.clone(),
            reason: None,
        }),
    )
    .await
    .expect("a message sent to the head is cancelled like any other");
    assert_eq!(worker_queue(&state).await, [first.qid.clone(), second.qid.clone()]);

    // An interrupt names no end: the head, and the turn in flight is stopped.
    let urgent = send_to_worker(&state, "boss", "urgent", SendDeliveryMode::Interrupt, None).await;
    assert_eq!(urgent.delivery_status, SendDeliveryStatus::Queued);
    assert_eq!((urgent.queue_position, urgent.queue_end), (Some(1), Some(QueuePosition::Head)));
    assert!(urgent.interrupted);
    assert_eq!(cfg.lock().unwrap().interrupted_sessions, vec![worker.clone()]);
    assert_eq!(worker_queue(&state).await, [urgent.qid.clone(), first.qid.clone(), second.qid.clone()]);

    // An interrupt that names the tail stops the turn and waits its turn.
    let behind = send_to_worker(&state, "boss", "behind", SendDeliveryMode::Interrupt, Some(QueuePosition::Tail)).await;
    assert_eq!((behind.queue_position, behind.queue_end), (Some(4), Some(QueuePosition::Tail)));
    assert!(behind.interrupted);

    // A steer the provider refuses leaves the message at the head by default.
    cfg.lock().unwrap().refuse_steer_for.insert(
        worker.clone(),
        "the agent takes the next message when the turn in flight ends".to_string(),
    );
    let steer = send_to_worker(&state, "lead", "steer me", SendDeliveryMode::Steer, None).await;
    assert_eq!(steer.delivery_status, SendDeliveryStatus::Queued);
    assert_eq!((steer.queue_position, steer.queue_end), (Some(1), Some(QueuePosition::Head)));
    assert!(steer.steer_note.is_some());
    assert_eq!(
        worker_queue(&state).await,
        [
            steer.qid.clone(),
            urgent.qid.clone(),
            first.qid.clone(),
            second.qid.clone(),
            behind.qid.clone()
        ]
    );

    let audit = store::list_audit(&state.paths, Some("claude/worker"), 20);
    let summary = |qid: &str| {
        audit
            .iter()
            .find(|e| e.request_id.as_deref() == Some(qid))
            .map(|e| e.summary.clone())
            .unwrap_or_default()
    };
    assert!(summary(&first.qid).contains("delivery=queue, queue=tail"), "{}", summary(&first.qid));
    assert!(
        summary(&urgent.qid).contains("delivery=interrupt, queue=head"),
        "{}",
        summary(&urgent.qid)
    );
    assert!(
        summary(&behind.qid).contains("delivery=interrupt, queue=tail"),
        "{}",
        summary(&behind.qid)
    );
}

/// `queuePosition` takes `head` and `tail` and nothing else.
#[test]
fn queue_position_reads_head_and_tail_only() {
    let body = |position: Value| {
        serde_json::from_value::<SendAgentMessageBody>(serde_json::json!({
            "target": "claude/worker",
            "message": "hi",
            "queuePosition": position,
        }))
    };
    assert_eq!(body(Value::from("head")).expect("head").queue_position, Some(QueuePosition::Head));
    assert_eq!(body(Value::from("tail")).expect("tail").queue_position, Some(QueuePosition::Tail));
    assert_eq!(body(Value::Null).expect("null is absent").queue_position, None);
    assert!(body(Value::from("middle")).is_err());
    assert!(body(Value::from(1)).is_err());
}

#[tokio::test]
async fn cancel_queued_message_enforces_guardrails_and_updates_read_session() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "worker", SessionScope::Owned, "/repo");
    cfg.lock().unwrap().busy_sessions.insert((Source::Claude, "worker".to_string()));

    let queued = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: "claude/worker".to_string(),
            message: "stale instruction".to_string(),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect("queue message")
    .0;
    let steered = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: "claude/worker".to_string(),
            message: "already steered".to_string(),
            delivery: SendDeliveryMode::Steer,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect("steer message")
    .0;

    // Self-cancel is rejected with 400.
    let self_err = cancel_agent_queued_message(
        State(state.clone()),
        caller_of("worker"),
        ApiJson(CancelQueuedMessageBody {
            target: "claude/worker".to_string(),
            qid: queued.qid.clone(),
            reason: None,
        }),
    )
    .await
    .expect_err("self cancel rejected");
    assert_eq!(self_err.status(), StatusCode::BAD_REQUEST);

    // Cancelling an already-steered message returns 409 Conflict.
    let steered_err = cancel_agent_queued_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(CancelQueuedMessageBody {
            target: "claude/worker".to_string(),
            qid: steered.qid.clone(),
            reason: None,
        }),
    )
    .await
    .expect_err("already steered cannot be cancelled");
    assert_eq!(steered_err.status(), StatusCode::CONFLICT);

    // Cancelling an unsteered queued message succeeds, audits, and disappears from read_session.
    let cancelled = cancel_agent_queued_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(CancelQueuedMessageBody {
            target: "claude/worker".to_string(),
            qid: queued.qid.clone(),
            reason: Some("superseded".to_string()),
        }),
    )
    .await
    .expect("cancel queued message")
    .0;
    assert!(cancelled.cancelled);
    assert_eq!(cancelled.target, "claude/worker");
    assert_eq!(cancelled.qid, queued.qid);

    // Second cancel of the same qid returns 404 Not Found.
    let missing_err = cancel_agent_queued_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(CancelQueuedMessageBody {
            target: "claude/worker".to_string(),
            qid: queued.qid.clone(),
            reason: None,
        }),
    )
    .await
    .expect_err("already removed");
    assert_eq!(missing_err.status(), StatusCode::NOT_FOUND);

    let read = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "claude/worker".to_string(),
            limit: None,
            include_tools: None,
        }),
    )
    .await
    .expect("read after cancel")
    .0;
    assert_eq!(read.queued_messages.len(), 1);
    assert_eq!(read.queued_messages[0].qid, steered.qid);

    let audit = store::list_audit(&state.paths, Some("claude/worker"), 10);
    assert!(audit.iter().any(|e| {
        e.action == "cancel_queued_message" && e.request_id.as_deref() == Some(queued.qid.as_str()) && e.reason.as_deref() == Some("superseded")
    }));
}

/// One `start_session` from `boss` in `cwd`, naming `account` as the wire would.
async fn start_on(state: &DriveState, cwd: &Path, source: Source, account: Option<Option<&str>>) -> Result<StartAgentSessionResponse, ApiError> {
    start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: cwd.to_string_lossy().into_owned(),
            initial_prompt: "check in".to_string(),
            source: Some(source),
            account: account.map(|named| named.map(str::to_string)),
            ..Default::default()
        }),
    )
    .await
    .map(|started| started.0)
}

#[tokio::test]
async fn start_session_runs_on_the_account_it_names_refuses_unknown_ones_and_records_it() {
    use droppen_accounts::store::Credential;

    let (dir, state, cfg) = build_harness();
    let repo_dir = dir.path().join("project");
    std::fs::create_dir_all(&repo_dir).expect("mkdir");
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "boss",
        SessionScope::Owned,
        &repo_dir.to_string_lossy(),
        Some("chief"),
        SessionStatus::Running,
        "2026-10-10T00:00:00.000Z",
    );
    state.drive.agents.set_limits(crate::agents::AgentsLimits {
        max_starts_per_hour: None,
        max_active_spawned: None,
        max_answers_per_minute: None,
        max_scheduled_starts_per_hour: None,
        max_scheduled_messages_per_hour: None,
        schedules: droppen_http::config::AgentSchedules::Manage,
        approvals: droppen_http::config::AgentApprovals::On,
    });
    let env = |block: &str| Credential::Env(droppen_base::env_block::parse_env_block(block).expect("env block"));
    let accounts = &state.drive.accounts;
    let gateway = accounts
        .create(
            "Opencolo Deepseek",
            AccountProvider::Claude,
            env("ANTHROPIC_BASE_URL=https://gateway.invalid\nANTHROPIC_AUTH_TOKEN=gw-secret-token"),
        )
        .await
        .expect("gateway account");
    let work = accounts
        .create("Work", AccountProvider::Claude, Credential::Oauth("sk-ant-oat01-work-secret".to_string()))
        .await
        .expect("work account");
    let codex = accounts
        .create("Codex key", AccountProvider::Codex, env("OPENAI_API_KEY=sk-codex-secret"))
        .await
        .expect("codex account");
    for token in ["twin-a-secret", "twin-b-secret"] {
        accounts
            .create("Twin", AccountProvider::Claude, env(&format!("ANTHROPIC_AUTH_TOKEN={token}")))
            .await
            .expect("twin account");
    }
    let secrets = ["gw-secret-token", "sk-ant-oat01-work-secret", "sk-codex-secret", "twin-a-secret"];
    let gateway_named = AgentAccount {
        id: Some(gateway.id.clone()),
        name: "Opencolo Deepseek".to_string(),
    };

    // 1. An explicit id starts on that account, and every record names it by id and name.
    let started = start_on(&state, &repo_dir, Source::Claude, Some(Some(gateway.id.as_str())))
        .await
        .expect("start on the gateway account");
    assert_eq!(started.account.as_ref(), Some(&gateway_named));
    {
        let guard = cfg.lock().unwrap();
        let spawned = guard.starts.last().expect("one start");
        assert_eq!(spawned.account, AccountChoice::Account(gateway.id.clone()));
        assert!(
            spawned
                .text
                .contains(&format!(" account=\"Opencolo Deepseek\" account-id=\"{}\"", gateway.id)),
            "{}",
            spawned.text
        );
        assert!(secrets.iter().all(|secret| !spawned.text.contains(secret)));
    }
    assert_eq!(
        store::get_meta(&state.paths, Source::Claude, &started.id).and_then(|meta| meta.account),
        Some(gateway_named.clone())
    );
    let audit = store::list_audit(&state.paths, Some(started.session_ref.as_str()), 10);
    let entry = audit.iter().find(|e| e.action == "start_session").expect("start audit");
    assert!(
        entry.summary.contains(&format!("account=Opencolo Deepseek ({})", gateway.id)),
        "{}",
        entry.summary
    );
    let expected_payload = format!(
        "source=claude\ncwd={}\npermission=auto\npermission_source=default\naccount={}\nprompt=check in",
        repo_dir.to_string_lossy(),
        gateway.id
    );
    assert_eq!(
        entry.content_sha256,
        sha256_hex(expected_payload.as_bytes()),
        "the hashed payload names the account"
    );
    let response = serde_json::to_string(&started).expect("encode");
    assert!(response.contains(r#""account":{"id":""#), "{response}");
    assert!(secrets.iter().all(|secret| !response.contains(secret) && !entry.summary.contains(secret)));

    // 2. The account's name (any case) stands for its id, also under the `profile` alias.
    let by_name: StartAgentSessionBody = serde_json::from_value(serde_json::json!({
        "cwd": repo_dir.to_string_lossy(),
        "initialPrompt": "check in",
        "profile": "opencolo deepseek",
    }))
    .expect("profile alias");
    assert_eq!(by_name.account, Some(Some("opencolo deepseek".to_string())));
    let started = start_on(&state, &repo_dir, Source::Claude, Some(Some(" opencolo DEEPSEEK ")))
        .await
        .expect("start by name");
    assert_eq!(started.account.as_ref(), Some(&gateway_named));
    assert_eq!(
        cfg.lock().unwrap().starts.last().map(|s| s.account.clone()),
        Some(AccountChoice::Account(gateway.id.clone()))
    );

    // 3. `null` and "local" are the CLI's own login, even with a default configured.
    let null_body: StartAgentSessionBody = serde_json::from_value(serde_json::json!({
        "cwd": repo_dir.to_string_lossy(),
        "initialPrompt": "check in",
        "account": null,
    }))
    .expect("null account");
    assert_eq!(null_body.account, Some(None));
    let absent_body: StartAgentSessionBody = serde_json::from_value(serde_json::json!({
        "cwd": repo_dir.to_string_lossy(),
        "initialPrompt": "check in",
    }))
    .expect("absent account");
    assert_eq!(absent_body.account, None);
    let claude_local = accounts
        .list()
        .await
        .into_iter()
        .find(|a| a.provider == AccountProvider::Claude && a.kind == droppen_accounts::store::AccountKind::Local)
        .expect("seeded claude local account");
    let codex_local = accounts
        .list()
        .await
        .into_iter()
        .find(|a| a.provider == AccountProvider::Codex && a.kind == droppen_accounts::store::AccountKind::Local)
        .expect("seeded codex local account");
    let agy_local = accounts
        .list()
        .await
        .into_iter()
        .find(|a| a.provider == AccountProvider::Agy && a.kind == droppen_accounts::store::AccountKind::Local)
        .expect("seeded agy local account");
    let claude_local_named = AgentAccount {
        id: Some(claude_local.id.clone()),
        name: claude_local.label.clone(),
    };
    let codex_local_named = AgentAccount {
        id: Some(codex_local.id.clone()),
        name: codex_local.label.clone(),
    };
    let agy_local_named = AgentAccount {
        id: Some(agy_local.id.clone()),
        name: agy_local.label.clone(),
    };

    accounts
        .set_default(Some(work.id.as_str()), AccountProvider::Claude)
        .await
        .expect("default account");
    for local in [None, Some("local"), Some("LOCAL")] {
        let started = start_on(&state, &repo_dir, Source::Claude, Some(local))
            .await
            .expect("start on the local login");
        assert_eq!(started.account.as_ref(), Some(&claude_local_named));
        let guard = cfg.lock().unwrap();
        let spawned = guard.starts.last().expect("start");
        assert_eq!(spawned.account, AccountChoice::Account(claude_local.id.clone()));
        assert!(
            spawned
                .text
                .contains(&format!(" account=\"{}\" account-id=\"{}\"", claude_local.label, claude_local.id)),
            "{}",
            spawned.text
        );
    }

    // Renaming the Local account keeps `"local"` as an alias for it.
    let renamed_local = accounts
        .update(
            &claude_local.id,
            droppen_accounts::store::AccountPatch {
                label: Some("My Mac".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("rename local account")
        .expect("local account exists");
    let renamed_local_named = AgentAccount {
        id: Some(renamed_local.id.clone()),
        name: "My Mac".to_string(),
    };
    for pick in [None, Some("local"), Some("My Mac")] {
        let started = start_on(&state, &repo_dir, Source::Claude, Some(pick))
            .await
            .expect("start on renamed local account");
        assert_eq!(started.account.as_ref(), Some(&renamed_local_named));
        assert_eq!(
            cfg.lock().unwrap().starts.last().map(|s| s.account.clone()),
            Some(AccountChoice::Account(claude_local.id.clone()))
        );
    }

    // 4. Absent is New Session's default: the configured default account, else auto-rotate.
    let defaulted = start_on(&state, &repo_dir, Source::Claude, None)
        .await
        .expect("start on the default account");
    let work_named = AgentAccount {
        id: Some(work.id.clone()),
        name: "Work".to_string(),
    };
    assert_eq!(defaulted.account.as_ref(), Some(&work_named));
    assert_eq!(
        cfg.lock().unwrap().starts.last().map(|s| s.account.clone()),
        Some(AccountChoice::Account(work.id.clone()))
    );
    assert_eq!(
        store::get_meta(&state.paths, Source::Claude, &defaulted.id).and_then(|meta| meta.account),
        Some(work_named.clone())
    );
    let audit = store::list_audit(&state.paths, Some(defaulted.session_ref.as_str()), 10);
    assert!(audit
        .iter()
        .any(|e| e.action == "start_session" && e.summary.contains(&format!("account=Work ({})", work.id))));
    accounts.clear_default(AccountProvider::Claude).await.expect("clear default");
    let undefaulted = start_on(&state, &repo_dir, Source::Claude, None)
        .await
        .expect("start with no default picks an eligible pool account");
    let undefaulted_id = undefaulted.account.as_ref().and_then(|a| a.id.clone()).expect("resolved account id");
    assert!(
        undefaulted_id == claude_local.id || undefaulted_id == work.id,
        "unexpected pool pick: {:?}",
        undefaulted.account
    );
    assert_eq!(
        cfg.lock().unwrap().starts.last().map(|s| s.account.clone()),
        Some(AccountChoice::Account(undefaulted_id))
    );

    // 5. Unknown, ambiguous and other-CLI accounts are refused before anything starts.
    let starts_before = cfg.lock().unwrap().starts.len();
    for (named, wanted) in [
        ("", "account is empty"),
        ("   ", "account is empty"),
        ("6c0e4b39-0000-4000-8000-000000000000", "unknown account"),
        ("No Such Gateway", "unknown account"),
        ("Twin", "more than one claude account"),
        (codex.id.as_str(), "provider_mismatch"),
        ("Codex key", "provider_mismatch"),
    ] {
        let err = start_on(&state, &repo_dir, Source::Claude, Some(Some(named)))
            .await
            .expect_err(&format!("{named} refused"));
        assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{named}");
        assert!(err.body().to_string().contains(wanted), "{named}: {}", err.body());
    }
    assert_eq!(cfg.lock().unwrap().starts.len(), starts_before, "no refused start reached the provider");

    // 6. Codex takes its own accounts the same way.
    let codex_started = start_on(&state, &repo_dir, Source::Codex, Some(Some("Codex key")))
        .await
        .expect("codex start on its account");
    assert_eq!(
        codex_started.account,
        Some(AgentAccount {
            id: Some(codex.id.clone()),
            name: "Codex key".to_string(),
        })
    );
    assert_eq!(
        cfg.lock().unwrap().starts.last().map(|s| s.account.clone()),
        Some(AccountChoice::Account(codex.id.clone()))
    );

    // 7. An ACP agent runs on its own configuration: no named account, `null` is no choice.
    let acp = account_pick(&state.drive, Source::Acp, Some(Some(gateway.id.as_str())))
        .await
        .expect_err("acp refuses an account");
    assert_eq!(acp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        account_pick(&state.drive, Source::Acp, Some(None)).await.expect("null"),
        AccountPick::Local
    );
    assert_eq!(account_pick(&state.drive, Source::Acp, None).await.expect("absent"), AccountPick::Unset);

    // 8. list_accounts names every account by id, name and kind, and where an unnamed start goes (including agy).
    accounts
        .set_default(Some(gateway.id.as_str()), AccountProvider::Claude)
        .await
        .expect("default account");
    let listed = list_agent_accounts(State(state.clone()), caller_of("boss"))
        .await
        .expect("list accounts")
        .0;
    assert_eq!(listed.accounts.len(), 8);
    assert!(listed.accounts.iter().any(|a| {
        a.id == gateway.id
            && a.name == "Opencolo Deepseek"
            && a.provider == AccountProvider::Claude
            && a.kind == droppen_accounts::store::AccountKind::Env
    }));
    assert!(listed.accounts.iter().any(|a| {
        a.id == claude_local.id
            && a.name == "My Mac"
            && a.provider == AccountProvider::Claude
            && a.kind == droppen_accounts::store::AccountKind::Local
    }));
    assert!(listed.accounts.iter().any(|a| a.id == codex.id && a.provider == AccountProvider::Codex));
    assert_eq!(listed.defaults.get("claude"), Some(&gateway_named));
    assert_eq!(listed.defaults.get("codex"), Some(&codex_local_named));
    assert_eq!(listed.defaults.get("agy"), Some(&agy_local_named));
    // Both place with New Session's stored default model, so the default
    // list_accounts names is where a start naming no account goes.
    state
        .drive
        .composer
        .update(
            Source::Claude,
            ModelRule::NAMED,
            None,
            &ComposerChoice {
                model: Optional(Some("opus".to_string())),
                ..Default::default()
            },
        )
        .await
        .expect("stored default model");
    let listed = list_agent_accounts(State(state.clone()), caller_of("boss"))
        .await
        .expect("list accounts")
        .0;
    let absent = start_on(&state, &repo_dir, Source::Claude, None).await.expect("start naming no account");
    assert_eq!(absent.model.as_deref(), Some("opus"));
    assert_eq!(absent.account.as_ref(), listed.defaults.get("claude"));
    let encoded = serde_json::to_string(&listed).expect("encode");
    assert!(secrets.iter().all(|secret| !encoded.contains(secret)), "{encoded}");
    assert!(!encoded.contains("ANTHROPIC_") && !encoded.contains("gateway.invalid"), "{encoded}");

    // 9. An account labelled "local" is reached by its id and shown by its own
    //    label and id; the name "local" is then ambiguous and refused while
    //    `null` still unambiguously hits the `Local` account.
    let labelled = accounts
        .create("Local", AccountProvider::Claude, env("ANTHROPIC_AUTH_TOKEN=labelled-local-secret"))
        .await
        .expect("account labelled local");
    let err = start_on(&state, &repo_dir, Source::Claude, Some(Some("local")))
        .await
        .expect_err("\"local\" is ambiguous");
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    assert!(err.body().to_string().contains(&labelled.id), "{}", err.body());
    let started = start_on(&state, &repo_dir, Source::Claude, Some(Some(labelled.id.as_str())))
        .await
        .expect("start on the account labelled local");
    assert_eq!(
        started.account,
        Some(AgentAccount {
            id: Some(labelled.id.clone()),
            name: "Local".to_string(),
        })
    );
    {
        let guard = cfg.lock().unwrap();
        let spawned = guard.starts.last().expect("start");
        assert_eq!(spawned.account, AccountChoice::Account(labelled.id.clone()));
        assert!(
            spawned.text.contains(&format!(" account=\"Local\" account-id=\"{}\"", labelled.id)),
            "{}",
            spawned.text
        );
    }
    let local = start_on(&state, &repo_dir, Source::Claude, Some(None))
        .await
        .expect("null is still the local login");
    assert_eq!(local.account.as_ref(), Some(&renamed_local_named));

    // 10. Deleting the Local account makes both `null` and `"local"` return 400.
    accounts.delete(&claude_local.id).await.expect("delete claude local");
    for pick in [None, Some("local")] {
        let err = start_on(&state, &repo_dir, Source::Claude, Some(pick))
            .await
            .expect_err("deleted local returns 400");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{pick:?}");
    }

    // 11. Deleting ALL accounts for a provider makes omitted `account` return 400
    //     and removes the provider from `list_accounts.defaults`.
    accounts.delete(&agy_local.id).await.expect("delete agy local");
    let listed_after = list_agent_accounts(State(state.clone()), caller_of("boss"))
        .await
        .expect("list accounts after deleting agy")
        .0;
    assert!(!listed_after.defaults.contains_key("agy"));
    let err = start_on(&state, &repo_dir, Source::Agy, None).await.expect_err("0 accounts returns 400");
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn start_session_defaults_to_auto_never_inherits_dangerous_default_and_audits_provenance() {
    let (dir, state, cfg) = build_harness();
    let repo_dir = dir.path().join("repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir");
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, &repo_dir.to_string_lossy());

    // Configure mock ACP agents with varying published permission lists.
    {
        let mut guard = cfg.lock().unwrap();
        guard.acp_permissions.insert(
            "agy".to_string(),
            // Turbo last, as the ACP provider appends it for agy (#735).
            vec!["default".into(), "accept-edits".into(), "auto".into(), "plan".into(), "turbo".into()],
        );
        guard.acp_permissions.insert(
            "gemini".to_string(),
            vec!["default".into(), "accept-edits".into(), "yolo".into(), "plan".into()],
        );
        guard.acp_permissions.insert("minimal".to_string(), vec!["default".into(), "plan".into()]);
    }

    // 1. A Claude session picks `bypassPermissions`, moving the Claude UI default.
    //    An agent calling `start_session` without `permission` must default to `auto`
    //    (NEVER inherit `bypassPermissions`) while still inheriting `model` and `effort`.
    state
        .drive
        .composer
        .update(
            Source::Claude,
            ModelRule::NAMED,
            Some("other-session"),
            &ComposerChoice {
                model: Optional(Some("opus".to_string())),
                effort: Optional(Some("high".to_string())),
                permission: Optional(Some("bypassPermissions".to_string())),
                ..Default::default()
            },
        )
        .await
        .expect("store claude dangerous default");

    let claude_omitted = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "do work without explicit permission".to_string(),
            source: Some(Source::Claude),
            ..Default::default()
        }),
    )
    .await
    .expect("start claude with omitted permission")
    .0;
    assert_eq!(claude_omitted.model.as_deref(), Some("opus"));
    assert_eq!(claude_omitted.effort.as_deref(), Some("high"));
    assert_eq!(claude_omitted.permission.as_deref(), Some("auto"));
    assert_eq!(claude_omitted.permission_source, StartPermissionSource::Default);

    // 2. Codex dangerous default (`danger-full-access`) is never inherited; omitted
    //    permission defaults to `auto` (Codex workspace-write), while explicit passes through.
    state
        .drive
        .composer
        .update(
            Source::Codex,
            ModelRule::NAMED,
            Some("codex-session"),
            &ComposerChoice {
                permission: Optional(Some("danger-full-access".to_string())),
                ..Default::default()
            },
        )
        .await
        .expect("store codex dangerous default");

    let codex_omitted = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "codex omitted".to_string(),
            source: Some(Source::Codex),
            ..Default::default()
        }),
    )
    .await
    .expect("start codex with omitted permission")
    .0;
    assert_eq!(codex_omitted.permission.as_deref(), Some("auto"));
    assert_eq!(codex_omitted.permission_source, StartPermissionSource::Default);

    // 3. Explicit dangerous modes (`bypassPermissions`, `danger-full-access`, `turbo`) still pass.
    let claude_explicit = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "claude explicit".to_string(),
            source: Some(Source::Claude),
            permission: Some("bypassPermissions".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("start claude with explicit dangerous permission")
    .0;
    assert_eq!(claude_explicit.permission.as_deref(), Some("bypassPermissions"));
    assert_eq!(claude_explicit.permission_source, StartPermissionSource::Explicit);

    let codex_explicit = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "codex explicit".to_string(),
            source: Some(Source::Codex),
            permission: Some("danger-full-access".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("start codex with explicit dangerous permission")
    .0;
    assert_eq!(codex_explicit.permission.as_deref(), Some("danger-full-access"));
    assert_eq!(codex_explicit.permission_source, StartPermissionSource::Explicit);

    // 4. ACP agents: `agy` defaults to its `auto` mode; `gemini` picks non-dangerous
    //    `accept-edits` (skipping `yolo`); `minimal` leaves `None`; explicit `turbo` passes.
    let agy_omitted = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "agy omitted".to_string(),
            source: Some(Source::Acp),
            acp_agent: Some("agy".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("start agy with omitted permission")
    .0;
    assert_eq!(agy_omitted.permission.as_deref(), Some("auto"));
    assert_eq!(agy_omitted.permission_source, StartPermissionSource::Default);

    let gemini_omitted = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "gemini omitted".to_string(),
            source: Some(Source::Acp),
            acp_agent: Some("gemini".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("start gemini with omitted permission")
    .0;
    assert_eq!(gemini_omitted.permission.as_deref(), Some("accept-edits"));
    assert_eq!(gemini_omitted.permission_source, StartPermissionSource::Default);

    let minimal_omitted = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "minimal omitted".to_string(),
            source: Some(Source::Acp),
            acp_agent: Some("minimal".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("start minimal with omitted permission")
    .0;
    assert_eq!(minimal_omitted.permission, None);
    assert_eq!(minimal_omitted.permission_source, StartPermissionSource::Default);

    let agy_turbo = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "agy explicit turbo".to_string(),
            source: Some(Source::Acp),
            acp_agent: Some("agy".to_string()),
            permission: Some("turbo".to_string()),
            ..Default::default()
        }),
    )
    .await
    .expect("start agy with explicit turbo")
    .0;
    assert_eq!(agy_turbo.permission.as_deref(), Some("turbo"));
    assert_eq!(agy_turbo.permission_source, StartPermissionSource::Explicit);

    // 5. Verify provenance envelopes and audit log record both mode and permission_source.
    {
        let guard = cfg.lock().unwrap();
        assert_eq!(guard.starts.len(), 8);
        assert!(guard.starts[0].text.contains("permission=\"auto\" permission-source=\"default\""));
        assert!(guard.starts[1].text.contains("permission=\"auto\" permission-source=\"default\""));
        assert!(guard.starts[2]
            .text
            .contains("permission=\"bypassPermissions\" permission-source=\"explicit\""));
        assert!(guard.starts[3]
            .text
            .contains("permission=\"danger-full-access\" permission-source=\"explicit\""));
        assert!(guard.starts[4].text.contains("permission=\"auto\" permission-source=\"default\""));
        assert!(guard.starts[5].text.contains("permission=\"accept-edits\" permission-source=\"default\""));
        assert!(guard.starts[6].text.contains("permission-source=\"default\""));
        assert!(!guard.starts[6].text.contains("permission=\""));
        assert!(guard.starts[7].text.contains("permission=\"turbo\" permission-source=\"explicit\""));
    }

    let claude_default_audit = store::list_audit(&state.paths, Some(&claude_omitted.session_ref), 5);
    assert!(claude_default_audit
        .iter()
        .any(|e| { e.action == "start_session" && e.summary.contains("permission=auto, permission_source=default") }));
    let claude_explicit_audit = store::list_audit(&state.paths, Some(&claude_explicit.session_ref), 5);
    assert!(claude_explicit_audit
        .iter()
        .any(|e| { e.action == "start_session" && e.summary.contains("permission=bypassPermissions, permission_source=explicit") }));
    let agy_default_audit = store::list_audit(&state.paths, Some(&agy_omitted.session_ref), 5);
    assert!(agy_default_audit
        .iter()
        .any(|e| { e.action == "start_session" && e.summary.contains("permission=auto, permission_source=default") }));
}

#[tokio::test]
async fn archive_and_unarchive_session_enforce_guardrails_list_archived_and_audit() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "peer-idle",
        SessionScope::Owned,
        "/repo",
        Some("worker-idle"),
        SessionStatus::Idle,
        "2026-10-10T01:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "peer-busy",
        SessionScope::Owned,
        "/repo",
        Some("worker-busy"),
        SessionStatus::Idle,
        "2026-10-10T02:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "peer-pending",
        SessionScope::Owned,
        "/repo",
        Some("worker-pending"),
        SessionStatus::Idle,
        "2026-10-10T03:00:00.000Z",
    );
    add_session(dir.path(), &cfg, "ext-1", SessionScope::External, "/repo");

    // 1. Self-archiving is rejected with 400 Bad Request.
    let self_err = archive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(ArchiveAgentSessionBody {
            target: "claude/boss".to_string(),
            reason: "clean up".to_string(),
            force: false,
        }),
    )
    .await
    .expect_err("self archive rejected");
    assert_eq!(self_err.status(), StatusCode::BAD_REQUEST);

    // Empty reason is rejected with 400 Bad Request.
    let no_reason = archive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(ArchiveAgentSessionBody {
            target: "claude/peer-idle".to_string(),
            reason: "   ".to_string(),
            force: false,
        }),
    )
    .await
    .expect_err("empty reason rejected");
    assert_eq!(no_reason.status(), StatusCode::BAD_REQUEST);

    // External session cannot be archived (404).
    let ext_err = archive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(ArchiveAgentSessionBody {
            target: "claude/ext-1".to_string(),
            reason: "cannot touch external".to_string(),
            force: false,
        }),
    )
    .await
    .expect_err("external session rejected");
    assert_eq!(ext_err.status(), StatusCode::NOT_FOUND);

    // 2. Normal archive of any owned session (not created by caller) succeeds.
    let archived = archive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(ArchiveAgentSessionBody {
            target: "worker-idle".to_string(),
            reason: "PR merged and done".to_string(),
            force: false,
        }),
    )
    .await
    .expect("archive idle owned session")
    .0;
    assert!(archived.archived);
    assert_eq!(archived.target, "claude/peer-idle");
    assert!(!archived.force);
    assert!(!archived.interrupted);

    // Default `list_agents` omits archived sessions.
    let default_list = list_agents(State(state.clone()), caller_of("boss"), ApiQuery(ListAgentsQuery::default()))
        .await
        .expect("default list")
        .0;
    assert!(default_list.agents.iter().all(|p| p.id != "peer-idle"));

    // `list_agents(includeArchived: true)` includes the archived session marked `archived: true`.
    let with_archived = list_agents(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ListAgentsQuery {
            include_archived: Some(true),
            ..Default::default()
        }),
    )
    .await
    .expect("list with archived")
    .0;
    let archived_row = with_archived.agents.iter().find(|p| p.id == "peer-idle").expect("archived peer listed");
    assert!(archived_row.archived);
    assert!(!archived_row.can_receive);

    // `activeOnly: true` excludes archived sessions even with `includeArchived: true`.
    let active_only = list_agents(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ListAgentsQuery {
            include_archived: Some(true),
            active_only: Some(true),
            ..Default::default()
        }),
    )
    .await
    .expect("active only list")
    .0;
    assert!(active_only.agents.iter().all(|p| p.id != "peer-idle"));

    // 3. Busy session (running turn + queued message) is rejected with 409 unless `force: true`.
    {
        let mut guard = cfg.lock().unwrap();
        let key = (Source::Claude, "peer-busy".to_string());
        guard.busy_sessions.insert(key.clone());
        guard.residents.insert(key.clone());
        guard.queues.entry(key).or_default().push(droppen_sessions::QueuedMessage {
            id: "q-pending-1".to_string(),
            text: "waiting turn".to_string(),
            steered: false,
        });
    }
    let busy_err = archive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(ArchiveAgentSessionBody {
            target: "claude/peer-busy".to_string(),
            reason: "stop busy worker".to_string(),
            force: false,
        }),
    )
    .await
    .expect_err("busy session refused without force");
    assert_eq!(busy_err.status(), StatusCode::CONFLICT);

    // Pending permission prompt also blocks archiving without `force: true`.
    state
        .drive
        .injections
        .host
        .permissions()
        .open(&make_perm_spec("perm-block-1", "peer-pending", "Bash: ls"), 100);
    let pending_err = archive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(ArchiveAgentSessionBody {
            target: "claude/peer-pending".to_string(),
            reason: "pending check".to_string(),
            force: false,
        }),
    )
    .await
    .expect_err("pending permission refused without force");
    assert_eq!(pending_err.status(), StatusCode::CONFLICT);

    // 4. `force: true` interrupts the active turn, drops unsteered queue, and archives cleanly.
    let forced = archive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(ArchiveAgentSessionBody {
            target: "claude/peer-busy".to_string(),
            reason: "superseded task".to_string(),
            force: true,
        }),
    )
    .await
    .expect("force archive busy session")
    .0;
    assert!(forced.archived);
    assert!(forced.force);
    assert!(forced.interrupted);
    assert_eq!(cfg.lock().unwrap().interrupted_sessions, vec![(Source::Claude, "peer-busy".to_string())]);

    // 5. `unarchive_session` restores archived session and rejects active (non-archived) ones.
    let not_archived_err = unarchive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(UnarchiveAgentSessionBody {
            target: "claude/peer-pending".to_string(),
            reason: None,
        }),
    )
    .await
    .expect_err("unarchive active session returns 409");
    assert_eq!(not_archived_err.status(), StatusCode::CONFLICT);

    let restored = unarchive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(UnarchiveAgentSessionBody {
            target: "worker-idle".to_string(),
            reason: Some("follow-up requested".to_string()),
        }),
    )
    .await
    .expect("unarchive archived session")
    .0;
    assert!(restored.unarchived);
    assert_eq!(restored.target, "claude/peer-idle");

    let after_restore = list_agents(State(state.clone()), caller_of("boss"), ApiQuery(ListAgentsQuery::default()))
        .await
        .expect("list after restore")
        .0;
    let restored_row = after_restore
        .agents
        .iter()
        .find(|p| p.id == "peer-idle")
        .expect("restored session back in default list");
    assert!(!restored_row.archived);

    // 6. Verify audit log records archive (normal & force) and unarchive with caller, target, reason.
    let idle_audit = store::list_audit(&state.paths, Some("claude/peer-idle"), 10);
    assert!(idle_audit.iter().any(|e| {
        e.action == "archive_session"
            && e.caller_ref == "claude/boss"
            && e.reason.as_deref() == Some("PR merged and done")
            && e.summary.contains("force=false")
    }));
    assert!(idle_audit
        .iter()
        .any(|e| { e.action == "unarchive_session" && e.caller_ref == "claude/boss" && e.reason.as_deref() == Some("follow-up requested") }));
    let busy_audit = store::list_audit(&state.paths, Some("claude/peer-busy"), 10);
    assert!(busy_audit.iter().any(|e| {
        e.action == "archive_session"
            && e.caller_ref == "claude/boss"
            && e.reason.as_deref() == Some("superseded task")
            && e.summary.contains("force=true, interrupted=true")
    }));
}

#[tokio::test]
async fn archive_agent_session_delegates_claude_busy_check_to_provider_and_keeps_non_claude_precheck() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "claude-wrapup",
        SessionScope::Owned,
        "/repo",
        Some("claude-wrapup"),
        SessionStatus::Running,
        "2026-10-10T01:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "claude-busy",
        SessionScope::Owned,
        "/repo",
        Some("claude-busy"),
        SessionStatus::Running,
        "2026-10-10T01:01:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Codex,
        "codex-busy",
        SessionScope::Owned,
        "/repo",
        Some("codex-busy"),
        SessionStatus::Running,
        "2026-10-10T01:02:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Acp,
        "acp-busy",
        SessionScope::Owned,
        "/repo",
        Some("acp-busy"),
        SessionStatus::Running,
        "2026-10-10T01:03:00.000Z",
    );

    {
        let mut guard = cfg.lock().unwrap();
        for key in [
            (Source::Claude, "claude-wrapup".to_string()),
            (Source::Claude, "claude-busy".to_string()),
            (Source::Codex, "codex-busy".to_string()),
            (Source::Acp, "acp-busy".to_string()),
        ] {
            guard.busy_sessions.insert(key.clone());
            guard.residents.insert(key);
        }
        guard.archive_allow_stale_busy.insert((Source::Claude, "claude-wrapup".to_string()));
        guard.archive_allow_stale_busy.insert((Source::Codex, "codex-busy".to_string()));
        guard.archive_allow_stale_busy.insert((Source::Acp, "acp-busy".to_string()));
    }

    // 1. Claude session in turn-end / finish wrap-up (mirror/summary still
    //    says Running, but driver-serialized `Run::archive` accepts): must
    //    bypass route-level mirror pre-check and archive with 200 OK.
    let ok = archive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(ArchiveAgentSessionBody {
            target: "claude/claude-wrapup".to_string(),
            reason: "turn finished".to_string(),
            force: false,
        }),
    )
    .await
    .expect("claude archive must delegate to driver rather than pre-rejecting on stale mirror")
    .0;
    assert!(ok.archived);
    assert_eq!(ok.target, "claude/claude-wrapup");

    // 2. Genuinely busy Claude session: `Run::archive` rejects with 409 and
    //    `archive_agent_session` preserves the original agent-route error
    //    format (including counts and `pass force=true to interrupt and archive`).
    let claude_busy_err = archive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(ArchiveAgentSessionBody {
            target: "claude/claude-busy".to_string(),
            reason: "still working".to_string(),
            force: false,
        }),
    )
    .await
    .expect_err("genuinely busy claude session must still return 409");
    assert_eq!(claude_busy_err.status(), StatusCode::CONFLICT);
    let busy_msg = claude_busy_err.body()["error"].as_str().unwrap_or_default();
    assert!(
        busy_msg.contains("target session claude/claude-busy is busy")
            && busy_msg.contains("running=true")
            && busy_msg.contains("pass force=true to interrupt and archive"),
        "delegated busy Claude error must preserve main agent-route format: {busy_msg}"
    );

    // 3. Non-Claude providers (Codex, ACP): keep existing route-level pre-check
    //    so busy sessions reject with 409 without invoking `Run::archive`.
    for (source, target) in [(Source::Codex, "codex/codex-busy"), (Source::Acp, "acp/acp-busy")] {
        let err = archive_agent_session(
            State(state.clone()),
            caller_of("boss"),
            ApiJson(ArchiveAgentSessionBody {
                target: target.to_string(),
                reason: "busy non-claude".to_string(),
                force: false,
            }),
        )
        .await
        .expect_err("non-claude busy session must still be pre-rejected at route layer");
        assert_eq!(err.status(), StatusCode::CONFLICT);
        assert!(
            !cfg.lock().unwrap().archive_calls.iter().any(|(s, _)| *s == source),
            "route pre-check must reject {target} before calling Run::archive"
        );
    }
}

#[tokio::test]
async fn archive_agent_session_keeps_route_precheck_for_non_resident_busy_claude() {
    // Owned Claude sessions with NO local resident (for example an adopted
    // legacy one-shot run or a terminal `--resume` session whose summary says
    // Running) must keep main's route-level pre-check instead of delegating to
    // `ClaudeCode::archive` (which archives immediately when no resident is
    // registered).
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "claude-terminal-run",
        SessionScope::Owned,
        "/repo",
        Some("claude-terminal-run"),
        SessionStatus::Running,
        "2026-10-10T01:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "claude-legacy-run",
        SessionScope::Owned,
        "/repo",
        Some("claude-legacy-run"),
        SessionStatus::Idle,
        "2026-10-10T01:01:00.000Z",
    );

    {
        let mut guard = cfg.lock().unwrap();
        // Neither session is in `guard.residents` (no local resident handle).
        guard.legacy_running_runs.insert((Source::Claude, "claude-legacy-run".to_string()));
        // Simulate real `ClaudeCode::archive` succeeding immediately when there
        // is no local resident.
        guard.archive_allow_stale_busy.insert((Source::Claude, "claude-terminal-run".to_string()));
        guard.archive_allow_stale_busy.insert((Source::Claude, "claude-legacy-run".to_string()));
    }

    for target in ["claude/claude-terminal-run", "claude/claude-legacy-run"] {
        let err = archive_agent_session(
            State(state.clone()),
            caller_of("boss"),
            ApiJson(ArchiveAgentSessionBody {
                target: target.to_string(),
                reason: "busy without resident".to_string(),
                force: false,
            }),
        )
        .await
        .expect_err("busy non-resident Claude session must still be refused at route layer");
        assert_eq!(err.status(), StatusCode::CONFLICT, "{target}");
        let msg = err.body()["error"].as_str().unwrap_or_default();
        assert!(
            msg.contains(&format!("target session {target} is busy"))
                && msg.contains("running=true")
                && msg.contains("pass force=true to interrupt and archive"),
            "{target}: unexpected message: {msg}"
        );
    }
    assert!(
        cfg.lock().unwrap().archive_calls.is_empty(),
        "route pre-check must reject non-resident busy Claude sessions before calling Run::archive"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_agent_session_records_audit_when_caller_disconnects_mid_archive() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "peer-disconnect",
        SessionScope::Owned,
        "/repo",
        Some("peer-disconnect"),
        SessionStatus::Idle,
        "2026-10-10T01:00:00.000Z",
    );
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "peer-disconnect-busy",
        SessionScope::Owned,
        "/repo",
        Some("peer-disconnect-busy"),
        SessionStatus::Running,
        "2026-10-10T01:01:00.000Z",
    );

    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (busy_entered_tx, busy_entered_rx) = tokio::sync::oneshot::channel();
    let (busy_release_tx, busy_release_rx) = tokio::sync::oneshot::channel();
    {
        let mut guard = cfg.lock().unwrap();
        let ok_key = (Source::Claude, "peer-disconnect".to_string());
        guard.residents.insert(ok_key.clone());
        guard.archive_gates.insert(ok_key, (entered_tx, release_rx));

        let busy_key = (Source::Claude, "peer-disconnect-busy".to_string());
        guard.residents.insert(busy_key.clone());
        guard.busy_sessions.insert(busy_key.clone());
        guard.archive_gates.insert(busy_key, (busy_entered_tx, busy_release_rx));
    }

    // 1. Archive succeeds after handler disconnects -> both archive marker and
    //    `agent_audit_log` record must be persisted.
    let ok_done_rx = register_archive_task_done_waiter(&state.paths.home, "claude/peer-disconnect");
    let state_for_ok = state.clone();
    let handler = tokio::spawn(async move {
        archive_agent_session(
            State(state_for_ok),
            caller_of("boss"),
            ApiJson(ArchiveAgentSessionBody {
                target: "claude/peer-disconnect".to_string(),
                reason: "caller disconnected mid-archive".to_string(),
                force: false,
            }),
        )
        .await
    });

    tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
        .await
        .expect("timed out waiting for provider archive to start")
        .expect("entered_tx dropped");

    // Simulate MCP client disconnect / axum cancelling the handler future.
    handler.abort();
    let _ = handler.await;

    // Allow the detached provider archive to finish and wait deterministically
    // for the detached route task itself to exit.
    let _ = release_tx.send(());
    tokio::time::timeout(std::time::Duration::from_secs(5), ok_done_rx)
        .await
        .expect("timed out waiting for detached archive route task to exit")
        .expect("ok_done_tx dropped");

    let is_archived = cfg.lock().unwrap().archived.contains(&(Source::Claude, "peer-disconnect".to_string()));
    let audits = store::list_audit(&state.paths, Some("claude/peer-disconnect"), 10);
    let has_audit = audits.iter().any(|e| {
        e.action == "archive_session"
            && e.caller_ref == "claude/boss"
            && e.reason.as_deref() == Some("caller disconnected mid-archive")
            && e.summary.contains("force=false")
    });
    assert!(
        is_archived && has_audit,
        "detached archive task exited without recording archive+audit (is_archived={is_archived}, audits={audits:?})"
    );

    // 2. Archive refuses (busy) after handler disconnects -> wait
    //    deterministically for the detached route task itself to finish before
    //    asserting neither archive marker nor audit entry was recorded.
    let busy_done_rx = register_archive_task_done_waiter(&state.paths.home, "claude/peer-disconnect-busy");
    let state_for_busy = state.clone();
    let busy_handler = tokio::spawn(async move {
        archive_agent_session(
            State(state_for_busy),
            caller_of("boss"),
            ApiJson(ArchiveAgentSessionBody {
                target: "claude/peer-disconnect-busy".to_string(),
                reason: "must not audit failed archive".to_string(),
                force: false,
            }),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), busy_entered_rx)
        .await
        .expect("timed out waiting for busy provider archive to start")
        .expect("busy_entered_tx dropped");
    busy_handler.abort();
    let _ = busy_handler.await;
    let _ = busy_release_tx.send(());
    tokio::time::timeout(std::time::Duration::from_secs(5), busy_done_rx)
        .await
        .expect("timed out waiting for detached busy archive route task to exit")
        .expect("busy_done_tx dropped");
    assert!(!cfg
        .lock()
        .unwrap()
        .archived
        .contains(&(Source::Claude, "peer-disconnect-busy".to_string())));
    assert!(
        store::list_audit(&state.paths, Some("claude/peer-disconnect-busy"), 10).is_empty(),
        "failed archive must not write an audit entry"
    );
}

/// A caller that goes away once its archive has started leaves no proxy token
/// of the session's extra MCP servers alive: the detached archive task revokes
/// them when the archive goes through (the route does so whatever the source),
/// and an archive refused as busy revokes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_agent_session_revokes_proxy_tokens_when_caller_disconnects_mid_archive() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    for (id, status, at) in [
        ("peer-revoke", SessionStatus::Idle, "2026-10-10T01:00:00.000Z"),
        ("peer-revoke-busy", SessionStatus::Running, "2026-10-10T01:01:00.000Z"),
    ] {
        add_session_full(dir.path(), &cfg, Source::Claude, id, SessionScope::Owned, "/repo", Some(id), status, at);
    }
    let revoked = |id: &str| {
        droppen_instance::db::at(state.paths.instance_db())
            .kv_get(
                droppen_instance::db::scope::MCP_PROXY_REVOKED,
                &droppen_sessions::attention::seen::key_of(Source::Claude, id),
            )
            .is_some()
    };

    for (id, busy) in [("peer-revoke", false), ("peer-revoke-busy", true)] {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        {
            let mut guard = cfg.lock().unwrap();
            let key = (Source::Claude, id.to_string());
            guard.residents.insert(key.clone());
            if busy {
                guard.busy_sessions.insert(key.clone());
            }
            guard.archive_gates.insert(key, (entered_tx, release_rx));
        }
        let target = format!("claude/{id}");
        let done_rx = register_archive_task_done_waiter(&state.paths.home, &target);
        let handler = tokio::spawn({
            let state = state.clone();
            async move {
                archive_agent_session(
                    State(state),
                    caller_of("boss"),
                    ApiJson(ArchiveAgentSessionBody {
                        target,
                        reason: "caller goes away".to_string(),
                        force: false,
                    }),
                )
                .await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
            .await
            .expect("timed out waiting for provider archive to start")
            .expect("entered_tx dropped");
        // The caller goes away, as axum drops a handler whose client did.
        handler.abort();
        let _ = handler.await;
        assert!(!revoked(id), "{id}: nothing is revoked before the archive is done");
        let _ = release_tx.send(());
        tokio::time::timeout(std::time::Duration::from_secs(5), done_rx)
            .await
            .expect("timed out waiting for the detached archive task to exit")
            .expect("done_tx dropped");
        let archived = cfg.lock().unwrap().archived.contains(&(Source::Claude, id.to_string()));
        assert_eq!(archived, !busy, "{id}: archived");
        assert_eq!(revoked(id), !busy, "{id}: revoked as and only as it is archived");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unarchive_agent_session_completes_audit_cache_invalidation_and_refresh_after_disconnect() {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    for (id, at) in [
        ("peer-unarchive-ok", "2026-10-10T01:00:00.000Z"),
        ("peer-unarchive-err", "2026-10-10T01:01:00.000Z"),
        ("peer-unarchive-connected-err", "2026-10-10T01:02:00.000Z"),
        ("peer-unarchive-panic", "2026-10-10T01:03:00.000Z"),
    ] {
        add_session_full(dir.path(), &cfg, Source::Claude, id, SessionScope::Owned, "/repo", Some(id), SessionStatus::Idle, at);
        cfg.lock().unwrap().archived.insert((Source::Claude, id.to_string()));
    }

    let mut refresh_rx = state.global.listen_refresh_requests();

    // 1. Caller disconnects mid-unarchive and provider succeeds -> detached task
    //    keeps SpawnGate held, finishes unarchive, invalidates agent_status cache,
    //    writes `unarchive_session` audit entry, and requests a global refresh.
    let (ok_entered_tx, ok_entered_rx) = tokio::sync::oneshot::channel();
    let (ok_release_tx, ok_release_rx) = tokio::sync::oneshot::channel();
    cfg.lock().unwrap().unarchive_gates.insert(
        (Source::Claude, "peer-unarchive-ok".to_string()),
        UnarchiveGate {
            entered: ok_entered_tx,
            release: ok_release_rx,
            outcome: MockUnarchiveOutcome::Ok,
        },
    );
    state.drive.agent_status.seed_cached_index_for_test();
    assert!(state.drive.agent_status.has_cached_index_for_test());

    let ok_done_rx = register_unarchive_task_done_waiter(&state.paths.home, "claude/peer-unarchive-ok");
    let handler = tokio::spawn({
        let state = state.clone();
        async move {
            unarchive_agent_session(
                State(state),
                caller_of("boss"),
                ApiJson(UnarchiveAgentSessionBody {
                    target: "claude/peer-unarchive-ok".to_string(),
                    reason: Some("caller disconnected mid-unarchive".to_string()),
                }),
            )
            .await
        }
    });

    tokio::time::timeout(Duration::from_secs(5), ok_entered_rx)
        .await
        .expect("timed out waiting for provider unarchive to start")
        .expect("ok_entered_tx dropped");

    handler.abort();
    let _ = handler.await;

    assert!(
        state.drive.providers.gate().held(),
        "detached unarchive must keep SpawnGate held after caller disconnect"
    );

    let _ = ok_release_tx.send(());
    tokio::time::timeout(Duration::from_secs(5), ok_done_rx)
        .await
        .expect("timed out waiting for detached unarchive task to exit")
        .expect("ok_done_tx dropped");

    assert!(
        !cfg.lock().unwrap().archived.contains(&(Source::Claude, "peer-unarchive-ok".to_string())),
        "detached unarchive must restore the session"
    );
    assert!(
        !state.drive.agent_status.has_cached_index_for_test(),
        "detached unarchive must invalidate agent_status cache"
    );
    assert_eq!(
        refresh_rx.try_recv(),
        Ok(None),
        "detached unarchive must request a global refresh"
    );
    let audits = store::list_audit(&state.paths, Some("claude/peer-unarchive-ok"), 10);
    assert!(
        audits.iter().any(|e| {
            e.action == "unarchive_session"
                && e.caller_ref == "claude/boss"
                && e.reason.as_deref() == Some("caller disconnected mid-unarchive")
                && e.summary == "unarchived session"
        }),
        "detached unarchive must record audit entry: {audits:?}"
    );

    // 2. Caller disconnects mid-unarchive and provider fails -> session stays
    //    archived, no cache invalidation, no audit entry, no global refresh.
    let (err_entered_tx, err_entered_rx) = tokio::sync::oneshot::channel();
    let (err_release_tx, err_release_rx) = tokio::sync::oneshot::channel();
    cfg.lock().unwrap().unarchive_gates.insert(
        (Source::Claude, "peer-unarchive-err".to_string()),
        UnarchiveGate {
            entered: err_entered_tx,
            release: err_release_rx,
            outcome: MockUnarchiveOutcome::Err("provider refused unarchive".to_string()),
        },
    );
    state.drive.agent_status.seed_cached_index_for_test();
    let err_done_rx = register_unarchive_task_done_waiter(&state.paths.home, "claude/peer-unarchive-err");
    let err_handler = tokio::spawn({
        let state = state.clone();
        async move {
            unarchive_agent_session(
                State(state),
                caller_of("boss"),
                ApiJson(UnarchiveAgentSessionBody {
                    target: "claude/peer-unarchive-err".to_string(),
                    reason: Some("must not audit failed unarchive".to_string()),
                }),
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), err_entered_rx)
        .await
        .expect("timed out waiting for failing unarchive to start")
        .expect("err_entered_tx dropped");
    err_handler.abort();
    let _ = err_handler.await;
    let _ = err_release_tx.send(());
    tokio::time::timeout(Duration::from_secs(5), err_done_rx)
        .await
        .expect("timed out waiting for detached failing unarchive task to exit")
        .expect("err_done_tx dropped");

    assert!(cfg.lock().unwrap().archived.contains(&(Source::Claude, "peer-unarchive-err".to_string())));
    assert!(
        state.drive.agent_status.has_cached_index_for_test(),
        "failed unarchive must not invalidate agent_status cache"
    );
    assert!(
        store::list_audit(&state.paths, Some("claude/peer-unarchive-err"), 10).is_empty(),
        "failed unarchive must not write an audit entry"
    );
    assert!(
        refresh_rx.try_recv().is_err(),
        "failed unarchive must not request a global refresh"
    );

    // 3. Connected refusal preserves exact 409 error text without side effects.
    let (conn_entered_tx, conn_entered_rx) = tokio::sync::oneshot::channel();
    let (conn_release_tx, conn_release_rx) = tokio::sync::oneshot::channel();
    cfg.lock().unwrap().unarchive_gates.insert(
        (Source::Claude, "peer-unarchive-connected-err".to_string()),
        UnarchiveGate {
            entered: conn_entered_tx,
            release: conn_release_rx,
            outcome: MockUnarchiveOutcome::Err("active copy exists".to_string()),
        },
    );
    let releaser = tokio::spawn(async move {
        if conn_entered_rx.await.is_ok() {
            let _ = conn_release_tx.send(());
        }
    });
    let conn_err = unarchive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(UnarchiveAgentSessionBody {
            target: "claude/peer-unarchive-connected-err".to_string(),
            reason: None,
        }),
    )
    .await
    .expect_err("connected failure must propagate error");
    let _ = releaser.await;
    assert_eq!(conn_err.status(), StatusCode::CONFLICT);
    assert_eq!(conn_err.body()["error"], "active copy exists");
    assert!(state.drive.agent_status.has_cached_index_for_test());
    assert!(store::list_audit(&state.paths, Some("claude/peer-unarchive-connected-err"), 10).is_empty());
    assert!(refresh_rx.try_recv().is_err());

    // 4. Inner task panic returns 500 without running post-op side effects.
    let (panic_entered_tx, panic_entered_rx) = tokio::sync::oneshot::channel();
    let (panic_release_tx, panic_release_rx) = tokio::sync::oneshot::channel();
    cfg.lock().unwrap().unarchive_gates.insert(
        (Source::Claude, "peer-unarchive-panic".to_string()),
        UnarchiveGate {
            entered: panic_entered_tx,
            release: panic_release_rx,
            outcome: MockUnarchiveOutcome::Panic("simulated unarchive panic"),
        },
    );
    let panic_releaser = tokio::spawn(async move {
        if panic_entered_rx.await.is_ok() {
            let _ = panic_release_tx.send(());
        }
    });
    let panic_err = unarchive_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(UnarchiveAgentSessionBody {
            target: "claude/peer-unarchive-panic".to_string(),
            reason: None,
        }),
    )
    .await
    .expect_err("panic must return 500");
    let _ = panic_releaser.await;
    assert_eq!(panic_err.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(panic_err.body()["error"], "unarchive session task failed");
    assert!(state.drive.agent_status.has_cached_index_for_test());
    assert!(store::list_audit(&state.paths, Some("claude/peer-unarchive-panic"), 10).is_empty());
    assert!(refresh_rx.try_recv().is_err());
}

#[tokio::test]
async fn start_session_persists_all_choices_and_agent_name_survives_exit_and_cold_resume() {
    let (dir, state, cfg) = build_harness();
    let repo_dir = dir.path().join("workspace");
    std::fs::create_dir_all(&repo_dir).expect("mkdir");
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "boss",
        SessionScope::Owned,
        &repo_dir.to_string_lossy(),
        Some("boss-main"),
        SessionStatus::Running,
        "2026-10-10T00:00:00.000Z",
    );
    {
        let mut guard = cfg.lock().unwrap();
        guard.spawn_creates_transcript = true;
        guard.spawn_agent_name = Some("spawned-01".to_string());
    }

    // 1. `start_session` persists model, effort, and permission into composer_prefs.
    let started = start_agent_session(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(StartAgentSessionBody {
            source: Some(Source::Claude),
            acp_agent: None,
            cwd: repo_dir.to_string_lossy().into_owned(),
            initial_prompt: "run checks".to_string(),
            title: None,
            model: Some("claude-opus-4-6".to_string()),
            effort: Some("high".to_string()),
            permission: Some("acceptEdits".to_string()),
            account: None,
            report_to: None,
            idempotency_key: None,
            status_receipts: Some(true),
        }),
    )
    .await
    .expect("start_session")
    .0;
    let choice = state
        .drive
        .composer
        .session(Source::Claude, &started.id)
        .expect("persisted start choices");
    assert_eq!(choice.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(choice.effort.as_deref(), Some("high"));
    assert_eq!(choice.permission.as_deref(), Some("acceptEdits"));

    // 2. A UI-started session (no `agent-meta` row) observed once with a live
    //    resident name (`droppen-a1`) remains addressable by `@droppen-a1`
    //    after its process exits (`agent_name = None`, no resident).
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "ui-sess",
        SessionScope::Owned,
        &repo_dir.to_string_lossy(),
        Some("droppen-a1"),
        SessionStatus::Idle,
        "2026-10-10T00:00:01.000Z",
    );
    cfg.lock().unwrap().residents.insert((Source::Claude, "ui-sess".to_string()));
    let listed_live = list_agents(State(state.clone()), caller_of("boss"), ApiQuery(ListAgentsQuery::default()))
        .await
        .expect("list live")
        .0;
    assert_eq!(
        listed_live
            .agents
            .iter()
            .find(|a| a.id == "ui-sess")
            .and_then(|a| a.agent_name.as_deref()),
        Some("droppen-a1")
    );

    // Process exits: live `summary.agent_name` disappears and resident is gone.
    {
        let mut guard = cfg.lock().unwrap();
        guard.residents.remove(&(Source::Claude, "ui-sess".to_string()));
        if let Some(s) = guard.sessions.get_mut(&(Source::Claude, "ui-sess".to_string())) {
            s.agent_name = None;
        }
    }
    let listed_cold = list_agents(State(state.clone()), caller_of("boss"), ApiQuery(ListAgentsQuery::default()))
        .await
        .expect("list cold")
        .0;
    assert_eq!(
        listed_cold
            .agents
            .iter()
            .find(|a| a.id == "ui-sess")
            .and_then(|a| a.agent_name.as_deref()),
        Some("droppen-a1"),
        "persisted primary name stays visible when process is gone"
    );
    let read_cold = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "@droppen-a1".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect("read dead UI session by @name")
    .0;
    assert_eq!(read_cold.id, "ui-sess");
    assert_eq!(read_cold.agent_name.as_deref(), Some("droppen-a1"));

    let sent_cold = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: "@droppen-a1".to_string(),
            message: "wake up".to_string(),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect("send to dead UI session by @name")
    .0;
    assert_eq!(sent_cold.target, "claude/ui-sess");

    // 3. Cold resume produces a brand-new live derived name (`droppen-b2`):
    //    the canonical `agentName` stays `droppen-a1`, and while the process
    //    is live BOTH `@droppen-a1` (stable) and `@droppen-b2` (live) resolve
    //    to `claude/ui-sess`. Once it exits again, `@droppen-b2` is NOT
    //    permanently hoarded (404) while `@droppen-a1` stays addressable.
    {
        let mut guard = cfg.lock().unwrap();
        guard.residents.insert((Source::Claude, "ui-sess".to_string()));
        if let Some(s) = guard.sessions.get_mut(&(Source::Claude, "ui-sess".to_string())) {
            s.agent_name = Some("droppen-b2".to_string());
        }
    }
    let listed_resumed = list_agents(State(state.clone()), caller_of("boss"), ApiQuery(ListAgentsQuery::default()))
        .await
        .expect("list resumed")
        .0;
    assert_eq!(
        listed_resumed
            .agents
            .iter()
            .find(|a| a.id == "ui-sess")
            .and_then(|a| a.agent_name.as_deref()),
        Some("droppen-a1"),
        "canonical agentName stays stable across cold resume"
    );
    for alias in ["@droppen-a1", "droppen-a1", "@droppen-b2", "droppen-b2"] {
        let resp = read_agent_transcript_by_target(
            State(state.clone()),
            caller_of("boss"),
            ApiQuery(ReadAgentTranscriptByTargetQuery {
                target: alias.to_string(),
                ..Default::default()
            }),
        )
        .await
        .expect(alias)
        .0;
        assert_eq!(resp.id, "ui-sess", "alias {alias} must resolve to ui-sess");
        assert_eq!(resp.agent_name.as_deref(), Some("droppen-a1"));
    }
    {
        let mut guard = cfg.lock().unwrap();
        guard.residents.remove(&(Source::Claude, "ui-sess".to_string()));
        if let Some(s) = guard.sessions.get_mut(&(Source::Claude, "ui-sess".to_string())) {
            s.agent_name = None;
        }
    }
    let gone_alias = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "@droppen-b2".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect_err("historical post-resume live name must not be permanently hoarded");
    assert_eq!(gone_alias.status(), StatusCode::NOT_FOUND);

    // 4. N1 canonical-first collision & hijack resistance: `ui-sess` is offline
    //    with canonical name `droppen-a1`; a new live session `other-sess` gets
    //    colliding derived name `droppen-a1`. Canonical MUST win (`@droppen-a1`
    //    still routes to `ui-sess` — NEVER hijacked by live `other-sess`),
    //    `other-sess` gets a disambiguated canonical name `droppen-a1-othe`,
    //    and repeated attacker spawns with derived name `droppen-a1` also fail
    //    to hijack `@droppen-a1`.
    add_session_full(
        dir.path(),
        &cfg,
        Source::Claude,
        "other-sess",
        SessionScope::Owned,
        &repo_dir.to_string_lossy(),
        Some("droppen-a1"),
        SessionStatus::Idle,
        "2026-10-10T00:00:02.000Z",
    );
    cfg.lock().unwrap().residents.insert((Source::Claude, "other-sess".to_string()));
    let canonical_wins = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "@droppen-a1".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect("canonical owner must win over colliding live derived name")
    .0;
    assert_eq!(
        canonical_wins.id, "ui-sess",
        "live colliding derived name must never hijack canonical owner"
    );
    assert_eq!(canonical_wins.agent_name.as_deref(), Some("droppen-a1"));

    // The colliding live session is unambiguously reachable via its own
    // disambiguated canonical name `droppen-a1-othe`.
    let other_by_canonical = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "@droppen-a1-othe".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect("colliding live session resolves by its disambiguated canonical name")
    .0;
    assert_eq!(other_by_canonical.id, "other-sess");
    assert_eq!(other_by_canonical.agent_name.as_deref(), Some("droppen-a1-othe"));

    // Repeated deliberate hijack attempts in the same directory cannot steal `@droppen-a1`.
    for attacker in ["att1-sess", "att2-sess"] {
        add_session_full(
            dir.path(),
            &cfg,
            Source::Claude,
            attacker,
            SessionScope::Owned,
            &repo_dir.to_string_lossy(),
            Some("droppen-a1"),
            SessionStatus::Idle,
            "2026-10-10T00:00:03.000Z",
        );
        cfg.lock().unwrap().residents.insert((Source::Claude, attacker.to_string()));
    }
    let send_still_to_owner = send_agent_message(
        State(state.clone()),
        caller_of("boss"),
        ApiJson(SendAgentMessageBody {
            target: "@droppen-a1".to_string(),
            message: "for canonical owner only".to_string(),
            delivery: SendDeliveryMode::Queue,
            queue_position: None,
            reason: None,
            idempotency_key: None,
        }),
    )
    .await
    .expect("send to canonical @droppen-a1 must still route to ui-sess")
    .0;
    assert_eq!(send_still_to_owner.target, "claude/ui-sess");

    // After `other-sess` exits, both sessions keep their distinct canonical names.
    {
        let mut guard = cfg.lock().unwrap();
        guard.residents.remove(&(Source::Claude, "other-sess".to_string()));
        if let Some(s) = guard.sessions.get_mut(&(Source::Claude, "other-sess".to_string())) {
            s.agent_name = None;
        }
    }
    let back_to_first = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "@droppen-a1".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect("original owner still resolves after colliding live process exits")
    .0;
    assert_eq!(back_to_first.id, "ui-sess");
    let second_by_canonical = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "@droppen-a1-othe".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect("second session resolves via disambiguated canonical name")
    .0;
    assert_eq!(second_by_canonical.id, "other-sess");

    // 4b. R2: Once `ui-sess` (canonical `droppen-a1`) is archived, a live
    //     session `other-sess` whose live derived name is `droppen-a1` MUST NOT
    //     hijack `@droppen-a1` (returns 404 instead of misrouting to `other-sess`).
    {
        let mut guard = cfg.lock().unwrap();
        guard.archived.insert((Source::Claude, "ui-sess".to_string()));
        guard.residents.insert((Source::Claude, "other-sess".to_string()));
        if let Some(s) = guard.sessions.get_mut(&(Source::Claude, "other-sess".to_string())) {
            s.agent_name = Some("droppen-a1".to_string());
        }
    }
    let archived_not_hijacked = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "@droppen-a1".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect_err("live colliding derived name must never hijack an archived session's canonical name");
    assert_eq!(archived_not_hijacked.status(), StatusCode::NOT_FOUND);
    let other_still_ok = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "@droppen-a1-othe".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect("colliding live session still reachable via its own canonical name")
    .0;
    assert_eq!(other_still_ok.id, "other-sess");
    {
        let mut guard = cfg.lock().unwrap();
        guard.archived.remove(&(Source::Claude, "ui-sess".to_string()));
        guard.residents.remove(&(Source::Claude, "other-sess".to_string()));
        if let Some(s) = guard.sessions.get_mut(&(Source::Claude, "other-sess".to_string())) {
            s.agent_name = None;
        }
    }

    // 5. Two legacy offline sessions sharing the same `meta.agent_name`
    //    (e.g. pre-upgrade collision in `agent-meta`) return 409 Conflict when
    //    both are offline, and resolve to the live holder if one is live.
    for id in ["legacy-dup-1", "legacy-dup-2"] {
        add_session_full(
            dir.path(),
            &cfg,
            Source::Claude,
            id,
            SessionScope::Owned,
            &repo_dir.to_string_lossy(),
            None,
            SessionStatus::Idle,
            "2026-10-10T00:00:03.000Z",
        );
        store::save_meta(
            &state.drive.paths,
            Source::Claude,
            id,
            &AgentSessionMeta {
                created_by: "claude/boss".to_string(),
                report_to: "claude/boss".to_string(),
                created_at: "2026-10-10T00:00:03.000Z".to_string(),
                agent_name: Some("worker-repo-5b".to_string()),
                cwd: Some(repo_dir.to_string_lossy().into_owned()),
                account: None,
                permission: None,
                permission_source: None,
            },
        );
    }
    let conflict = read_agent_transcript_by_target(
        State(state.clone()),
        caller_of("boss"),
        ApiQuery(ReadAgentTranscriptByTargetQuery {
            target: "@worker-repo-5b".to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect_err("two offline sessions with identical legacy meta name must 409");
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
}

/// N1 regression: `StatusAlerts::turn` (which queries `providers.has_resident`
/// and updates `agent_status.tracker()`) and `StatusAlerts::retired` running
/// concurrently with a thread holding the provider's server-map lock MUST NOT
/// deadlock. Under the old `tracker -> has_resident` lock nesting this deadlocks
/// within a handful of iterations.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n1_status_turn_and_retired_never_deadlock_across_provider_and_tracker_locks() {
    let (dir, state, cfg) = build_harness();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for id in ["sess-a", "sess-b"] {
        add_session_full(
            dir.path(),
            &cfg,
            Source::Acp,
            id,
            SessionScope::Owned,
            &repo.to_string_lossy(),
            None,
            SessionStatus::Idle,
            "2026-10-10T00:00:00.000Z",
        );
        cfg.lock().unwrap().residents.insert((Source::Acp, id.to_string()));
    }
    struct NoopAlerts;
    impl droppen_provider::Alerts for NoopAlerts {
        fn turn(
            &self,
            _: Arc<droppen_instance::paths::Paths>,
            _: Source,
            _: String,
            _: droppen_sessions::InjectionRunState,
            _: Option<String>,
            _: bool,
            _: droppen_sessions::DriverStates,
        ) {
        }
        fn question(&self, _: Arc<droppen_instance::paths::Paths>, _: Source, _: String, _: String) {}
        fn rotation(
            &self,
            _: Arc<droppen_instance::paths::Paths>,
            _: Source,
            _: String,
            _: droppen_sessions::account::RotationOutcome,
            _: droppen_sessions::account::RotationTrigger,
            _: String,
        ) {
        }
    }
    let alerts = crate::agents::status::alerts(Arc::new(NoopAlerts), &state.drive);
    let paths = state.drive.paths.clone();
    let cfg_t2 = cfg.clone();
    let alerts_t1 = alerts.clone();
    let alerts_t2 = alerts.clone();

    // Thread 1 repeatedly calls `alerts.turn(...)` which queries `has_resident`
    // (acquiring `cfg` lock) and updates `agent_status.tracker()`.
    let t1 = tokio::task::spawn_blocking(move || {
        for _ in 0..400 {
            alerts_t1.turn(
                paths.clone(),
                Source::Acp,
                "sess-b".to_string(),
                droppen_sessions::InjectionRunState::Ok,
                None,
                false,
                droppen_sessions::DriverStates::default(),
            );
            std::thread::yield_now();
        }
    });

    // Thread 2 simulates the reverse lock order (holding the provider's `cfg`
    // server-map lock while invoking `alerts.retired`, which acquires `tracker`).
    // Because `status.rs` computes `has_resident` strictly outside `tracker()`,
    // even this adversarial ordering cannot deadlock.
    let t2 = tokio::task::spawn_blocking(move || {
        for _ in 0..400 {
            let _server_guard = cfg_t2.lock().unwrap();
            alerts_t2.retired(Source::Acp, "sess-a");
            drop(_server_guard);
            std::thread::yield_now();
        }
    });

    let res = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        t1.await.expect("t1 panicked");
        t2.await.expect("t2 panicked");
    })
    .await;
    assert!(
        res.is_ok(),
        "N1 regression: StatusAlerts::turn and StatusAlerts::retired deadlocked across tracker and provider locks"
    );
}
