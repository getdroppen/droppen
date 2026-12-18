//! The messages on their way to a session, as the composer store sees them
//! ([`Sending`]). What one ran under is kept, once it is taken, only where
//! no pick came since it was handed over and no message handed over after
//! it was kept first: a message can take minutes to be taken, when its
//! session has to start first, and two can be on their way at once.
//!
//! The marks that tell ([`Marks`]) are the session's, beside its row in the
//! machine's state database ([`scope::COMPOSER_SENDING`]), not this
//! server's: a pick made on the other server sharing the database counts as
//! one made here. They are read and changed in the transaction that writes
//! the session's row, so a pick and a message settling cannot cross.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use droppen_instance::db::{kv_get_in, kv_remove_in, kv_set_in, scope, Db};
use droppen_sessions::Source;

/// A choice's model or effort, the fields a message's own go over.
#[derive(Debug, Clone, Copy)]
pub(super) enum Field {
    Model,
    Effort,
}

/// When a field was last picked, and which message's own was last kept in
/// it, as marks on the session's count.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize)]
struct Mark {
    picked: u64,
    kept: u64,
}

/// A session's marks while a message is on its way to it: a count that only
/// goes up, how many messages are on their way, and each field's marks.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Marks {
    count: u64,
    waiting: u64,
    model: Mark,
    effort: Mark,
}

impl Marks {
    /// The marks stored as `encoded`, none when there are none.
    fn parse(encoded: Option<&str>) -> Option<Self> {
        serde_json::from_str(encoded?).ok()
    }

    fn encoded(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    fn of(&mut self, field: Field) -> &mut Mark {
        match field {
            Field::Model => &mut self.model,
            Field::Effort => &mut self.effort,
        }
    }

    fn next(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    /// The marks stored as `encoded` once the session's `fields` were
    /// picked, to be stored back: none when no message is on its way, as
    /// then none keeps anything.
    pub(super) fn after_pick(encoded: Option<&str>, fields: &[Field]) -> Option<String> {
        let mut marks = Self::parse(encoded)?;
        for field in fields {
            let at = marks.next();
            marks.of(*field).picked = at;
        }
        Some(marks.encoded())
    }
}

/// A message on its way to a session
/// ([`super::ComposerPrefsStore::sending`]): when it was handed over, and
/// when the session's model and effort were last picked by then. Dropped,
/// it is no longer on its way.
pub(crate) struct Sending {
    db: Arc<Db>,
    pub(super) source: Source,
    pub(super) session_id: String,
    pub(super) key: String,
    /// Where it stands on the session's count, and what it found picked;
    /// `None` when its marks could not be written, and it keeps nothing.
    on: Option<On>,
}

#[derive(Debug, Clone, Copy)]
struct On {
    at: u64,
    model: u64,
    effort: u64,
}

impl Sending {
    pub(super) fn new(db: Arc<Db>, source: Source, session_id: &str, key: String) -> Self {
        let on = db.write_immediate(|tx| {
            let mut marks = Marks::parse(kv_get_in(tx, scope::COMPOSER_SENDING, &key)?.as_deref()).unwrap_or_default();
            let at = marks.next();
            marks.waiting += 1;
            kv_set_in(tx, scope::COMPOSER_SENDING, &key, &marks.encoded())?;
            Ok(On {
                at,
                model: marks.model.picked,
                effort: marks.effort.picked,
            })
        });
        let on = on
            .inspect_err(|error| tracing::warn!(key = %key, %error, "cannot mark a message on its way; its settings will not be kept"))
            .ok();
        Self {
            db,
            source,
            session_id: session_id.to_string(),
            key,
            on,
        }
    }

    /// What it keeps of the marks stored as `encoded`, field by field
    /// ([`Keeping::keeps`]).
    pub(super) fn keeping(&self, encoded: Option<&str>) -> Keeping {
        Keeping {
            on: self.on,
            marks: Marks::parse(encoded),
            changed: false,
        }
    }
}

/// A message settling against its session's marks, in the transaction that
/// writes the session's row.
pub(super) struct Keeping {
    on: Option<On>,
    marks: Option<Marks>,
    changed: bool,
}

impl Keeping {
    /// Whether the message's own `field` is kept: nothing was picked in it
    /// since the message was handed over, and no message handed over after
    /// it had its own kept there first. When it is, it is marked as this
    /// message's.
    pub(super) fn keeps(&mut self, field: Field) -> bool {
        let (Some(on), Some(marks)) = (self.on, self.marks.as_mut()) else {
            return false;
        };
        let picked = match field {
            Field::Model => on.model,
            Field::Effort => on.effort,
        };
        let mark = marks.of(field);
        if mark.picked != picked || mark.kept > on.at {
            return false;
        }
        mark.kept = on.at;
        self.changed = true;
        true
    }

    /// The marks to store back, when the message kept anything.
    pub(super) fn encoded(&self) -> Option<String> {
        self.changed.then(|| self.marks.as_ref().map(Marks::encoded)).flatten()
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        if self.on.is_none() {
            return;
        }
        let key = &self.key;
        let left = self.db.write_immediate(|tx| {
            let Some(mut marks) = Marks::parse(kv_get_in(tx, scope::COMPOSER_SENDING, key)?.as_deref()) else {
                return Ok(());
            };
            marks.waiting = marks.waiting.saturating_sub(1);
            if marks.waiting == 0 {
                kv_remove_in(tx, scope::COMPOSER_SENDING, key)
            } else {
                kv_set_in(tx, scope::COMPOSER_SENDING, key, &marks.encoded())
            }
        });
        if let Err(error) = left {
            tracing::warn!(key = %key, %error, "cannot mark a message no longer on its way");
        }
    }
}
