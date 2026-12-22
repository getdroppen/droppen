//! Schedule rows (`schedules`), their runs (`schedule_runs`), and the rows an
//! older binary reads for its scheduled tasks (`scheduled_tasks`).
//!
//! Low-level SQLite only. What a schedule means, when it fires and which of
//! them an older binary is shown live in `droppen-drive::schedule`; this module
//! hands it rows and a transaction to change them in. All three tables are
//! reached through one [`Schedules`] handle so a change to a schedule, its
//! runs and its older-binary row lands in a single transaction.

use rusqlite::{Connection, OptionalExtension, Row};

use super::Db;

/// The result type of every call here.
pub type StoreResult<T> = rusqlite::Result<T>;

/// How many runs a schedule keeps: the newest ones, the rest trimmed as each
/// new one is written.
pub const RUNS_KEPT_PER_SCHEDULE: usize = 200;

/// One `schedules` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleRow {
    /// Primary key.
    pub id: String,
    /// `active`, `paused`, `completed`, `expired`, or a newer binary's word.
    pub state: String,
    /// When it next fires, in milliseconds since the epoch.
    pub next_run_ms: Option<i64>,
    /// The action's tag.
    pub action_kind: String,
    /// The session the action is addressed to, when it is addressed to one.
    pub target_ref: Option<String>,
    /// When it was created.
    pub created_ms: i64,
    /// When its definition last changed.
    pub updated_ms: i64,
    /// When it completed or expired.
    pub finished_ms: Option<i64>,
    /// The definition, as JSON.
    pub payload: String,
}

/// One `schedule_runs` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRow {
    /// Primary key.
    pub id: String,
    /// The schedule it belongs to.
    pub schedule_id: String,
    /// The time it was for.
    pub scheduled_ms: i64,
    /// When it was acted on.
    pub fired_ms: i64,
    /// What it did.
    pub status: String,
    /// The session it started, or sent its message to.
    pub session_ref: Option<String>,
    /// When that session's first turn ended.
    pub finished_ms: Option<i64>,
    /// How that first turn ended.
    pub outcome: Option<String>,
    /// Everything else, as JSON.
    pub payload: String,
}

/// One `scheduled_tasks` row, the shape an older binary reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyRow {
    /// Primary key.
    pub id: String,
    /// The task, as that binary's JSON.
    pub payload: String,
}

const SCHEDULE_COLUMNS: &str = "id, state, next_run_ms, action_kind, target_ref, created_ms, updated_ms, finished_ms, payload";
const RUN_COLUMNS: &str = "id, schedule_id, scheduled_ms, fired_ms, status, session_ref, finished_ms, outcome, payload";

fn schedule_of(row: &Row<'_>) -> rusqlite::Result<ScheduleRow> {
    Ok(ScheduleRow {
        id: row.get(0)?,
        state: row.get(1)?,
        next_run_ms: row.get(2)?,
        action_kind: row.get(3)?,
        target_ref: row.get(4)?,
        created_ms: row.get(5)?,
        updated_ms: row.get(6)?,
        finished_ms: row.get(7)?,
        payload: row.get(8)?,
    })
}

fn run_of(row: &Row<'_>) -> rusqlite::Result<RunRow> {
    Ok(RunRow {
        id: row.get(0)?,
        schedule_id: row.get(1)?,
        scheduled_ms: row.get(2)?,
        fired_ms: row.get(3)?,
        status: row.get(4)?,
        session_ref: row.get(5)?,
        finished_ms: row.get(6)?,
        outcome: row.get(7)?,
        payload: row.get(8)?,
    })
}

/// The three tables, inside one transaction ([`Db::schedules`]).
pub struct Schedules<'t> {
    conn: &'t Connection,
}

