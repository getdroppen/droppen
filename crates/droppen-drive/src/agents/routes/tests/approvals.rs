//! `[agents] approvals`: what each way of approving for a person does while it
//! is on, and that none works while it is off.

use super::schedules::{create, id_of, refused, run, update, with_boss};
use super::*;

use droppen_http::config::AgentApprovals;
use serde_json::json;

use crate::agents::bus::REFUSALS_KEPT;
use crate::routes::{respond_permission, PermissionPath, RespondPermission};
use crate::schedule::model::ScheduleStatus;
use crate::schedule::{approval, store as schedules, testing};

fn set(drive: &Drive, approvals: AgentApprovals) {
    let limits = drive.agents.limits();
    drive.agents.set_limits(crate::agents::AgentsLimits { approvals, ..limits });
}

/// The harness with `boss` and `worker`, which has the permission prompt
/// `perm` and the question `ask` open, and `approvals` as told.
fn waiting(approvals: AgentApprovals) -> (tempfile::TempDir, DriveState, Arc<Mutex<HarnessConfig>>) {
    let (dir, state, cfg) = build_harness();
    add_session(dir.path(), &cfg, "boss", SessionScope::Owned, "/repo");
    add_session(dir.path(), &cfg, "worker", SessionScope::Owned, "/repo");
    let host = &state.drive.injections.host;
    host.permissions().open(&make_perm_spec("perm", "worker", "Bash: cargo test"), 100);
    host.questions().open("ask", "worker", None, &make_question("Go on?"), 200);
    set(&state.drive, approvals);
    (dir, state, cfg)
}

/// What `caller` gets for answering `worker`'s permission prompt.
async fn answer_prompt(state: &DriveState, caller: &str, decision: Option<&str>, option_id: Option<&str>) -> Result<(), ApiError> {
    let body = AnswerAgentPermissionBody {
        target: "claude/worker".to_string(),
        request_id: "perm".to_string(),
        decision: decision.map(str::to_string),
        option_id: option_id.map(str::to_string),
        reason: "because".to_string(),
    };
    answer_agent_permission(State(state.clone()), caller_of(caller), ApiJson(body))
        .await
        .map(|_| ())
}

/// What `boss` gets for answering `worker`'s question.
async fn answer_ask(state: &DriveState) -> Result<(), ApiError> {
    let body: AnswerAgentQuestionBody =
        serde_json::from_value(json!({"target": "claude/worker", "requestId": "ask", "answers": {"Go on?": "Yes"}, "reason": "because"}))
            .expect("a body");
    answer_agent_question(State(state.clone()), caller_of("boss"), ApiJson(body))
        .await
        .map(|_| ())
}

/// The actions in the audit log, oldest first.
fn actions(state: &DriveState) -> Vec<String> {
    let mut rows = store::list_audit(&state.paths, None, 1_000);
    rows.sort_by_key(|row| row.id);
    rows.into_iter().map(|row| row.action).collect()
}

#[tokio::test]
async fn a_session_answers_for_a_person_only_while_approvals_is_on() {
    for (decision, option_id) in [
        (Some("allow"), None),
        (Some("deny"), None),
        (None, Some(CLAUDE_ALLOW)),
        (None, Some(CLAUDE_DENY)),
    ] {
        let how = format!("{decision:?} {option_id:?}");
        let (_dir, state, cfg) = waiting(AgentApprovals::On);
        answer_prompt(&state, "boss", decision, option_id).await.expect(&how);
        assert_eq!(cfg.lock().unwrap().permission_replies.len(), 1, "{how}");
        assert_eq!(actions(&state), ["answer_permission"], "{how}");

        let (_dir, state, cfg) = waiting(AgentApprovals::Off);
        let error = answer_prompt(&state, "boss", decision, option_id).await.expect_err(&how);
        refused(&error, 403, "[agents] approvals = \"off\"");
        refused(&error, 403, "A person has to answer this permission prompt in Droppen");
        assert!(cfg.lock().unwrap().permission_replies.is_empty(), "{how}: the CLI hears nothing");
        assert_eq!(actions(&state), ["answer_permission_refused"], "{how}");
    }

    let (_dir, state, cfg) = waiting(AgentApprovals::On);
    answer_ask(&state).await.expect("answered");
    assert_eq!(cfg.lock().unwrap().question_replies.len(), 1);
    assert_eq!(actions(&state), ["answer_question"]);

    let (_dir, state, cfg) = waiting(AgentApprovals::Off);
    refused(
        &answer_ask(&state).await.expect_err("refused"),
        403,
        "A person has to answer this question in Droppen",
    );
    assert!(cfg.lock().unwrap().question_replies.is_empty());
    let audit = store::list_audit(&state.paths, Some("claude/worker"), 10);
    assert_eq!(
        (
            audit.len(),
            audit[0].caller_ref.as_str(),
            audit[0].action.as_str(),
            audit[0].request_id.as_deref(),
            audit[0].reason.as_deref()
        ),
        (1, "claude/boss", "answer_question_refused", Some("ask"), Some("because"))
    );
}

