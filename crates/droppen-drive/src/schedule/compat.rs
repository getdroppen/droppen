//! What a stored schedule holds that this binary does not know.
//!
//! The database outlives the binary. After a downgrade, or a demotion by the
//! supervisor, this one reads schedules a newer release wrote, and one of them
//! may ask for something this binary has never heard of: a time zone, another
//! kind of action, a state that says somebody has to agree first. Running such
//! a schedule without that part is running a different schedule, so it does
//! not run. It is kept byte for byte, listed as unsupported with what is not
//! known ([`unknown`]), and runs again once a binary that knows it is back.
//!
//! # What counts as unknown
//!
//! A state, or the value of a key this binary has, that it cannot read; and
//! any key it does not have, in the definition itself, in its trigger or in
//! its action, however deep. Two things do not count:
//!
//! * a key whose value is `null`, which says that it is not used;
//! * a key whose path the definition's own [`Body::ignorable`] names, which is
//!   how the release that wrote it says that a binary without it runs the
//!   schedule the same. Such a key is kept when this binary writes the
//!   schedule ([`carry_over`]).
//!
//! # Adding to a schedule in a later release
//!
//! * A key that changes what a run does, or whether there is one: just add it.
//!   Every release before it holds the schedules that use it.
//! * Write it only where it is used, and leave it out or `null` elsewhere, so
//!   that the schedules that do not use it still run on those releases.
//! * A key a run does not depend on (a note, bookkeeping): name its path in
//!   `ignorable` wherever it is written. Forgetting to is safe: the schedule
//!   stops on an older release and says why.
//! * v0.2.159 and before have none of this: they run whatever has a row in
//!   `scheduled_tasks`. What they must not run without also has to keep the
//!   schedule out of there (`legacy::exact`, and
//!   [`StartSessionAction::uses_start_options`] for an option of a start).
//! * Never give a key or a value that exists another meaning; no older release
//!   can notice.
//! * New columns take `NULL` and mean nothing an older release would have to
//!   know: it does not see them. What it has to know goes in the payload.

use serde::Serialize;
use serde_json::{Map, Value};

#[cfg(doc)]
use super::model::StartSessionAction;
use super::model::{Body, ScheduleAction, ScheduleStatus, ScheduleTrigger};

/// How much of a value [`named`] shows: a word, not a prompt.
const MAX_SHOWN: usize = 40;

/// What of a schedule in `state` with `payload` this binary does not know,
/// each as a path, with the value where it is the value that is not known.
/// Empty when it knows all of it, and only then may the schedule run or be
/// written.
pub(crate) fn unknown(state: &str, payload: &str) -> Vec<String> {
    let mut found = Vec::new();
    if ScheduleStatus::parse(state).is_none() {
        found.push(named("state", &Value::from(state)));
    }
    let Ok(Value::Object(stored)) = serde_json::from_str::<Value>(payload) else {
        found.push("definition".to_string());
        return found;
    };
    let ignorable = ignorable_in(&stored);
    for (key, value) in used(&stored) {
        match serde_json::from_value::<Body>(Value::Object(Map::from_iter([(key.clone(), value.clone())]))) {
            Err(_) => found.push(named(key, value)),
            Ok(body) if body.extra.contains_key(key) => {
                if !ignorable.contains(key) {
                    found.push(key.clone());
                }
            }
            Ok(body) => lost(key, value, &again(&body)[key], &ignorable, &mut found),
        }
    }
    unknown_trigger(stored.get("trigger"), &ignorable, &mut found);
    unknown_action(stored.get("action"), &ignorable, &mut found);
    found
}

/// What of an action, as a request gives it, this binary does not know.
/// Nothing in a request may be ignored.
pub(crate) fn unknown_in_action(action: &Value) -> Vec<String> {
    let mut found = Vec::new();
    unknown_action(Some(action), &[], &mut found);
    found
}

