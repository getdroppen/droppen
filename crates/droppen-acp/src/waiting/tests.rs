use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{OpenCommands, DEFAULT_WAIT};
use crate::protocol::SessionUpdate;

fn update(value: Value) -> SessionUpdate {
    serde_json::from_value(value).expect("a session/update")
}

fn call(id: &str, kind: &str, input: Value) -> SessionUpdate {
    update(json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": format!("title of {id}"), "kind": kind, "rawInput": input}))
}

fn ended(id: &str, status: &str) -> SessionUpdate {
    update(json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": status}))
}

#[test]
fn an_execute_call_is_reported_once_its_own_wait_runs_out() {
    let start = Instant::now();
    let mut open = OpenCommands::default();
    let input = json!({"CommandLine": "sleep 90", "WaitMsBeforeAsync": 2000, "toolSummary": "wait for the build"});
    assert!(!open.note(&call("c1", "execute", input), start));

    assert_eq!(open.due(), Some(start + Duration::from_millis(2000)));
    assert!(!open.show_due(start + Duration::from_millis(1999)), "not before its wait");
    assert_eq!(open.count(), 0);
    assert!(open.tasks().is_empty());

    assert!(open.show_due(start + Duration::from_millis(2000)));
    assert!(!open.show_due(start + Duration::from_secs(60)), "reported once");
    assert_eq!(open.due(), None, "nothing left to report");
    assert_eq!(open.count(), 1);
    let tasks = open.tasks();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].id, "c1");
    assert_eq!(tasks[0].tool_use_id.as_ref().map(String::as_str), Some("c1"));
    assert_eq!(tasks[0].description.as_ref().map(String::as_str), Some("wait for the build"));
    assert_eq!(tasks[0].task_type.as_ref().map(String::as_str), Some("local_bash"));
    assert!(tasks[0].started_at.as_ref().is_some());
}

#[test]
fn a_call_that_does_not_say_its_wait_waits_ten_seconds_and_none_waits_longer() {
    let start = Instant::now();
    let mut open = OpenCommands::default();
    open.note(&call("bare", "execute", Value::Null), start);
    assert_eq!(open.due(), Some(start + DEFAULT_WAIT));
    assert_eq!(DEFAULT_WAIT, Duration::from_secs(10));

    let mut long = OpenCommands::default();
    long.note(&call("long", "execute", json!({"WaitMsBeforeAsync": 600_000})), start);
    assert_eq!(long.due(), Some(start + DEFAULT_WAIT), "agy backgrounds a command after ten seconds at most");

    let mut quoted = OpenCommands::default();
    quoted.note(&call("quoted", "execute", json!({"WaitMsBeforeAsync": "500"})), start);
    assert_eq!(quoted.due(), Some(start + Duration::from_millis(500)));
}

#[test]
fn only_execute_calls_are_kept() {
    let start = Instant::now();
    let mut open = OpenCommands::default();
    for (id, kind) in [("r", "read"), ("e", "edit"), ("o", "other"), ("s", "search"), ("f", "fetch")] {
        open.note(&call(id, kind, json!({"WaitMsBeforeAsync": 500})), start);
    }
    assert_eq!(open.due(), None);
    assert!(!open.show_due(start + Duration::from_secs(3600)));
    assert_eq!(open.count(), 0);
}

#[test]
fn a_call_that_comes_in_ended_is_not_kept() {
    let start = Instant::now();
    let mut open = OpenCommands::default();
    let done = update(json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "ls", "kind": "execute", "status": "completed"}));
    open.note(&done, start);
    let running = update(json!({"sessionUpdate": "tool_call", "toolCallId": "c2", "title": "ls", "kind": "execute", "status": "in_progress"}));
    open.note(&running, start);
    open.show_due(start + DEFAULT_WAIT);
    assert_eq!(open.tasks().iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), ["c2"]);
}

#[test]
fn an_ended_call_is_forgotten_and_says_so_only_when_it_was_reported() {
    let start = Instant::now();
    let mut open = OpenCommands::default();
    open.note(&call("quick", "execute", json!({"WaitMsBeforeAsync": 500})), start);
    open.note(&call("slow", "execute", json!({"WaitMsBeforeAsync": 500})), start);
    open.note(&call("late", "execute", json!({"WaitMsBeforeAsync": 5000})), start);

    assert!(!open.note(&ended("quick", "completed"), start + Duration::from_millis(100)), "never reported");
    assert!(open.show_due(start + Duration::from_secs(1)));
    assert_eq!(open.count(), 1);
    assert!(open.note(&ended("slow", "failed"), start + Duration::from_secs(2)), "a reported call ended");
    assert_eq!(open.count(), 0);
    assert_eq!(open.due(), Some(start + Duration::from_secs(5)), "the one still open");
    assert!(!open.note(&ended("unknown", "completed"), start), "a call it never kept");
}