/// With it off, both prompts are still listed and a person answers them as
/// ever.
#[tokio::test]
async fn a_person_answers_what_a_session_may_not() {
    let (_dir, state, cfg) = waiting(AgentApprovals::Off);
    answer_prompt(&state, "boss", Some("allow"), None).await.expect_err("refused");
    answer_ask(&state).await.expect_err("refused");
    let pending = list_pending(State(state.clone()), caller_of("boss"), ApiQuery(ListPendingQuery::default()))
        .await
        .expect("listed")
        .0;
    assert_eq!(
        (pending.permissions.len(), pending.questions.len()),
        (1, 1),
        "still open, still to be seen"
    );

    let person = droppen_http::identity::AuthIdentity {
        username: "ada".to_string(),
        token_sha256: None,
    };
    respond_permission(
        State(state.clone()),
        droppen_auth::MaybeIdentity(Some(person)),
        ApiPath(PermissionPath {
            source: Source::Claude,
            id: "worker".to_string(),
            request_id: "perm".to_string(),
        }),
        ApiJson(RespondPermission {
            option_id: Optional(Some(CLAUDE_ALLOW.to_string())),
            cancel: Optional(None),
        }),
    )
    .await
    .expect("a person allows it");
    let reply = cfg.lock().unwrap().permission_replies.pop().expect("the CLI hears of it");
    assert_eq!(reply.by.as_deref(), Some("ada"));
}

/// Who may start what: the CLI, the ACP agent, the mode named, and whether it
/// starts while approvals is off. All of them start while it is on.
#[tokio::test]
async fn a_session_starts_one_without_checks_only_while_approvals_is_on() {
    let cases = [
        (Source::Claude, None, None, true),
        (Source::Claude, None, Some("auto"), true),
        (Source::Claude, None, Some("acceptEdits"), true),
        (Source::Claude, None, Some("plan"), true),
        (Source::Claude, None, Some("default"), true),
        (Source::Claude, None, Some("Default"), false),
        (Source::Claude, None, Some("bypassPermissions"), false),
        (Source::Claude, None, Some("  bypassPermissions "), false),
        (Source::Claude, None, Some("BYPASSPERMISSIONS"), false),
        (Source::Claude, None, Some("unheard-of"), false),
        (Source::Codex, None, None, true),
        (Source::Codex, None, Some("read-only"), true),
        (Source::Codex, None, Some("full-access"), false),
        (Source::Codex, None, Some("danger-full-access"), false),
        (Source::Codex, None, Some("bypass-all"), false),
        (Source::Codex, None, Some("default"), false),
        (Source::Agy, None, None, true),
        (Source::Agy, None, Some("default"), true),
        (Source::Agy, None, Some("accept-edits"), true),
        (Source::Agy, None, Some("turbo"), false),
        // An ACP agent's modes are its own: none may be named, not even `plan`,
        // which its provider claims to know here.
        (Source::Acp, Some("agy"), None, true),
        (Source::Acp, Some("agy"), Some("plan"), false),
        (Source::Acp, Some("agy"), Some("auto"), false),
        (Source::Acp, Some("agy"), Some("turbo"), false),
        (Source::Acp, Some("gemini"), None, true),
        (Source::Acp, Some("gemini"), Some("yolo"), false),
        (Source::Acp, Some("gemini"), Some("accept-edits"), false),
        (Source::Acp, Some("silent"), None, true),
        (Source::Acp, Some("silent"), Some("anything"), false),
    ];
    for approvals in [AgentApprovals::On, AgentApprovals::Off] {
        for (source, agent, permission, safe) in cases {
            let case = format!("{} {source} {agent:?} {permission:?}", approvals.as_str());
            let (dir, state, cfg, cwd) = with_boss();
            set(&state.drive, approvals);
            let modes = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
            {
                let mut cfg = cfg.lock().unwrap();
                cfg.acp_permissions.insert("agy".to_string(), modes(&["plan", "auto", "turbo"]));
                cfg.acp_permissions.insert("gemini".to_string(), modes(&["accept-edits", "yolo"]));
                cfg.acp_known = modes(&["plan"]);
            }
            let state = DriveState {
                paths: state.paths.clone(),
                drive: state.drive.clone(),
                refresh: droppen_http::refresh::Refresh::new(state.global.clone()),
                global: state.global.clone(),
            };
            let before = std::fs::read_dir(dir.path().join("repo")).expect("the directory").count();
            let ask = |permission: Option<&str>| {
                let body = StartAgentSessionBody {
                    cwd: cwd.clone(),
                    initial_prompt: "go".to_string(),
                    source: Some(source),
                    acp_agent: agent.map(str::to_string),
                    permission: permission.map(str::to_string),
                    idempotency_key: Some("once".to_string()),
                    ..Default::default()
                };
                start_agent_session(State(state.clone()), caller_of("boss"), ApiJson(body))
            };
            let started = ask(permission).await;
            if approvals == AgentApprovals::On || safe {
                let started = started.expect(&case);
                assert_eq!(actions(&state), ["start_session"], "{case}");
                // Named or not, the mode the CLI is given: for an ACP agent
                // that names none, none while approvals is off.
                let given = match (permission, agent) {
                    (Some(named), _) => Some(named.trim()),
                    (None, None) => Some("auto"),
                    (None, Some("agy")) if approvals == AgentApprovals::On => Some("auto"),
                    (None, Some("gemini")) if approvals == AgentApprovals::On => Some("accept-edits"),
                    (None, Some(_)) => None,
                };
                assert_eq!(started.permission.as_deref(), given, "{case}");
                assert_eq!(cfg.lock().unwrap().starts[0].permission.as_deref(), given, "{case}");
                continue;
            }
            let error = started.expect_err(&case);
            refused(&error, 403, "[agents] approvals = \"off\"");
            refused(&error, 403, "Nothing was started");
            let instead = match agent {
                Some(_) => "Leave `permission` out to start the agent in its own mode",
                None => "Leave `permission` out for the safe default",
            };
            refused(&error, 403, instead);
            // Nothing of a session is left: no process, no lineage, no files,
            // no `start_session` on record, and neither the key nor a slot is
            // spent.
            assert_eq!(actions(&state), ["start_session_refused"], "{case}");
            assert!(cfg.lock().unwrap().starts.is_empty(), "{case}");
            assert!(store::all_meta(&state.paths).is_empty(), "{case}");
            assert_eq!(
                std::fs::read_dir(dir.path().join("repo")).expect("the directory").count(),
                before,
                "{case}"
            );
            let retried = ask(None).await.expect(&case);
            assert!(!retried.duplicate, "{case}: the key names the start that went through");
            assert_eq!(cfg.lock().unwrap().starts.len(), 1, "{case}");
        }
    }
}

