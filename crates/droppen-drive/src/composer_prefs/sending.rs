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
//!
//! The messages on their way are counted by the run of the server that
//! handed each over ([`Run`]), so that what a run left counted when it
//! stopped without settling them, as when it crashed, can be told from what
//! another server still has on its way, and forgotten
//! ([`super::ComposerPrefsStore::reclaim_exited_runs`]).

use std::sync::{Arc, OnceLock};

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
/// goes up, how many messages each run has on their way, and each field's
/// marks.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Marks {
    count: u64,
    waiting: Vec<Waiting>,
    model: Mark,
    effort: Mark,
}

/// How many messages one run of a server has on their way to the session,
/// and whose run it is, when that was known as they were handed over.
#[derive(Debug, Serialize, Deserialize)]
struct Waiting {
    owner: Option<String>,
    run: String,
    count: u64,
}

impl Waiting {
    fn of(&self, run: &Run) -> bool {
        self.run == run.id
    }
}

/// One run of a server: an id minted as the run's store is
/// ([`super::ComposerPrefsStore::new`]), and the server it is a run of, once
/// that server holds its instance's lock and knows who it is.
#[derive(Debug)]
pub(super) struct Run {
    /// The server's identity: the uuid its instance keeps in its own
    /// database ([`droppen_instance::identity`]). Not its name: two servers
    /// of one name, each with a data directory of its own, share the state
    /// database these marks are in.
    pub(super) owner: OnceLock<String>,
    pub(super) id: String,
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

    /// One more message of `run`'s on its way.
    fn one_more(&mut self, run: &Run) {
        let owner = run.owner.get().cloned();
        match self.waiting.iter_mut().find(|waiting| waiting.of(run)) {
            Some(waiting) => {
                waiting.count += 1;
                if waiting.owner.is_none() {
                    waiting.owner = owner;
                }
            }
            None => self.waiting.push(Waiting {
                owner,
                run: run.id.clone(),
                count: 1,
            }),
        }
    }

    /// One message of `run`'s no longer on its way.
    fn one_less(&mut self, run: &Run) {
        if let Some(at) = self.waiting.iter().position(|waiting| waiting.of(run)) {
            self.waiting[at].count = self.waiting[at].count.saturating_sub(1);
            if self.waiting[at].count == 0 {
                self.waiting.remove(at);
            }
        }
    }

    /// Forget what `owner`'s runs but `run` have on their way; whether there
    /// was any. What no known server handed over is kept.
    fn forget_other_runs(&mut self, run: &Run, owner: &str) -> bool {
        let before = self.waiting.len();
        self.waiting
            .retain(|waiting| waiting.owner.as_deref() != Some(owner) || waiting.run == run.id);
        self.waiting.len() != before
    }

    /// The marks to store back, or none to store once no message is on its
    /// way.
    fn stored(&self) -> Option<String> {
        (!self.waiting.is_empty()).then(|| self.encoded())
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
    run: Arc<Run>,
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
    pub(super) fn new(db: Arc<Db>, run: Arc<Run>, source: Source, session_id: &str, key: String) -> Self {
        let on = db.write_immediate(|tx| {
            let mut marks = Marks::parse(kv_get_in(tx, scope::COMPOSER_SENDING, &key)?.as_deref()).unwrap_or_default();
            let at = marks.next();
            marks.one_more(&run);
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
            run,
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
            marks.one_less(&self.run);
            match marks.stored() {
                Some(marks) => kv_set_in(tx, scope::COMPOSER_SENDING, key, &marks),
                None => kv_remove_in(tx, scope::COMPOSER_SENDING, key),
            }
        });
        if let Err(error) = left {
            tracing::warn!(key = %key, %error, "cannot mark a message no longer on its way");
        }
    }
}

impl super::ComposerPrefsStore {
    /// Forget the messages this server's earlier runs left on their way,
    /// which they stopped without settling (a crash, or a write that failed
    /// as one settled): counted still, they would keep their sessions' marks
    /// for ever. `owner` is this server's identity, the uuid its instance
    /// keeps ([`droppen_instance::identity::ensure`]), which the messages it
    /// hands over are counted under from then on. Returns how many sessions'
    /// marks changed.
    ///
    /// For the server that holds its instance's lock only, once it does: its
    /// other runs have ended then. Another server's are left alone, as they
    /// may still have messages on their way, one of the same name with a
    /// data directory of its own included; and so are those of a server
    /// that never knew who it was, whose runs cannot be told apart.
    pub fn reclaim_exited_runs(&self, owner: &str) -> usize {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let db = self.db();
        let run = &self.run;
        let owner = run.owner.get_or_init(|| owner.to_string());
        let mut forgotten = 0;
        for key in db.kv_scope(scope::COMPOSER_SENDING).into_keys() {
            let changed = db.write_immediate(|tx| {
                let Some(mut marks) = Marks::parse(kv_get_in(tx, scope::COMPOSER_SENDING, &key)?.as_deref()) else {
                    return Ok(false);
                };
                if !marks.forget_other_runs(run, owner) {
                    return Ok(false);
                }
                match marks.stored() {
                    Some(marks) => kv_set_in(tx, scope::COMPOSER_SENDING, &key, &marks)?,
                    None => kv_remove_in(tx, scope::COMPOSER_SENDING, &key)?,
                }
                Ok(true)
            });
            match changed {
                Ok(true) => forgotten += 1,
                Ok(false) => {}
                Err(error) => tracing::warn!(key = %key, %error, "cannot forget the messages an earlier run left on their way"),
            }
        }
        forgotten
    }
}