#[test]
fn an_update_that_is_not_the_end_keeps_the_call_open() {
    let start = Instant::now();
    let mut open = OpenCommands::default();
    open.note(&call("c1", "execute", json!({"WaitMsBeforeAsync": 500})), start);
    open.show_due(start + Duration::from_secs(1));
    let progress = update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "in_progress"}));
    assert!(!open.note(&progress, start + Duration::from_secs(2)));
    assert_eq!(open.count(), 1);
}

#[test]
fn a_later_update_can_say_what_the_call_runs_and_how_long_it_waits() {
    let start = Instant::now();
    let mut open = OpenCommands::default();
    let bare = update(json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "", "kind": "execute"}));
    open.note(&bare, start);
    let refined = update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "title": "cargo test", "rawInput": {"WaitMsBeforeAsync": 1000}}));
    assert!(!open.note(&refined, start), "nothing is reported yet");
    assert_eq!(open.due(), Some(start + Duration::from_secs(1)));
    open.show_due(start + Duration::from_secs(1));
    assert_eq!(open.tasks()[0].description.as_ref().map(String::as_str), Some("cargo test"));

    let summed_up = update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "rawInput": {"toolSummary": "run the tests"}}));
    assert!(open.note(&summed_up, start), "a reported call says anew what it runs");
    let retitled = update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "title": "cargo test --all"}));
    assert!(!open.note(&retitled, start), "a title does not replace the agent's summary");
    assert_eq!(open.tasks()[0].description.as_ref().map(String::as_str), Some("run the tests"));
}

#[test]
fn a_call_announced_twice_is_kept_once_and_clear_forgets_all() {
    let start = Instant::now();
    let mut open = OpenCommands::default();
    open.note(&call("c1", "execute", json!({"WaitMsBeforeAsync": 500})), start);
    open.note(&call("c1", "execute", json!({"WaitMsBeforeAsync": 500})), start + Duration::from_secs(1));
    open.note(&call("c2", "execute", json!({"WaitMsBeforeAsync": 500})), start + Duration::from_secs(1));
    open.show_due(start + Duration::from_secs(2));
    assert_eq!(open.tasks().iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), ["c1", "c2"], "oldest first");

    open.clear();
    assert_eq!(open.count(), 0);
    assert!(open.tasks().is_empty());
    assert_eq!(open.due(), None);
}

/// Antigravity announces a command running, moves it back to `pending` while
/// it asks for its permission, and to `in_progress` once allowed: the wait
/// runs from then, not while the user is asked.
#[test]
fn a_call_waiting_to_start_is_not_waited_on_until_it_runs() {
    let start = Instant::now();
    let status = |id: &str, status: &str| update(json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": status}));
    let mut open = OpenCommands::default();
    let running = update(json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "sleep 90", "kind": "execute",
                                "status": "in_progress", "rawInput": {"WaitMsBeforeAsync": 2000}}));
    open.note(&running, start);
    assert!(!open.note(&status("c1", "pending"), start), "nothing was reported");
    assert_eq!(open.due(), None, "not running while its permission is asked");
    assert!(!open.show_due(start + Duration::from_secs(60)));

    let allowed = start + Duration::from_secs(30);
    assert!(!open.note(&status("c1", "in_progress"), allowed));
    assert_eq!(open.due(), Some(allowed + Duration::from_secs(2)));
    assert!(open.show_due(allowed + Duration::from_secs(2)));
    assert!(!open.note(&status("c1", "in_progress"), allowed + Duration::from_secs(5)), "running already");
    assert_eq!(open.count(), 1);

    // Asked again: no longer reported until it runs again.
    assert!(open.note(&status("c1", "pending"), allowed + Duration::from_secs(6)));
    assert_eq!(open.count(), 0);

    let mut asked_first = OpenCommands::default();
    let pending = update(json!({"sessionUpdate": "tool_call", "toolCallId": "c2", "title": "ls", "kind": "execute", "status": "pending"}));
    asked_first.note(&pending, start);
    assert_eq!(asked_first.due(), None, "a call that comes in pending waits to start");
}