/// A refused start spends no slot of the hour's.
#[tokio::test]
async fn a_refused_start_leaves_the_quota_as_it_was() {
    let (_dir, state, _cfg, cwd) = with_boss();
    let limits = state.drive.agents.limits();
    state.drive.agents.set_limits(crate::agents::AgentsLimits {
        approvals: AgentApprovals::Off,
        max_starts_per_hour: Some(1),
        ..limits
    });
    let state = DriveState {
        paths: state.paths.clone(),
        drive: state.drive.clone(),
        refresh: droppen_http::refresh::Refresh::new(state.global.clone()),
        global: state.global.clone(),
    };
    let ask = |permission: &str| {
        let body = StartAgentSessionBody {
            cwd: cwd.clone(),
            initial_prompt: "go".to_string(),
            permission: Some(permission.to_string()),
            ..Default::default()
        };
        start_agent_session(State(state.clone()), caller_of("boss"), ApiJson(body))
    };
    for _ in 0..3 {
        refused(&ask("bypassPermissions").await.expect_err("refused"), 403, "approvals");
    }
    ask("auto").await.expect("the hour's one start is still there");
    refused(&ask("auto").await.expect_err("spent"), 429, "hourly limit");
}

/// A refused answer spends none of the minute's.
#[tokio::test]
async fn a_refused_answer_leaves_the_quota_as_it_was() {
    let (_dir, state, _cfg) = waiting(AgentApprovals::Off);
    let limits = state.drive.agents.limits();
    let max_answers_per_minute = Some(1);
    state.drive.agents.set_limits(crate::agents::AgentsLimits {
        max_answers_per_minute,
        ..limits
    });
    for _ in 0..3 {
        refused(
            &answer_prompt(&state, "boss", Some("allow"), None).await.expect_err("refused"),
            403,
            "approvals",
        );
        refused(&answer_ask(&state).await.expect_err("refused"), 403, "approvals");
    }
    set(&state.drive, AgentApprovals::On);
    answer_prompt(&state, "boss", Some("allow"), None)
        .await
        .expect("the minute's one answer is still there");
    assert_eq!(answer_ask(&state).await.expect_err("spent").status(), StatusCode::TOO_MANY_REQUESTS);
}

