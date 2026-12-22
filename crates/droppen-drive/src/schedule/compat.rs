//! What a stored schedule holds that this binary does not know.
//!
//! The database outlives the binary. After a downgrade, or a demotion by the
//! supervisor, this one reads schedules a newer release wrote, and one of them
//! may ask for something this binary has never heard of: a time zone, another
//! kind of action, a state that says somebody has to agree first. Running such
//! a schedule without that part is running a different schedule, so it does
//! not run. It is kept byte for byte, listed as unsupported with what is not
//! known ([`read`]), and runs again once a binary that knows it is back.
//!
//! # What counts as unknown
//!
//! A state, or the value of a key this binary has, that it cannot read; and
//! any key it does not have, in the definition itself, in its trigger or in
//! its action, however deep, lists included. Two things do not count:
//!
//! * `null`, which says that a key is not used, whether or not this binary has
//!   that key: one it has is then as if it were not there;
//! * a key this binary does not have whose path the definition's own
//!   [`Body::ignorable`] names, which is how the release that wrote it says
//!   that a binary without it runs the schedule the same. It says nothing
//!   about the value of a key this binary does have. Such a key is kept when
//!   this binary writes the schedule ([`carry_over`]).
//!
//! `model`, `effort` and `permission` are free text, handed to the CLI as they
//! are: a word a later release adds to one of them is not noticed here, and is
//! the CLI's to refuse. `start_session` treats them the same.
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
//!   can notice. Nor can it notice a new word in `model`, `effort` or
//!   `permission`: a permission an older release must not run without knowing
//!   it needs a key beside it as well.
//! * An ignorable key inside a list lasts until the action that list is in is
//!   replaced: which element it belongs to cannot be told after that.
//! * New columns take `NULL` and mean nothing an older release would have to
//!   know: it does not see them. What it has to know goes in the payload.

use serde::Serialize;
use serde_json::{Map, Value};

#[cfg(doc)]
use super::model::StartSessionAction;
use super::model::{Body, ScheduleAction, ScheduleStatus, ScheduleTrigger};

/// How much of a value [`named`] shows: a word, not a prompt.
const MAX_SHOWN: usize = 40;

/// Read a schedule in `state` with `payload`: its body, and what of it this
/// binary does not know, each as a path, with the value where it is the value
/// that is not known.
///
/// When the second part is empty the first is there, and its trigger and its
/// action read whole. Only then may the schedule run or be written.
pub(crate) fn read(state: &str, payload: &str) -> (Option<Body>, Vec<String>) {
    let stored = serde_json::from_str::<Map<String, Value>>(payload).ok();
    let ignorable = stored.as_ref().map(ignorable_in).unwrap_or_default();
    let mut reader = Reader::new(&ignorable);
    if ScheduleStatus::parse(state).is_none() {
        reader.unreadable("state", &Value::from(state));
    }
    let Some(stored) = stored else {
        reader.note("definition".to_string());
        return (None, reader.found);
    };
    reader.definition(&stored);
    let unused = |key: &str, value: &Value| value.is_null() && Body::has_key(key);
    let said = stored.into_iter().filter(|(key, value)| !unused(key, value)).collect();
    (serde_json::from_value(Value::Object(said)).ok(), reader.found)
}

/// Whether this binary knows all of `given`, an action from a request that
/// reads as `action`. Nothing in a request may be ignored, and `null` is no
/// excuse either: a field nobody knows is refused, as it is beside the action.
pub(crate) fn knows_action(given: &Value, action: &ScheduleAction) -> bool {
    let mut reader = Reader::new(&[]);
    reader.action(Some(given));
    reader.found.is_empty() && given.as_object().is_some_and(|given| given.keys().all(|key| action.has_key(key)))
}

/// Put onto `new`, which replaces `old` as the `part` (`trigger` or `action`)
/// of a definition, the keys of `old` that this binary does not know, where
/// `ignorable` names them: replacing the part does not take away what only a
/// newer release can see. A key this binary does know is as `new` has it, so
/// what was cleared stays cleared. An action of another kind takes nothing
/// over: what a key of the old kind means there is anybody's guess.
pub(crate) fn carry_over(part: &str, old: &Value, new: &mut Value, ignorable: &[String]) {
    if old.get("kind") != new.get("kind") {
        return;
    }
    // With all of `old` beside it, what of it is not known?
    let mut both = new.clone();
    fill(part, old, &mut both, &|_| true);
    let mut reader = Reader::new(&[]);
    match part {
        "trigger" => reader.trigger(Some(&both)),
        _ => reader.action(Some(&both)),
    }
    fill(part, old, new, &|path| ignorable.contains(path) && reader.found.contains(path));
}

