use serde_json::{json, Value};

use super::*;

fn update(body: Value) -> SessionUpdate {
    serde_json::from_value(body).expect("an update")
}

fn says(text: &str) -> SessionUpdate {
    update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}))
}

fn call(id: &str, kind: &str, input: Value) -> SessionUpdate {
    update(json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": id, "kind": kind, "status": "in_progress", "rawInput": input}))
}

fn call_is(id: &str, status: &str) -> SessionUpdate {
    update(json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": status}))
}

const ERROR: &str = "\n\u{26a0} The response was blocked by content safety filters.\n";

fn stopped() -> Stall {
    let mut stall = Stall::default();
    stall.note(&says(ERROR));
    stall
}

/// The time runs from the last thing agy said, whatever it was.
#[test]
fn a_turn_is_quiet_since_the_last_thing_agy_said() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut stall = stopped();
    assert_eq!(stall.due(false, at(0)), Some(at(0) + QUIET));
    assert_eq!(stall.due(false, at(300)), Some(at(0) + QUIET), "looking again changes nothing");
    let usage = update(json!({"sessionUpdate": "usage_update", "used": 1, "size": 2}));
    for (ms, said) in [(400, usage), (500, call_is("a", "in_progress")), (600, call_is("a", "completed"))] {
        stall.note(&said);
        assert_eq!(stall.due(false, at(ms)), Some(at(ms) + QUIET), "{said:?}");
    }
}

/// What agy does next says it is at work, but not that it waits.
#[test]
fn an_agy_that_goes_on_does_not_stand_still() {
    let thought = update(json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "so"}}));
    for next in [says("so"), thought, call("a", "read", json!({"Path": "/x"}))] {
        let mut stall = stopped();
        stall.note(&next);
        assert_eq!(stall.due(false, Instant::now()), None, "{next:?}");
    }
    for words in ["\u{26a0} mind the gap", "text \n\u{26a0} in it", "", "\n"] {
        let mut stall = Stall::default();
        stall.note(&says(words));
        assert_eq!(stall.due(false, Instant::now()), None, "{words:?} is no error of agy's");
    }
}

/// The time starts once nothing is waited for: no part of a wait counts.
#[test]
fn a_wait_is_no_part_of_the_quiet() {
    let start = Instant::now();
    let later = start + Duration::from_secs(600);
    let mut stall = stopped();
    assert!(stall.due(false, start).is_some());
    assert_eq!(stall.due(true, start), None);
    assert_eq!(stall.due(false, later), Some(later + QUIET));

    let mut stall = Stall::default();
    stall.note(&call("nap", "other", json!({"DurationSeconds": 600, "Prompt": "look"})));
    stall.note(&call("list", "other", json!({"Action": "list", "TaskId": "1"})));
    stall.note(&says(ERROR));
    assert_eq!(stall.due(false, start), None, "the timer runs");
    stall.note(&call_is("nap", "completed"));
    assert_eq!(stall.due(false, later), Some(later + QUIET), "a call agy never ends is not waited for");

    for (daemon, waits) in [(false, true), (true, false)] {
        let mut stall = Stall::default();
        stall.note(&call("watch", "other", json!({"CronExpression": "* * * * *", "IsDaemon": daemon, "Prompt": "look"})));
        stall.note(&says(ERROR));
        assert_eq!(stall.due(false, start).is_none(), waits, "daemon {daemon}");
    }
}

/// After a prompt agy has [`GIVE_UP`] to answer the one before; a refusal
/// leaves it where it was.
#[test]
fn a_prompt_gets_it_going_or_not() {
    let mut stall = Stall::default();
    assert!(!stall.prompted(), "it was at work");
    assert_eq!(stall.due(false, Instant::now()), None);

    let mut stall = stopped();
    let before = Instant::now();
    assert!(stall.prompted());
    let due = stall.due(true, Instant::now()).expect("not for ever");
    assert!(due >= before + GIVE_UP && due <= Instant::now() + GIVE_UP);
    stall.note(&call_is("a", "completed"));
    assert_eq!(stall.due(false, Instant::now()), Some(due), "says nothing about the prompt");
    stall.answered(false);
    let now = Instant::now();
    assert_eq!(stall.due(false, now), Some(now + QUIET));
    assert!(stall.prompted());
    stall.answered(true);
    assert_eq!(stall.due(false, now), None);
}