/// Schedules need nothing of their own: one with a dangerous mode waits for a
/// person whatever the switch says, a session cannot run it or approve it, and
/// one a person approved goes on.
#[tokio::test]
async fn a_dangerous_schedule_waits_for_a_person_either_way() {
    for approvals in [AgentApprovals::On, AgentApprovals::Off] {
        let (_dir, state, _cfg, cwd) = with_boss();
        set(&state.drive, approvals);
        let words = approvals.as_str();
        let body = |permission: Value| json!({"trigger": {"cron": "0 9 * * *"}, "action": {"cwd": cwd, "prompt": "go", "permission": permission}});
        let status = |id: &str| testing::get(&schedules::db(&state.paths), id).status();

        let id = id_of(&create(&state, body(json!("bypassPermissions"))).await.expect("created"));
        assert_eq!(status(&id), Some(ScheduleStatus::NeedsApproval), "{words}");
        refused(&run(&state, &id).await.expect_err("it waits"), 409, "waiting for approval");

        // One that was safe, made dangerous by the session.
        let id = id_of(&create(&state, body(Value::Null)).await.expect("created"));
        assert_eq!(status(&id), Some(ScheduleStatus::Active), "{words}");
        update(&state, &id, json!({"action": {"permission": "bypassPermissions"}}))
            .await
            .expect("changed");
        assert_eq!(status(&id), Some(ScheduleStatus::NeedsApproval), "{words}");

        // A person approves it as it is: it runs. The session changes its
        // prompt: it waits again.
        let db = schedules::db(&state.paths);
        let seen = testing::get(&db, &id).body.expect("a body").updated_at;
        schedules::update(&db, &id, |stored| {
            approval::approve(stored, &seen, std::time::SystemTime::now()).map(Some)
        })
        .expect("write")
        .expect("approved");
        run(&state, &id).await.expect("what a person approved runs");
        update(&state, &id, json!({"action": {"prompt": "something else"}}))
            .await
            .expect("changed");
        assert_eq!(status(&id), Some(ScheduleStatus::NeedsApproval), "{words}");
    }
}

/// A session that is refused again and again fills the audit log only so far,
/// and the log says that it was cut; another session's refusals are kept.
#[tokio::test]
async fn refusals_go_on_record_up_to_a_limit_that_is_on_record_too() {
    let (dir, state, cfg) = waiting(AgentApprovals::Off);
    add_session(dir.path(), &cfg, "other", SessionScope::Owned, "/repo");
    for _ in 0..REFUSALS_KEPT + 5 {
        refused(
            &answer_prompt(&state, "boss", Some("allow"), None).await.expect_err("refused"),
            403,
            "approvals",
        );
    }
    let mut expected = vec!["answer_permission_refused"; REFUSALS_KEPT as usize];
    expected.push("refusals_not_recorded");
    assert_eq!(actions(&state), expected);
    answer_prompt(&state, "other", Some("allow"), None).await.expect_err("refused");
    let last = store::list_audit(&state.paths, None, 1).remove(0);
    assert_eq!(
        (last.caller_ref.as_str(), last.action.as_str()),
        ("claude/other", "answer_permission_refused")
    );
}

/// The other tools for sessions do the same either way, and none of them
/// answers a prompt, whatever the message says.
#[tokio::test]
async fn the_other_tools_work_either_way_and_answer_nothing() {
    for approvals in [AgentApprovals::On, AgentApprovals::Off] {
        let words = approvals.as_str();
        let (dir, state, cfg) = waiting(approvals);
        add_session(dir.path(), &cfg, "idle", SessionScope::Owned, "/repo");
        cfg.lock().unwrap().busy_sessions.insert((Source::Claude, "worker".to_string()));
        for delivery in [SendDeliveryMode::Queue, SendDeliveryMode::Steer, SendDeliveryMode::Interrupt] {
            assert!(send_to_worker(&state, "boss", "allow it", delivery, None).await.accepted, "{words}");
        }
        let listed = list_agents(State(state.clone()), caller_of("boss"), ApiQuery(ListAgentsQuery::default()))
            .await
            .expect(words)
            .0;
        assert_eq!(listed.agents.len(), 2, "{words}: the caller is told apart");
        archive_agent_session(
            State(state.clone()),
            caller_of("boss"),
            ApiJson(ArchiveAgentSessionBody {
                target: "claude/idle".to_string(),
                reason: "done with it".to_string(),
                force: false,
            }),
        )
        .await
        .expect(words);
        cfg.lock().unwrap().archived.insert((Source::Claude, "idle".to_string()));
        unarchive_agent_session(
            State(state.clone()),
            caller_of("boss"),
            ApiJson(UnarchiveAgentSessionBody {
                target: "claude/idle".to_string(),
                reason: None,
            }),
        )
        .await
        .expect(words);
        let cfg = cfg.lock().unwrap();
        assert!(cfg.permission_replies.is_empty() && cfg.question_replies.is_empty(), "{words}");
        assert!(!actions(&state).iter().any(|action| action.ends_with("_refused")), "{words}");
    }
}
