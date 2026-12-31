//! Tool catalog for `droppen mcp-agents`.
//!
//! [`tool_definitions`] builds the cross-session agent bus tool list, and
//! [`listed_tools`] appends any schedule tools returned by [`schedules::tools`].

use serde_json::json;

use droppen_http::config::AgentSchedules;

use super::{schedules, ToolDef, READ_ONLY_ANNOTATIONS};

/// Every tool a session is offered.
pub(super) fn listed_tools(offered: AgentSchedules) -> Vec<ToolDef> {
    let mut tools = tool_definitions();
    tools.extend(schedules::tools(offered));
    tools
}

/// The tools for other sessions.
pub(super) fn tool_definitions() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "list_agents",
            description: "List AI agent sessions (Claude Code, Codex, and ACP agents) on this Droppen instance with pagination, lineage, and live blocking state (pendingPermission, pendingQuestion, needsUser, waitingSince).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "cwd": { "type": "string", "description": "Optional working directory prefix filter." },
                    "source": { "type": "string", "enum": ["claude", "codex", "acp"], "description": "Optional provider filter." },
                    "activeOnly": { "type": "boolean", "description": "Only return currently active/running sessions." },
                    "needsUser": { "type": "boolean", "description": "Filter by whether the session has a pending permission or question." },
                    "createdBy": { "type": "string", "description": "Optional filter by spawning session ref ('<source>/<id>' or 'self')." },
                    "updatedSince": { "type": "string", "description": "Optional ISO-8601 / RFC-3339 lower bound on updatedAt." },
                    "activity": { "type": "string", "enum": ["working", "queued", "background", "idle"], "description": "Optional activity filter." },
                    "includeExternal": { "type": "boolean", "description": "Include read-only external (non-chat) sessions started outside Droppen (default false)." },
                    "includeArchived": { "type": "boolean", "description": "Include archived sessions (marked with archived: true; default false)." },
                    "offset": { "type": "integer", "minimum": 0, "description": "Pagination offset (default 0)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum number of sessions to return (default 50, max 200)." }
                }
            }),
            annotations: Some(READ_ONLY_ANNOTATIONS),
        },
        ToolDef {
            name: "send_message",
            description: "Send a cross-session message to another owned Droppen agent session (Claude Code, Codex, or ACP). Supports delivery modes 'queue' (default), 'steer' (inject into an in-flight turn on Claude Code, Codex, or Antigravity from agy 1.6.7; messages the turn cannot take, and every message on other ACP agents, stay 'queued' with steerNote), and 'interrupt' (stop the active turn and run this message next). A message that has to wait goes to the head or the tail of the target's queue as queuePosition says: 'tail' by default for 'queue', 'head' by default for 'steer' and 'interrupt', so a correction never runs after a backlog it supersedes. With 'interrupt' the message is queued and the active turn stopped in one step, so it runs before anything queued earlier. Returns deliveryStatus ('delivered' | 'steered' | 'queued'), qid, hop (how many agent messages in a row led here with no person in between, for the record only: there is no hop limit), and when queued the 1-based queuePosition it landed at (in read_session's queuedMessages order) and queueEnd ('head' | 'tail'); steer and interrupt actions are audited. Messages to one target are rate limited to six a minute per sender; past that the send is refused with 429 until the minute moves on.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "message"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref (e.g. 'claude/<id>', 'acp/<id>', 'codex/<id>') or unique Claude agentName / @agentName." },
                    "message": { "type": "string", "description": "Plain-text message to send (max 16 KiB)." },
                    "delivery": { "type": "string", "enum": ["queue", "steer", "interrupt"], "description": "Delivery mode when the target is busy: 'queue' (default), 'steer' (ahead of in-flight turn when supported), or 'interrupt' (stop the active turn; the message runs next)." },
                    "queuePosition": { "type": "string", "enum": ["head", "tail"], "description": "Where the message waits in the target's queue if it cannot run at once: 'head' (next, ahead of every message still waiting; behind one already steered into the CLI) or 'tail' (after them). Defaults to 'tail' for delivery 'queue' and 'head' for 'steer' and 'interrupt'. With 'steer' it is where the message waits if steering is refused (ACP agents other than Antigravity always queue). While the target's process is still starting, 'head' can go ahead of the message that started it, if the CLI has not taken that message yet." },
                    "reason": { "type": "string", "description": "Optional reason recorded in the audit log (recommended for 'steer' and 'interrupt', max 1000 chars)." },
                    "idempotencyKey": { "type": "string", "description": "Optional key for this send, minted for you when omitted, empty or blank; null is refused, so leave the field out instead. A send whose answer never came names its key in the error: send_message again from this session with that key, the same target and the same message, and you get what became of the first, which it waits for if it is still under way, and nothing is delivered twice. That holds while the first is under way and for an hour after it went through on the server, not after you saw its error, on the same run of the server: later, or once the server has restarted, the send may be delivered again. A send that was refused can be made again under its key." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "cancel_queued_message",
            description: "Withdraw an unsteered queued message on another owned session before it starts running. Use the qid returned by send_message or listed in read_session's queuedMessages; returns 404 if already started and 409 if already steered.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "qid"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref (e.g. 'claude/<id>', 'acp/<id>', 'codex/<id>') or unique Claude agentName / @agentName." },
                    "qid": { "type": "string", "description": "Queue identifier returned by send_message or read_session." },
                    "reason": { "type": "string", "description": "Optional explanation recorded in the audit log (max 1000 chars)." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "read_session",
            description: "Read recent trimmed transcript messages, queuedMessages, and live status (including pending permission/question status and lineage) from another Droppen agent session (including read-only external sessions).",
            input_schema: json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref (e.g. 'claude/<id>', 'acp/<id>', 'codex/<id>') or unique Claude agentName / @agentName." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 30, "description": "Maximum recent messages to return (default 10)." },
                    "includeTools": { "type": "boolean", "description": "Include compact one-line tool call summaries (default false)." }
                }
            }),
            annotations: Some(READ_ONLY_ANNOTATIONS),
        },
        ToolDef {
            name: "start_session",
            description: "Start a new Droppen-managed AI session in an existing directory with full New Session options (source/provider, acpAgent, title, model, effort, permission mode including dangerous modes when passed explicitly). Omitted model/effort fall back to Droppen's UI composer defaults for CLI providers; an ACP agent's model, effort and permission mode must be ones it offers (a refusal names what it does offer), and omitted ones are the agent's own defaults. The answer's model and effort are what the session runs on: with choiceConfirmed true, both as the session itself reported them (an ACP session once its first message set them, a Codex session's first turn); with modelConfirmed true, the model at least (also a Claude Code process naming its model: its effort is the one it was started with, else its account's, and none for a model that takes none); otherwise, what it was started with, which it may still refuse or move away from. Omitted permission defaults to the provider's non-dangerous 'auto' mode (never inheriting stored UI defaults, dangerous or otherwise). Initial prompt is wrapped with agent lineage provenance (including account, permission and permission-source) and audited. Pick the Claude Code / Codex account (login profile, e.g. an API gateway) with 'account'; list_accounts names them. 'statusReceipts': false turns off the automatic status receipts Droppen sends reportTo about the new session.",
            input_schema: json!({
                "type": "object",
                "required": ["cwd", "initialPrompt"],
                "properties": {
                    "cwd": { "type": "string", "description": "Existing working directory inside home (must not be the chats directory)." },
                    "initialPrompt": { "type": "string", "description": "First prompt for the new session (1..=16 KiB)." },
                    "statusReceipts": { "type": "boolean", "description": "Whether Droppen sends the reportTo session automatic status receipts (turn_end, error, exit, waiting) for this session (default true): <cross-session-message from=\"droppen\" kind=\"status\"> messages from Droppen, not from the session, laid out as subscribe_status describes. reportTo may name any owned session, the same reach send_message has." },
                    "source": { "type": "string", "enum": ["claude", "codex", "acp"], "description": "Provider to launch (default 'claude')." },
                    "acpAgent": { "type": "string", "description": "Configured ACP agent id (required when source is 'acp'; forbidden otherwise)." },
                    "account": { "type": "string", "description": "Optional account (login profile) to run under, as New Session's account picker: an account id or its unique name from list_accounts, or 'local' (or null) for the CLI's own login. Omitted uses New Session's default (the default account, else the local login, or a rotation-pool account while the local login is signed out); an empty string is refused. An account labelled 'local' is picked by its id. Claude and Codex only; ACP agents refuse a named account. Alias: 'profile'." },
                    "title": { "type": "string", "description": "Optional custom display title (max 200 chars)." },
                    "model": { "type": "string", "description": "Optional model id (defaults to UI composer default for Claude/Codex, and to the agent's own default for an ACP agent, which refuses a model it does not offer and names the ones it does)." },
                    "effort": { "type": "string", "description": "Optional reasoning effort (defaults to UI composer default for Claude/Codex, and to the rung the model starts on for an ACP agent, which refuses an effort the model does not take and names the ones it does)." },
                    "permission": { "type": "string", "description": "Optional permission/sandbox mode (e.g. 'auto', 'acceptEdits', 'plan', 'dontAsk', 'bypassPermissions', 'read-only', 'full-access', 'danger-full-access', 'bypass-all', or an ACP agent permission mode id). When omitted, defaults to the provider's safe 'auto' mode (Claude 'auto', Codex 'auto'/workspace-write, ACP agent's 'auto' or closest non-dangerous auto-edit mode) and never inherits UI defaults. On a device where '[agents] approvals' is off, a mode that skips checks or that Droppen does not know is refused, and so is any for an ACP agent: leave it out there, and the agent stays in the mode it starts in." },
                    "reportTo": { "type": "string", "description": "Optional session ref the new session should report back to (defaults to caller ref). Unless statusReceipts is false, that session gets Droppen's status receipts about the new one; subscribe_status describes them." },
                    "idempotencyKey": { "type": "string", "description": "Optional caller-scoped idempotency key to prevent duplicate starts on retries." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "archive_session",
            description: "Archive any owned non-chat Droppen session (matching the UI Archive action). Refuses self-archiving (400) and refuses sessions that are running, have queued messages, pending permissions/questions, or active tracked background tasks (409). force=true interrupts an active turn and clears queued messages first, but does not terminate tracked background tasks. Response includes cancelledScheduledTasks, forceKilled (only when explicit archive force-stops a TimedOut Codex main PID after strict start-token verification, pid + executable basename only), terminatedChildren, survivingChildren, and schedulesTargetingSession (schedules still set to message, report to or notify it) when non-empty. Recorded in agent_audit_log with caller, target, reason, and force.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "reason"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref ('<source>/<id>') or unique Claude agentName / @agentName." },
                    "reason": { "type": "string", "description": "Required explanation for archiving (1..=1000 chars), recorded in agent_audit_log." },
                    "force": { "type": "boolean", "description": "Optional (default false): interrupt an active turn and clear queued messages before archiving (does not stop tracked background tasks)." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "unarchive_session",
            description: "Restore an archived owned non-chat Droppen session back to the active session list. Recorded in agent_audit_log.",
            input_schema: json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string", "description": "Target archived session ref ('<source>/<id>') or unique Claude agentName / @agentName." },
                    "reason": { "type": "string", "description": "Optional explanation recorded in agent_audit_log (max 1000 chars)." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "list_pending",
            description: "List all currently pending tool permission prompts and AskUserQuestion prompts across owned non-chat sessions, sorted oldest first.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Optional session filter ('<source>/<id>' or unique agentName)." },
                    "cwd": { "type": "string", "description": "Optional working directory prefix filter." }
                }
            }),
            annotations: Some(READ_ONLY_ANNOTATIONS),
        },
        ToolDef {
            name: "answer_permission",
            description: "Allow once or deny a pending tool permission prompt on another owned session. Persistent rules (allow_always / reject_always) and self-answering are strictly forbidden; reason is required and audited.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "requestId", "reason"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref ('<source>/<id>') or unique agentName / @agentName." },
                    "requestId": { "type": "string", "description": "Permission requestId from list_pending." },
                    "decision": { "type": "string", "enum": ["allow", "deny"], "description": "Allow once ('allow') or deny ('deny'). Provide either decision or optionId." },
                    "optionId": { "type": "string", "description": "Optional explicit optionId from list_pending (must be allow_once or reject_once)." },
                    "reason": { "type": "string", "description": "Required explanation for allowing or denying (1..=1000 chars)." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "answer_question",
            description: "Answer a pending AskUserQuestion on another owned session. Attribution and reason are included in the delivered answer and audited; self-answering is forbidden.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "requestId", "reason"],
                "properties": {
                    "target": { "type": "string", "description": "Target session ref ('<source>/<id>') or unique agentName / @agentName." },
                    "requestId": { "type": "string", "description": "Question requestId from list_pending." },
                    "answers": {
                        "type": "object",
                        "description": "Map of exact question text to selected option label (string) or labels (array of strings)."
                    },
                    "notes": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Optional map of exact question text to a short note beside the choice."
                    },
                    "response": { "type": "string", "description": "Free-text answer, with or instead of structured answers." },
                    "reason": { "type": "string", "description": "Required explanation for answering on behalf of the user (1..=1000 chars)." }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "list_accounts",
            description: "List the Claude Code and Codex accounts (login profiles) start_session can run a new session under: id, name and provider only, never a credential. 'defaults' names, per provider, the account a start_session without 'account' uses right now.",
            input_schema: json!({ "type": "object", "properties": {} }),
            annotations: Some(READ_ONLY_ANNOTATIONS),
        },
        ToolDef {
            name: "subscribe_status",
            description: "Choose exactly which status events of another session you receive. Droppen then sends you a status receipt, once per state change: a <cross-session-message from=\"droppen\" kind=\"status\" event=\"…\" subject=\"<ref>\" status=\"…\" since=\"…\" sent=\"…\" id=\"…\" depth=\"…\"> whose body is one <status-receipt> element: <session ref name/>, <state event status for background/>, and, when they apply, <held reason for busy-children/>, <waiting-on kind request-id>what it asks</waiting-on>, <error kind>its text</error>, <note>the account rotation's decision</note>, <loop-limit max-depth held-back/>, and <last-line truncated>the first line of what the session last said</last-line> (turn_end and exit only). A receipt comes from Droppen, not from the session: answer the session itself with send_message (or answer_permission / answer_question with the request-id), never 'droppen'. Events: turn_end, the session ended a turn with nothing queued and is idle; error, it stopped on an error (kind usage_limit, rate_limit, auth, api_error, process_exit, interrupted or failed); exit, it lost its process with work in flight, and the next message starts it again; waiting, it has waited on a permission prompt or a question past the threshold (checked every 10s; precedence: per-session waitingAfterSeconds, then '*' waitingAfterSeconds, then [agents] status_waiting_threshold_minutes, default 5m; when 0, only subscriptions with waitingAfterSeconds fire). The response's waitingAfterSeconds is the effective threshold in seconds; omitted means you will not receive waiting. Changing the threshold applies to already-open prompts (without re-notifying receivers already told), and late subscribers receive still-open prompts once past their threshold. Subscribers get every turn_end; a reportTo's default turn_end waits until the sessions reporting to the target have settled, and one the hold limit sent says <held reason=\"hold_cap\"> with how many are still at work. Along a chain of automatic receipts and agent messages with no person in it, Droppen stops passing receipts at [agents] status_receipt_max_depth (default 100), with one loop_limit notice, and holds back further news about that session until a person's message starts a new chain; the agent messages themselves are held only by the per-pair rate (six a minute). Replaces your earlier choice for that session, including the default every reportTo session gets; an empty events list unsubscribes. To hear waiting sooner from sessions that report to you while keeping their default turn_end, error and exit receipts, subscribe to '*' with waitingAfterSeconds; a per-session subscription replaces those defaults. Only sessions you could read_session and that Droppen drives can be watched (not external ones), never yourself. Pass target '*' to watch waiting, error or exit (not turn_end) across all Droppen-driven sessions you can read_session (including future ones), combined and deduplicated with per-session and reportTo receipts; '*' is separate, so [] for one session does not stop it.",
            input_schema: json!({
                "type": "object",
                "required": ["target", "events"],
                "properties": {
                    "target": { "type": "string", "description": "Session to watch: ref (e.g. 'claude/<id>', 'acp/<id>', 'codex/<id>'), unique Claude agentName / @agentName, or '*' for all Droppen-driven sessions." },
                    "events": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["turn_end", "error", "exit", "waiting"] },
                        "description": "The events to receive ('*' accepts waiting, error, exit); [] to unsubscribe."
                    },
                    "waitingAfterSeconds": {
                        "type": "integer",
                        "minimum": 10,
                        "maximum": 86400,
                        "description": "Optional waiting threshold in seconds (10..=86400; requires 'waiting' in events). Checked every 10s. Precedence: per-session, then '*', then [agents] status_waiting_threshold_minutes (default 5m; 0 disables default). Omit to fall back."
                    }
                }
            }),
            annotations: None,
        },
        ToolDef {
            name: "set_status_receipts",
            description: "Turn off (or back on) the automatic status receipts Droppen sends you from sessions whose reportTo is you (on by default): the <cross-session-message from=\"droppen\" kind=\"status\"> messages subscribe_status describes. Subscriptions you made with subscribe_status are unaffected.",
            input_schema: json!({
                "type": "object",
                "required": ["enabled"],
                "properties": {
                    "enabled": { "type": "boolean", "description": "false: don't notify me; true: send them again." }
                }
            }),
            annotations: None,
        },
    ]
}