impl Schedules<'_> {
    /// Every schedule, oldest first.
    pub fn all(&self) -> StoreResult<Vec<ScheduleRow>> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!("SELECT {SCHEDULE_COLUMNS} FROM schedules ORDER BY rowid"))?;
        let rows = stmt.query_map([], schedule_of)?;
        rows.collect()
    }

    /// One schedule.
    pub fn get(&self, id: &str) -> StoreResult<Option<ScheduleRow>> {
        self.conn
            .query_row(&format!("SELECT {SCHEDULE_COLUMNS} FROM schedules WHERE id = ?1"), [id], schedule_of)
            .optional()
    }

    /// Active schedules whose next run is at or before `now_ms`, soonest first.
    pub fn due(&self, now_ms: i64) -> StoreResult<Vec<ScheduleRow>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {SCHEDULE_COLUMNS} FROM schedules
             WHERE next_run_ms IS NOT NULL AND next_run_ms <= ?1 AND state = 'active'
             ORDER BY next_run_ms"
        ))?;
        let rows = stmt.query_map([now_ms], schedule_of)?;
        rows.collect()
    }

    /// How many schedules are neither completed nor expired, a newer binary's
    /// states included.
    pub fn unfinished_count(&self) -> StoreResult<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT count(*) FROM schedules WHERE state NOT IN ('completed', 'expired')", [], |row| {
                row.get(0)
            })?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Ids of completed or expired schedules that finished before `cutoff_ms`.
    pub fn finished_before(&self, cutoff_ms: i64) -> StoreResult<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id FROM schedules WHERE state IN ('completed', 'expired') AND finished_ms IS NOT NULL AND finished_ms < ?1")?;
        let rows = stmt.query_map([cutoff_ms], |row| row.get(0))?;
        rows.collect()
    }

    /// Insert a schedule, or change it in place: an existing row keeps its
    /// `rowid`, so the list keeps its order, and its `created_ms`.
    pub fn put(&self, row: &ScheduleRow) -> StoreResult<()> {
        self.conn.execute(
            "INSERT INTO schedules (id, state, next_run_ms, action_kind, target_ref, created_ms, updated_ms, finished_ms, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 state = excluded.state,
                 next_run_ms = excluded.next_run_ms,
                 action_kind = excluded.action_kind,
                 target_ref = excluded.target_ref,
                 updated_ms = excluded.updated_ms,
                 finished_ms = excluded.finished_ms,
                 payload = excluded.payload",
            rusqlite::params![
                row.id,
                row.state,
                row.next_run_ms,
                row.action_kind,
                row.target_ref,
                row.created_ms,
                row.updated_ms,
                row.finished_ms,
                row.payload
            ],
        )?;
        Ok(())
    }

    /// Remove a schedule and every run it has. Says whether it was there.
    pub fn delete(&self, id: &str) -> StoreResult<bool> {
        self.conn.execute("DELETE FROM schedule_runs WHERE schedule_id = ?1", [id])?;
        Ok(self.conn.execute("DELETE FROM schedules WHERE id = ?1", [id])? > 0)
    }

    /// Write a run, new or changed, and trim its schedule to the newest
    /// [`RUNS_KEPT_PER_SCHEDULE`].
    pub fn put_run(&self, run: &RunRow) -> StoreResult<()> {
        self.conn.execute(
            "INSERT INTO schedule_runs (id, schedule_id, scheduled_ms, fired_ms, status, session_ref, finished_ms, outcome, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 status = excluded.status,
                 session_ref = excluded.session_ref,
                 finished_ms = excluded.finished_ms,
                 outcome = excluded.outcome,
                 payload = excluded.payload",
            rusqlite::params![
                run.id,
                run.schedule_id,
                run.scheduled_ms,
                run.fired_ms,
                run.status,
                run.session_ref,
                run.finished_ms,
                run.outcome,
                run.payload
            ],
        )?;
        self.conn.execute(
            "DELETE FROM schedule_runs WHERE schedule_id = ?1 AND id IN (
                 SELECT id FROM schedule_runs WHERE schedule_id = ?1
                 ORDER BY fired_ms DESC, rowid DESC LIMIT -1 OFFSET ?2)",
            rusqlite::params![run.schedule_id, RUNS_KEPT_PER_SCHEDULE as i64],
        )?;
        Ok(())
    }

    /// One run.
    pub fn run(&self, id: &str) -> StoreResult<Option<RunRow>> {
        self.conn
            .query_row(&format!("SELECT {RUN_COLUMNS} FROM schedule_runs WHERE id = ?1"), [id], run_of)
            .optional()
    }

    /// A schedule's newest run, or its newest with `status`.
    pub fn newest_run(&self, schedule_id: &str, status: Option<&str>) -> StoreResult<Option<RunRow>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {RUN_COLUMNS} FROM schedule_runs
                     WHERE schedule_id = ?1 AND (?2 IS NULL OR status = ?2)
                     ORDER BY fired_ms DESC, rowid DESC LIMIT 1"
                ),
                rusqlite::params![schedule_id, status],
                run_of,
            )
            .optional()
    }

    /// A schedule's newest run whose message was handed to `session_ref`
    /// (`delivered`, or `queued` there).
    pub fn newest_message_run(&self, schedule_id: &str, session_ref: &str) -> StoreResult<Option<RunRow>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {RUN_COLUMNS} FROM schedule_runs
                     WHERE schedule_id = ?1 AND session_ref = ?2 AND status IN ('delivered', 'queued')
                     ORDER BY fired_ms DESC, rowid DESC LIMIT 1"
                ),
                [schedule_id, session_ref],
                run_of,
            )
            .optional()
    }

    /// A schedule's runs, newest first, fired before `before_ms` when given.
    pub fn runs(&self, schedule_id: &str, before_ms: Option<i64>, limit: usize) -> StoreResult<Vec<RunRow>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {RUN_COLUMNS} FROM schedule_runs
             WHERE schedule_id = ?1 AND (?2 IS NULL OR fired_ms < ?2)
             ORDER BY fired_ms DESC, rowid DESC LIMIT ?3"
        ))?;
        let rows = stmt.query_map(rusqlite::params![schedule_id, before_ms, limit as i64], run_of)?;
        rows.collect()
    }

    /// The newest run that started `session_ref` and has no first-turn end
    /// yet, or only the one a sweep guessed (`exited`).
    pub fn open_run_of_session(&self, session_ref: &str) -> StoreResult<Option<RunRow>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {RUN_COLUMNS} FROM schedule_runs
                     WHERE session_ref = ?1 AND status = 'started' AND (finished_ms IS NULL OR outcome = 'exited')
                     ORDER BY fired_ms DESC, rowid DESC LIMIT 1"
                ),
                [session_ref],
                run_of,
            )
            .optional()
    }

    /// Started runs fired since `since_ms` whose first turn has not ended.
    pub fn open_runs_since(&self, since_ms: i64) -> StoreResult<Vec<RunRow>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {RUN_COLUMNS} FROM schedule_runs
             WHERE fired_ms >= ?1 AND status = 'started' AND finished_ms IS NULL
             ORDER BY fired_ms"
        ))?;
        let rows = stmt.query_map([since_ms], run_of)?;
        rows.collect()
    }

    /// The newest started run that started `session_ref`.
    pub fn newest_run_of_session(&self, session_ref: &str) -> StoreResult<Option<RunRow>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {RUN_COLUMNS} FROM schedule_runs
                     WHERE session_ref = ?1 AND status = 'started'
                     ORDER BY fired_ms DESC, rowid DESC LIMIT 1"
                ),
                [session_ref],
                run_of,
            )
            .optional()
    }

    /// Started runs whose session is still to be archived once a turn of it
    /// is over (their payload's `archive` is `pending`), oldest first.
    pub fn runs_waiting_to_archive(&self) -> StoreResult<Vec<RunRow>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {RUN_COLUMNS} FROM schedule_runs
             WHERE session_ref IS NOT NULL AND status = 'started'
               AND json_valid(payload) AND json_extract(payload, '$.archive') = 'pending'
             ORDER BY fired_ms"
        ))?;
        let rows = stmt.query_map([], run_of)?;
        rows.collect()
    }

    /// Remove every run fired before `cutoff_ms`; says how many.
    pub fn delete_runs_before(&self, cutoff_ms: i64) -> StoreResult<usize> {
        self.conn.execute("DELETE FROM schedule_runs WHERE fired_ms < ?1", [cutoff_ms])
    }

    /// Every row an older binary reads, in its order.
    pub fn legacy_rows(&self) -> StoreResult<Vec<LegacyRow>> {
        let mut stmt = self.conn.prepare_cached("SELECT id, payload FROM scheduled_tasks ORDER BY rowid")?;
        let rows = stmt.query_map([], |row| {
            Ok(LegacyRow {
                id: row.get(0)?,
                payload: row.get(1)?,
            })
        })?;
        rows.collect()
    }

    /// Write an older binary's row, keeping its place in that binary's list.
    pub fn put_legacy(&self, row: &LegacyRow) -> StoreResult<()> {
        self.conn.execute(
            "INSERT INTO scheduled_tasks (id, payload) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET payload = excluded.payload",
            (&row.id, &row.payload),
        )?;
        Ok(())
    }

    /// Remove an older binary's row; says whether it was there.
    pub fn delete_legacy(&self, id: &str) -> StoreResult<bool> {
        Ok(self.conn.execute("DELETE FROM scheduled_tasks WHERE id = ?1", [id])? > 0)
    }
}