/// Antigravity reports its MCP tool calls as `execute` too, naming the server
/// they call in their input: they are not commands, however long they run.
#[test]
fn an_mcp_tool_call_is_not_a_command_the_turn_waits_on() {
    let start = Instant::now();
    let mut open = OpenCommands::default();
    let mcp = json!({"ServerName": "agents", "ToolName": "send_message", "Arguments": "{}"});
    open.note(&call("tool", "execute", mcp.clone()), start);
    open.note(&call("resource", "execute", json!({"ServerName": "agents", "Uri": "agents://sessions"})), start);
    open.note(&call("cmd", "execute", json!({"CommandLine": "sleep 90", "ServerName": "agents"})), start);
    assert_eq!(open.due(), Some(start + DEFAULT_WAIT), "only the command is waited on");
    assert!(open.show_due(start + Duration::from_secs(3600)));
    assert_eq!(open.count(), 1);
    assert_eq!(open.tasks().iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), ["cmd"]);

    // One that says so only in a later update goes then, reported or not.
    open.note(&call("late", "execute", Value::Null), start);
    open.show_due(start + DEFAULT_WAIT);
    assert_eq!(open.count(), 2);
    let told = update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "late", "rawInput": mcp}));
    assert!(open.note(&told, start + DEFAULT_WAIT), "a reported call is taken back");
    assert_eq!(open.count(), 1);
    assert_eq!(open.tasks().iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), ["cmd"]);
    let again = update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "late", "status": "in_progress"}));
    assert!(!open.note(&again, start + DEFAULT_WAIT));
    assert!(!open.show_due(start + Duration::from_secs(3600)), "and not kept again");
}

/// A turn that leaves hundreds of calls open keeps a bounded table, and lists
/// no more reported calls than Claude Code's driver does.
#[test]
fn the_calls_kept_and_the_tasks_listed_are_bounded() {
    let start = Instant::now();
    let mut open = OpenCommands::default();
    for n in 0..300 {
        open.note(&call(&format!("c{n}"), "execute", json!({"WaitMsBeforeAsync": 500})), start);
    }
    assert!(open.show_due(start + Duration::from_secs(1)));
    assert_eq!(open.count(), super::MOST_KEPT, "the calls past the table are not kept");
    let tasks = open.tasks();
    assert_eq!(tasks.len(), super::TASKS_ON_THE_WIRE);
    assert_eq!((tasks[0].id.as_str(), tasks[99].id.as_str()), ("c0", "c99"), "the oldest");

    // A kept call that ends makes room for the next.
    open.note(&ended("c0", "completed"), start);
    open.note(&call("c300", "execute", json!({"WaitMsBeforeAsync": 500})), start + Duration::from_secs(1));
    assert!(open.show_due(start + Duration::from_secs(2)));
    assert_eq!(open.count(), super::MOST_KEPT);
    assert_eq!(open.tasks()[0].id, "c1");
}

/// An agent may give a call a placeholder title and a better one in a later
/// update: the later title says what the call runs, until the agent's own
/// summary does.
#[test]
fn a_later_title_replaces_a_title_but_not_the_agents_summary() {
    let start = Instant::now();
    let description = |open: &OpenCommands| open.tasks()[0].description.as_ref().cloned();
    let retitled = |title: &str| update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "title": title}));
    let mut open = OpenCommands::default();
    let placeholder = update(json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "exec", "kind": "execute"}));
    open.note(&placeholder, start);
    open.show_due(start + DEFAULT_WAIT);
    assert_eq!(description(&open).as_deref(), Some("exec"));

    assert!(open.note(&retitled("cargo test"), start + DEFAULT_WAIT), "a reported call says anew what it runs");
    assert_eq!(description(&open).as_deref(), Some("cargo test"));
    assert!(!open.note(&retitled("cargo test"), start + DEFAULT_WAIT), "the same title again changes nothing");

    let summed_up = update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "rawInput": {"toolSummary": "run the tests"}}));
    assert!(open.note(&summed_up, start + DEFAULT_WAIT));
    assert!(!open.note(&retitled("cargo test --all"), start + DEFAULT_WAIT), "a title does not replace the agent's summary");
    assert_eq!(description(&open).as_deref(), Some("run the tests"));
}

/// A command started to stay up is reported like any other, and does not hold
/// the turn open: whether its call or the call's first update says so.
#[test]
fn a_daemon_is_reported_and_holds_no_turn() {
    let start = Instant::now();
    let input = json!({"CommandLine": "serve", "IsDaemon": true, "WaitMsBeforeAsync": 500, "toolSummary": "the server"});
    let mut open = OpenCommands::default();
    assert!(!open.hold_turn(), "nothing is open");
    open.note(&call("up", "execute", input.clone()), start);
    open.note(&call("late", "execute", Value::Null), start);
    assert!(open.hold_turn(), "nothing says the second is one");
    open.note(&update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "late", "rawInput": input})), start);
    assert!(!open.hold_turn());
    assert!(open.show_due(start + DEFAULT_WAIT));
    assert_eq!((open.count(), open.tasks().len()), (2, 2));

    open.note(&call("build", "execute", json!({"CommandLine": "make", "IsDaemon": false})), start);
    assert!(open.hold_turn(), "a command that says it is none holds it");
    open.note(&ended("build", "completed"), start);
    assert!(!open.hold_turn());
}