/// What of a trigger is not known: it holds one key, which names its kind.
fn unknown_trigger(trigger: Option<&Value>, ignorable: &[String], found: &mut Vec<String>) {
    let Some(Value::Object(trigger)) = trigger else {
        found.push("trigger".to_string());
        return;
    };
    let (before, mut kinds) = (found.len(), 0);
    for (key, value) in used(trigger) {
        let path = format!("trigger.{key}");
        if ScheduleTrigger::of_key(key, value).is_some() {
            kinds += 1;
        } else if !ignorable.contains(&path) {
            found.push(path);
        }
    }
    if kinds != 1 && found.len() == before {
        found.push("trigger".to_string());
    }
}

/// What of an action is not known: its kind or its source, or else the other
/// keys and values of it.
fn unknown_action(action: Option<&Value>, ignorable: &[String], found: &mut Vec<String>) {
    let Some(Value::Object(action)) = action else {
        found.push("action".to_string());
        return;
    };
    let blank = match ScheduleAction::blank(action) {
        Ok(blank) => again(&blank),
        Err(key) => {
            found.push(named(&format!("action.{key}"), &action.get(key).cloned().unwrap_or_default()));
            return;
        }
    };
    let before = found.len();
    // Each key on its own, in an action that is whole without it, so that
    // everything not known is named and not only the first of it.
    for (key, value) in used(action) {
        let path = format!("action.{key}");
        let mut alone = blank.clone();
        alone[key.as_str()] = value.clone();
        match serde_json::from_value::<ScheduleAction>(alone) {
            Err(_) => found.push(named(&path, value)),
            Ok(read) => lost(&path, value, &again(&read)[key], ignorable, found),
        }
    }
    if found.len() == before && serde_json::from_value::<ScheduleAction>(Value::Object(action.clone())).is_err() {
        found.push("action".to_string());
    }
}

/// The keys of `given`, at `path`, that are not in `kept`, which is what
/// reading it and writing it again left of it: the ones the reader has never
/// heard of.
fn lost(path: &str, given: &Value, kept: &Value, ignorable: &[String], found: &mut Vec<String>) {
    match (given, kept) {
        (Value::Object(given), Value::Object(kept)) => {
            for (key, value) in used(given) {
                lost(&format!("{path}.{key}"), value, kept.get(key).unwrap_or(&Value::Null), ignorable, found);
            }
        }
        (_, Value::Null) if !ignorable.iter().any(|known| known == path) => found.push(path.to_string()),
        _ => {}
    }
}

/// Put onto `new`, at `path`, the keys `old` has and it does not, where
/// `ignorable` names them: replacing an action or a trigger does not take away
/// what only a newer release knows.
pub(crate) fn carry_over(path: &str, old: &Value, new: &mut Value, ignorable: &[String]) {
    let (Value::Object(old), Value::Object(new)) = (old, new) else { return };
    for (key, value) in old {
        let path = format!("{path}.{key}");
        match new.get_mut(key) {
            Some(new) => carry_over(&path, value, new, ignorable),
            None if ignorable.contains(&path) => {
                new.insert(key.clone(), value.clone());
            }
            None => {}
        }
    }
}

/// The paths a definition says may be ignored. One that is not a list of
/// strings names none, and is itself a value that is not known.
fn ignorable_in(stored: &Map<String, Value>) -> Vec<String> {
    stored
        .get("ignorable")
        .and_then(|paths| serde_json::from_value(paths.clone()).ok())
        .unwrap_or_default()
}

/// The keys of `object` that say something: `null` says the key is not used.
fn used(object: &Map<String, Value>) -> impl Iterator<Item = (&String, &Value)> {
    object.iter().filter(|(_, value)| !value.is_null())
}

/// `value` written out again, as this binary writes it.
fn again(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// A path whose value is not known, with the value when it is a short word.
fn named(path: &str, value: &Value) -> String {
    match value.as_str() {
        Some(word) if !word.is_empty() && word.chars().count() <= MAX_SHOWN => format!("{path} \"{word}\""),
        _ => path.to_string(),
    }
}

#[cfg(test)]
mod tests;