impl Db {
    /// Read or change schedules, their runs and the older binary's rows, in
    /// one transaction that takes the write lock up front: the callers read a
    /// row, decide, and write it back, and nothing may land in between.
    pub fn schedules<T>(&self, work: impl FnOnce(&Schedules<'_>) -> StoreResult<T>) -> StoreResult<T> {
        self.write_immediate(|tx| work(&Schedules { conn: tx }))
    }

    /// Read them, in one snapshot, without taking the write lock.
    pub fn schedules_read<T>(&self, work: impl FnOnce(&Schedules<'_>) -> StoreResult<T>) -> StoreResult<T> {
        self.write(|tx| work(&Schedules { conn: tx }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(dir.path().join("state.db"));
        (dir, db)
    }

    fn schedule(id: &str, state: &str, next: Option<i64>) -> ScheduleRow {
        ScheduleRow {
            id: id.into(),
            state: state.into(),
            next_run_ms: next,
            action_kind: "start_session".into(),
            target_ref: None,
            created_ms: 1,
            updated_ms: 1,
            finished_ms: None,
            payload: "{}".into(),
        }
    }

    fn run(id: &str, schedule_id: &str, fired_ms: i64) -> RunRow {
        RunRow {
            id: id.into(),
            schedule_id: schedule_id.into(),
            scheduled_ms: fired_ms,
            fired_ms,
            status: "started".into(),
            session_ref: None,
            finished_ms: None,
            outcome: None,
            payload: "{}".into(),
        }
    }

    #[test]
    fn a_changed_schedule_keeps_its_place_and_its_creation_time() {
        let (_dir, db) = db();
        db.schedules(|s| {
            s.put(&schedule("a", "active", None))?;
            s.put(&schedule("b", "active", None))?;
            let mut changed = schedule("a", "paused", Some(5));
            changed.created_ms = 99;
            s.put(&changed)
        })
        .expect("write");
        let all = db.schedules_read(|s| s.all()).expect("read");
        assert_eq!(
            all.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            ["a", "b"],
            "an update is not a re-insert"
        );
        assert_eq!(all[0].state, "paused");
        assert_eq!(all[0].created_ms, 1, "creation is written once");
    }

    #[test]
    fn only_active_schedules_whose_time_came_are_due() {
        let (_dir, db) = db();
        db.schedules(|s| {
            s.put(&schedule("late", "active", Some(10)))?;
            s.put(&schedule("ahead", "active", Some(1_000)))?;
            s.put(&schedule("paused", "paused", Some(10)))?;
            s.put(&schedule("unscheduled", "active", None))?;
            s.put(&schedule("newer", "needs_approval", Some(10)))
        })
        .expect("write");
        let due = db.schedules_read(|s| s.due(100)).expect("read");
        assert_eq!(due.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["late"]);
    }

    #[test]
    fn the_unfinished_count_leaves_out_completed_and_expired() {
        let (_dir, db) = db();
        db.schedules(|s| {
            for (id, state) in [
                ("a", "active"),
                ("b", "paused"),
                ("c", "completed"),
                ("d", "expired"),
                ("e", "needs_approval"),
            ] {
                s.put(&schedule(id, state, None))?;
            }
            Ok(())
        })
        .expect("write");
        assert_eq!(
            db.schedules_read(|s| s.unfinished_count()).expect("count"),
            3,
            "a newer binary's state still counts"
        );
    }

    #[test]
    fn a_schedule_keeps_only_its_newest_runs() {
        let (_dir, db) = db();
        db.schedules(|s| {
            s.put(&schedule("a", "active", None))?;
            s.put_run(&run("other", "b", 0))?;
            for n in 0..(RUNS_KEPT_PER_SCHEDULE as i64 + 5) {
                s.put_run(&run(&format!("r{n}"), "a", n))?;
            }
            Ok(())
        })
        .expect("write");
        let runs = db.schedules_read(|s| s.runs("a", None, 1_000)).expect("read");
        assert_eq!(runs.len(), RUNS_KEPT_PER_SCHEDULE);
        assert_eq!(runs[0].id, format!("r{}", RUNS_KEPT_PER_SCHEDULE + 4), "newest first");
        assert_eq!(runs.last().expect("oldest").id, "r5", "the oldest five went");
        assert_eq!(
            db.schedules_read(|s| s.runs("b", None, 10)).expect("read").len(),
            1,
            "another schedule's runs are untouched"
        );
    }

    #[test]
    fn deleting_a_schedule_takes_its_runs_with_it() {
        let (_dir, db) = db();
        db.schedules(|s| {
            s.put(&schedule("a", "active", None))?;
            s.put_run(&run("r", "a", 1))
        })
        .expect("write");
        assert!(db.schedules(|s| s.delete("a")).expect("delete"));
        assert!(
            !db.schedules(|s| s.delete("a")).expect("delete"),
            "the second time there is nothing to delete"
        );
        assert!(db.schedules_read(|s| s.runs("a", None, 10)).expect("read").is_empty());
    }

    #[test]
    fn a_session_is_matched_to_the_run_that_started_it_until_its_turn_ends() {
        let (_dir, db) = db();
        let mut started = run("r1", "a", 10);
        started.session_ref = Some("claude/s".into());
        db.schedules(|s| s.put_run(&started)).expect("write");
        let open = db.schedules_read(|s| s.open_run_of_session("claude/s")).expect("read");
        assert_eq!(open.map(|run| run.id).as_deref(), Some("r1"));

        started.finished_ms = Some(20);
        started.outcome = Some("exited".into());
        db.schedules(|s| s.put_run(&started)).expect("write");
        assert!(
            db.schedules_read(|s| s.open_run_of_session("claude/s")).expect("read").is_some(),
            "a guessed exit can still be corrected"
        );

        started.outcome = Some("completed".into());
        db.schedules(|s| s.put_run(&started)).expect("write");
        assert!(
            db.schedules_read(|s| s.open_run_of_session("claude/s")).expect("read").is_none(),
            "a later turn is not the first"
        );
    }

    #[test]
    fn a_session_finds_its_newest_run_whatever_its_turn_did() {
        let (_dir, db) = db();
        let mut older = run("r1", "a", 10);
        older.session_ref = Some("claude/s".into());
        let mut newer = run("r2", "a", 20);
        newer.session_ref = Some("claude/s".into());
        newer.finished_ms = Some(25);
        newer.outcome = Some("completed".into());
        let mut other = run("r3", "a", 30);
        other.session_ref = Some("claude/t".into());
        other.payload = r#"{"archive":"pending"}"#.into();
        newer.payload = r#"{"archive":"archived"}"#.into();
        let skipped = RunRow {
            status: "skipped_busy".into(),
            ..run("r4", "a", 40)
        };
        db.schedules(|s| {
            for run in [&older, &newer, &other, &skipped] {
                s.put_run(run)?;
            }
            Ok(())
        })
        .expect("write");
        let newest = db.schedules_read(|s| s.newest_run_of_session("claude/s")).expect("read");
        assert_eq!(newest.map(|run| run.id).as_deref(), Some("r2"));
        let waiting = db.schedules_read(|s| s.runs_waiting_to_archive()).expect("read");
        assert_eq!(
            waiting.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(),
            ["r3"],
            "only a run still to archive its session"
        );
    }

    #[test]
    fn an_older_binarys_row_keeps_its_place_when_rewritten() {
        let (_dir, db) = db();
        db.schedules(|s| {
            s.put_legacy(&LegacyRow {
                id: "a".into(),
                payload: "1".into(),
            })?;
            s.put_legacy(&LegacyRow {
                id: "b".into(),
                payload: "2".into(),
            })?;
            s.put_legacy(&LegacyRow {
                id: "a".into(),
                payload: "3".into(),
            })
        })
        .expect("write");
        let rows = db.schedules_read(|s| s.legacy_rows()).expect("read");
        assert_eq!(
            rows,
            vec![
                LegacyRow {
                    id: "a".into(),
                    payload: "3".into()
                },
                LegacyRow {
                    id: "b".into(),
                    payload: "2".into()
                }
            ]
        );
        assert!(db.schedules(|s| s.delete_legacy("a")).expect("delete"));
    }

    #[test]
    fn old_runs_and_long_finished_schedules_can_be_found_and_removed() {
        let (_dir, db) = db();
        db.schedules(|s| {
            let mut done = schedule("done", "completed", None);
            done.finished_ms = Some(5);
            s.put(&done)?;
            let mut recent = schedule("recent", "expired", None);
            recent.finished_ms = Some(500);
            s.put(&recent)?;
            s.put(&schedule("live", "active", None))?;
            s.put_run(&run("old", "live", 5))?;
            s.put_run(&run("new", "live", 500))
        })
        .expect("write");
        assert_eq!(db.schedules_read(|s| s.finished_before(100)).expect("read"), vec!["done".to_string()]);
        assert_eq!(db.schedules(|s| s.delete_runs_before(100)).expect("delete"), 1);
        assert_eq!(db.schedules_read(|s| s.runs("live", None, 10)).expect("read")[0].id, "new");
    }
}