/// Put onto `new`, at `path`, the keys `old` has and it does not, where `keep`
/// says yes to their paths.
fn fill(path: &str, old: &Value, new: &mut Value, keep: &dyn Fn(&String) -> bool) {
    let (Value::Object(old), Value::Object(new)) = (old, new) else { return };
    for (key, value) in old {
        let path = format!("{path}.{key}");
        match new.get_mut(key) {
            Some(new) => fill(&path, value, new, keep),
            None if keep(&path) => {
                new.insert(key.clone(), value.clone());
            }
            None => {}
        }
    }
}

/// Goes through a definition and notes what this binary does not know.
struct Reader<'a> {
    /// The paths of the keys that may be ignored where this binary does not
    /// have them.
    ignorable: &'a [String],
    /// What is not known so far, each once.
    found: Vec<String>,
}

impl<'a> Reader<'a> {
    fn new(ignorable: &'a [String]) -> Self {
        Self {
            ignorable,
            found: Vec::new(),
        }
    }

    /// Note `what`, which is not known.
    fn note(&mut self, what: String) {
        if !self.found.contains(&what) {
            self.found.push(what);
        }
    }

    /// Note the key at `path`, which this binary does not have.
    fn unknown_key(&mut self, path: String) {
        if !self.ignorable.contains(&path) {
            self.note(path);
        }
    }

    /// Note that this binary has the key at `path` and cannot read its value.
    fn unreadable(&mut self, path: &str, value: &Value) {
        self.note(named(path, value));
    }

    /// Go through a whole definition.
    fn definition(&mut self, stored: &Map<String, Value>) {
        for (key, value) in used(stored) {
            if !Body::has_key(key) {
                self.unknown_key(key.clone());
                continue;
            }
            let alone = Map::from_iter([(key.clone(), value.clone())]);
            match serde_json::from_value::<Body>(Value::Object(alone)) {
                Err(_) => self.unreadable(key, value),
                Ok(body) => self.lost(key, value, again(&body).get(key)),
            }
        }
        self.trigger(stored.get("trigger"));
        self.action(stored.get("action"));
    }

    /// Go through a trigger: it holds one key, which names its kind.
    fn trigger(&mut self, trigger: Option<&Value>) {
        let Some(Value::Object(trigger)) = trigger else {
            self.note("trigger".to_string());
            return;
        };
        let (before, mut kinds) = (self.found.len(), 0);
        for (key, value) in used(trigger) {
            let path = format!("trigger.{key}");
            if !ScheduleTrigger::has_key(key) {
                self.unknown_key(path);
            } else if ScheduleTrigger::of_key(key, value).is_some() {
                kinds += 1;
            } else {
                self.unreadable(&path, value);
            }
        }
        if kinds != 1 && self.found.len() == before {
            self.note("trigger".to_string());
        }
    }

    /// Go through an action: its kind and its source, and if it knows those,
    /// the other keys.
    fn action(&mut self, action: Option<&Value>) {
        let Some(Value::Object(action)) = action else {
            self.note("action".to_string());
            return;
        };
        let blank = match ScheduleAction::blank(action) {
            Ok(blank) => blank,
            Err(key) => {
                self.unreadable(&format!("action.{key}"), action.get(key).unwrap_or(&Value::Null));
                return;
            }
        };
        let before = self.found.len();
        // Each key on its own, in an action that is whole without it, so that
        // everything not known is named and not only the first of it.
        for (key, value) in used(action) {
            let path = format!("action.{key}");
            if !blank.has_key(key) {
                self.unknown_key(path);
                continue;
            }
            let mut alone = again(&blank);
            alone[key.as_str()] = value.clone();
            match serde_json::from_value::<ScheduleAction>(alone) {
                Err(_) => self.unreadable(&path, value),
                Ok(read) => self.lost(&path, value, again(&read).get(key)),
            }
        }
        if self.found.len() == before && serde_json::from_value::<ScheduleAction>(Value::Object(action.clone())).is_err() {
            self.note("action".to_string());
        }
    }

    /// Note the keys of `given`, at `path`, that are not in `kept`, which is
    /// what reading it and writing it again left of it: the ones its reader
    /// has never heard of.
    fn lost(&mut self, path: &str, given: &Value, kept: Option<&Value>) {
        match (given, kept) {
            (Value::Null, _) => {}
            (Value::Object(given), Some(Value::Object(kept))) => {
                for (key, value) in used(given) {
                    let path = format!("{path}.{key}");
                    match kept.get(key) {
                        None => self.unknown_key(path),
                        kept => self.lost(&path, value, kept),
                    }
                }
            }
            (Value::Array(given), Some(Value::Array(kept))) if given.len() == kept.len() => {
                for (given, kept) in given.iter().zip(kept) {
                    self.lost(path, given, Some(kept));
                }
            }
            // A value the reader took and did not keep.
            (Value::Array(_), _) | (_, None | Some(Value::Null)) => self.note(path.to_string()),
            _ => {}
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
