//! The messages on their way to a session, as the composer store sees them
//! ([`Sending`]). What one ran under is kept, once it is taken, only where
//! no pick came since it was handed over and no message handed over after
//! it was kept first: a message can take minutes to be taken, when its
//! session has to start first, and two can be on their way at once.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use droppen_sessions::Source;

/// A choice's model or effort, the fields a message's own go over.
#[derive(Debug, Clone, Copy)]
pub(super) enum Field {
    Model,
    Effort,
}

/// When a field was last picked, and which message's was last kept in it,
/// as marks on one count that only goes up.
#[derive(Debug, Default, Clone, Copy)]
struct Mark {
    picked: u64,
    kept: u64,
}

/// A session's marks, while a message is on its way to it.
#[derive(Debug, Default)]
struct Marks {
    /// How many messages are on their way.
    waiting: usize,
    model: Mark,
    effort: Mark,
}

impl Marks {
    fn of(&mut self, field: Field) -> &mut Mark {
        match field {
            Field::Model => &mut self.model,
            Field::Effort => &mut self.effort,
        }
    }
}

/// The marks of the sessions a message is on its way to, by row key, and the
/// count they are on. A session with none on its way has none.
#[derive(Debug, Default)]
pub(super) struct OnTheirWay {
    count: u64,
    sessions: HashMap<String, Marks>,
}

impl OnTheirWay {
    fn next(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    /// The session under `key` had its `field` picked: a message on its way
    /// to it keeps that pick.
    pub(super) fn picked(&mut self, key: &str, field: Field) {
        let at = self.next();
        if let Some(marks) = self.sessions.get_mut(key) {
            marks.of(field).picked = at;
        }
    }
}

fn lock(way: &Mutex<OnTheirWay>) -> MutexGuard<'_, OnTheirWay> {
    way.lock().unwrap_or_else(|e| e.into_inner())
}

/// A message on its way to a session
/// ([`super::ComposerPrefsStore::sending`]): when it was handed over, and
/// when the session's model and effort were last picked by then. Dropped,
/// it is no longer on its way.
pub(crate) struct Sending {
    way: Arc<Mutex<OnTheirWay>>,
    pub(super) source: Source,
    pub(super) session_id: String,
    key: String,
    at: u64,
    model: u64,
    effort: u64,
}

impl Sending {
    pub(super) fn new(way: &Arc<Mutex<OnTheirWay>>, source: Source, session_id: &str, key: String) -> Self {
        let mut on = lock(way);
        let at = on.next();
        let marks = on.sessions.entry(key.clone()).or_default();
        marks.waiting += 1;
        let (model, effort) = (marks.model.picked, marks.effort.picked);
        drop(on);
        Self {
            way: way.clone(),
            source,
            session_id: session_id.to_string(),
            key,
            at,
            model,
            effort,
        }
    }

    /// Whether the message's own `field` is kept: nothing was picked in it
    /// since the message was handed over, and no message handed over after
    /// it had its own kept there first. When it is, it is marked as this
    /// message's.
    pub(super) fn keeps(&self, field: Field) -> bool {
        let mut on = lock(&self.way);
        let Some(marks) = on.sessions.get_mut(&self.key) else {
            return false;
        };
        let picked = match field {
            Field::Model => self.model,
            Field::Effort => self.effort,
        };
        let mark = marks.of(field);
        if mark.picked != picked || mark.kept > self.at {
            return false;
        }
        mark.kept = self.at;
        true
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        let mut on = lock(&self.way);
        let Some(marks) = on.sessions.get_mut(&self.key) else {
            return;
        };
        marks.waiting = marks.waiting.saturating_sub(1);
        if marks.waiting == 0 {
            on.sessions.remove(&self.key);
        }
    }
}
