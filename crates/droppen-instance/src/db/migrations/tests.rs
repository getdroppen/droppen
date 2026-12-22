use super::*;
use crate::db::Db;

/// A database exactly as the release before this one left it: the ladder up
/// to `at`, and `user_version` to match. `SCHEMA` is append-only, so its
/// first `at` entries *are* what that binary shipped.
fn database_at(path: &std::path::Path, at: usize) -> Connection {
    let conn = Connection::open(path).expect("open");
    for step in &SCHEMA[..at] {
        conn.execute_batch(step).expect("a step this binary already shipped");
    }
    conn.pragma_update(None, "user_version", at as i64).expect("version");
    conn
}

fn version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0)).expect("version")
}

/// The upgrade this slice ships, on a database with rows already in it.
///
/// `owned_sessions` is `STRICT, WITHOUT ROWID`, which is the declaration
/// worth naming: SQLite refuses `ADD COLUMN` for a column that is `NOT NULL`
/// without a default, `UNIQUE` or part of the primary key, and `server_id`
/// is none of those — so the rows already there keep their bytes and gain a
/// `NULL`.
#[test]
fn a_database_at_step_two_gains_the_column_and_keeps_its_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 2);
        conn.execute("INSERT INTO owned_sessions (source, session_id) VALUES ('claude', 'before')", [])
            .expect("a row the previous release wrote");
        assert_eq!(version(&conn), 2);
    }

    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64, "the ladder ran to the top");

    let (id, server): (String, Option<String>) = db
        .read(|conn| {
            conn.query_row("SELECT session_id, server_id FROM owned_sessions", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
        })
        .expect("the row is still there");
    assert_eq!(id, "before", "the migration moved nothing");
    assert_eq!(server, None, "and left the new column empty rather than guessing");

    // The identity table arrives empty; `crate::identity` is what fills it.
    let identities: i64 = db
        .read(|conn| conn.query_row("SELECT count(*) FROM server_identity", [], |row| row.get(0)))
        .expect("count");
    assert_eq!(identities, 0);
}

/// Step 4 lands the limit log and the rests on a database the previous
/// release left at step 3, and touches nothing it already held.
#[test]
fn a_database_at_step_three_gains_the_limit_tables() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 3);
        conn.execute("INSERT INTO kv (scope, key, value) VALUES ('t', 'k', 'v')", [])
            .expect("a row the previous release wrote");
    }
    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64);
    let (rests, events, kept): (i64, i64, i64) = db
        .read(|conn| {
            Ok((
                conn.query_row("SELECT count(*) FROM account_rest", [], |row| row.get(0))?,
                conn.query_row("SELECT count(*) FROM account_limit_events", [], |row| row.get(0))?,
                conn.query_row("SELECT count(*) FROM kv", [], |row| row.get(0))?,
            ))
        })
        .expect("both tables exist");
    assert_eq!((rests, events, kept), (0, 0, 1));
}

/// Step 5 removes the rests v0.2.69 wrote from a `seven_day_overage_included`
/// event as if it covered the whole account, and nothing else.
#[test]
fn a_database_at_step_four_loses_only_the_misread_weekly_rests() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 4);
        for (account, scope, class, reason) in [
            ("a", "all", "weekly", "rate_limit_event: seven_day_overage_included window rejected"),
            ("b", "all", "weekly", "rate_limit_event: seven_day window rejected"),
            ("a", "fable", "weekly", "You've reached your Fable limit."),
            ("c", "all", "session", "rate_limit_event: seven_day_overage_included window rejected"),
        ] {
            conn.execute(
                "INSERT INTO account_rest (account_id, scope, class, until_ms, reason, source, observed_ms)
                     VALUES (?1, ?2, ?3, 1, ?4, 'claude:rate_limit_event', 1)",
                (account, scope, class, reason),
            )
            .expect("a rest v0.2.69 wrote");
        }
    }
    let db = Db::open(&path);
    let left: Vec<(String, String, String)> = db
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT account_id, scope, class FROM account_rest ORDER BY account_id, scope")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            rows.collect()
        })
        .expect("read");
    let left: Vec<(&str, &str, &str)> = left.iter().map(|(a, s, c)| (a.as_str(), s.as_str(), c.as_str())).collect();
    assert_eq!(
        left,
        vec![("a", "fable", "weekly"), ("b", "all", "weekly"), ("c", "all", "session")],
        "only the weekly/all rest that names the overage window goes"
    );
}

/// Step 6 adds the rotation log to a database the previous release left at
/// step 5, and leaves the rests it already held alone.
#[test]
fn a_database_at_step_five_gains_the_rotation_log() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 5);
        conn.execute(
            "INSERT INTO account_rest (account_id, scope, class, until_ms, reason, source, observed_ms)
                 VALUES ('a', 'all', 'session', 1, 'You''ve hit your session limit', 'claude:result', 1)",
            [],
        )
        .expect("a rest the previous release wrote");
    }
    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64);
    let (rotations, rests): (i64, i64) = db
        .read(|conn| {
            Ok((
                conn.query_row("SELECT count(*) FROM session_rotations", [], |row| row.get(0))?,
                conn.query_row("SELECT count(*) FROM account_rest", [], |row| row.get(0))?,
            ))
        })
        .expect("the new table exists");
    assert_eq!((rotations, rests), (0, 1));
}

/// Step 7 adds the idempotent-send table to a database the previous
/// release left at step 6, and leaves the rotation log alone.
#[test]
fn a_database_at_step_six_gains_the_client_message_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 6);
        conn.execute(
            "INSERT INTO session_rotations
                     (session_id, at_ms, from_account, from_label, to_account, to_label,
                      class, scope, until_ms, interrupted_tasks, outcome)
                 VALUES ('s', 1, 'a', 'A', 'b', 'B', 'session', 'all', NULL, 0, 'switched')",
            [],
        )
        .expect("a rotation the previous release wrote");
    }
    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64);
    let (messages, rotations): (i64, i64) = db
        .read(|conn| {
            Ok((
                conn.query_row("SELECT count(*) FROM client_messages", [], |row| row.get(0))?,
                conn.query_row("SELECT count(*) FROM session_rotations", [], |row| row.get(0))?,
            ))
        })
        .expect("the new table exists");
    assert_eq!((messages, rotations), (0, 1));
}

/// Step 8 gives every screen a revision, starting the rows the previous
/// release wrote at 1, and an insert that does not name the column — the
/// one the `.prev` binary makes — still lands, at 1.
#[test]
fn a_database_at_step_seven_gains_screen_revisions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 7);
        conn.execute("INSERT INTO screens (id, ordinal, payload) VALUES ('old', 0, '{}')", [])
            .expect("a screen the previous release wrote");
    }
    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64);
    db.commit("a row from an older binary", |tx| {
        tx.execute("INSERT INTO screens (id, ordinal, payload) VALUES ('older', 1, '{}')", [])?;
        Ok(())
    });
    let revisions: Vec<(String, i64)> = db
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT id, revision FROM screens ORDER BY ordinal")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect()
        })
        .expect("the column exists");
    assert_eq!(revisions, vec![("old".to_string(), 1), ("older".to_string(), 1)]);
}

/// Step 10 adds the question table to a database the previous release left
/// at step 9, and leaves the rotation log alone.
#[test]
fn a_database_at_step_nine_gains_the_question_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 9);
        conn.execute(
            "INSERT INTO session_rotations
                     (session_id, at_ms, from_account, from_label, to_account, to_label,
                      class, scope, until_ms, interrupted_tasks, outcome, trigger_kind)
                 VALUES ('s', 1, 'a', 'A', 'b', 'B', 'session', 'all', NULL, 0, 'switched', 'ahead')",
            [],
        )
        .expect("a rotation the previous release wrote");
    }
    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64);
    let (questions, rotations): (i64, i64) = db
        .read(|conn| {
            Ok((
                conn.query_row("SELECT count(*) FROM session_questions", [], |row| row.get(0))?,
                conn.query_row("SELECT count(*) FROM session_rotations", [], |row| row.get(0))?,
            ))
        })
        .expect("the new table exists");
    assert_eq!((questions, rotations), (0, 1));
}

/// Step 13 adds `agent_audit_log` to a database left at step 12 without
/// disturbing existing permission rows.
#[test]
fn a_database_at_step_twelve_gains_the_agent_audit_log_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 12);
        conn.execute(
            "INSERT INTO session_permissions
                     (request_id, session_id, title, options, state, created_ms, updated_ms)
                 VALUES ('perm-1', 'sess-1', 'Bash', '[]', 'pending', 1, 1)",
            [],
        )
        .expect("a permission row from step 12");
    }
    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64);
    let (audits, perms): (i64, i64) = db
        .read(|conn| {
            Ok((
                conn.query_row("SELECT count(*) FROM agent_audit_log", [], |row| row.get(0))?,
                conn.query_row("SELECT count(*) FROM session_permissions", [], |row| row.get(0))?,
            ))
        })
        .expect("both tables exist");
    assert_eq!((audits, perms), (0, 1));
}

/// Step 14 adds `mcp_servers` to a database left at step 13 without
/// disturbing existing audit log rows.
#[test]
fn a_database_at_step_thirteen_gains_the_mcp_servers_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 13);
        conn.execute(
            "INSERT INTO agent_audit_log
                     (created_ms, caller_ref, action, target_ref, request_id, summary, reason, content_sha256)
                 VALUES (1, 'claude/a', 'send_message', 'claude/b', NULL, 'hi', NULL, '00')",
            [],
        )
        .expect("an audit row from step 13");
    }
    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64);
    let (servers, audits): (i64, i64) = db
        .read(|conn| {
            Ok((
                conn.query_row("SELECT count(*) FROM mcp_servers", [], |row| row.get(0))?,
                conn.query_row("SELECT count(*) FROM agent_audit_log", [], |row| row.get(0))?,
            ))
        })
        .expect("both tables exist");
    assert_eq!((servers, audits), (0, 1));
}

/// Step 16 adds `voice_providers` to a database left at step 15 without
/// disturbing the MCP server rows before it.
#[test]
fn a_database_at_step_fifteen_gains_the_voice_providers_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 15);
        conn.execute("INSERT INTO mcp_servers (id, payload) VALUES ('example', '{}')", [])
            .expect("an MCP server row from step 14");
    }
    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64);
    let (providers, servers): (i64, i64) = db
        .read(|conn| {
            Ok((
                conn.query_row("SELECT count(*) FROM voice_providers", [], |row| row.get(0))?,
                conn.query_row("SELECT count(*) FROM mcp_servers", [], |row| row.get(0))?,
            ))
        })
        .expect("both tables exist");
    assert_eq!((providers, servers), (0, 1));
}

/// Step 17 adds the schedule tables beside `scheduled_tasks`, and leaves that
/// table's rows exactly as the previous release wrote them: they are what an
/// older binary reads after a demotion, and the new store imports them by id.
#[test]
fn a_database_at_step_sixteen_gains_the_schedule_tables_and_keeps_its_tasks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 16);
        conn.execute("INSERT INTO scheduled_tasks (id, payload) VALUES ('t1', '{\"id\":\"t1\"}')", [])
            .expect("a task the previous release wrote");
    }
    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64);
    let (schedules, runs, legacy): (i64, i64, String) = db
        .read(|conn| {
            Ok((
                conn.query_row("SELECT count(*) FROM schedules", [], |row| row.get(0))?,
                conn.query_row("SELECT count(*) FROM schedule_runs", [], |row| row.get(0))?,
                conn.query_row("SELECT payload FROM scheduled_tasks WHERE id = 't1'", [], |row| row.get(0))?,
            ))
        })
        .expect("all three tables exist");
    assert_eq!((schedules, runs), (0, 0), "the step creates tables and moves nothing");
    assert_eq!(legacy, "{\"id\":\"t1\"}", "the old row keeps its bytes");
}

/// The binary before the schedule tables runs against a database that has
/// them: it reads a newer `user_version`, carries on, and its own table is
/// still readable and writable while the new ones go unread.
#[test]
fn the_release_before_schedules_still_runs_against_a_database_that_has_them() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    Db::open(&path).commit("a schedule from the new binary", |tx| {
        tx.execute(
            "INSERT INTO schedules (id, state, action_kind, created_ms, updated_ms, payload) VALUES ('s1', 'active', 'start_session', 1, 1, '{}')",
            [],
        )?;
        Ok(())
    });

    let mut old = Connection::open(&path).expect("open");
    apply(&mut old, &SCHEMA[..16]).expect("the older binary opens it rather than refusing");
    assert_eq!(version(&old), SCHEMA.len() as i64, "and leaves the version where it found it");
    old.execute("DELETE FROM scheduled_tasks", []).expect("its whole-table rewrite");
    old.execute("INSERT INTO scheduled_tasks (id, payload) VALUES ('t2', '{}')", [])
        .expect("its insert");
    let kept: i64 = old.query_row("SELECT count(*) FROM schedules", [], |row| row.get(0)).expect("read");
    assert_eq!(kept, 1, "the rewrite of its own table leaves the new one alone");
}

/// The release gate: the binary this one replaces must still work against
/// the database this one migrated.
///
/// The server's `supervisor` demotes to `.prev` after three fast failures, so a
/// migration that made the old binary refuse to run would take the whole
/// machine down rather than one release. The old binary is modelled by its
/// own schema — the first two steps — which is exactly what it holds.
#[test]
fn the_previous_release_still_reads_a_database_this_one_migrated() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    Db::open(&path).commit("a row from the new binary", |tx| {
        tx.execute(
            "INSERT INTO owned_sessions (source, session_id, server_id) VALUES ('claude', 'after', 'alice')",
            [],
        )?;
        Ok(())
    });

    let mut old = Connection::open(&path).expect("open");
    let previous = &SCHEMA[..2];
    apply(&mut old, previous).expect("the older binary opens it rather than refusing");
    assert_eq!(version(&old), SCHEMA.len() as i64, "and leaves the version where it found it");

    // Its own query, spelled as it spells it: no `server_id`, so the column
    // it has never heard of goes unread.
    let ids: Vec<String> = old
        .prepare("SELECT session_id FROM owned_sessions WHERE source = 'claude'")
        .and_then(|mut stmt| stmt.query_map([], |row| row.get(0)).map(|rows| rows.filter_map(Result::ok).collect()))
        .expect("read");
    assert_eq!(ids, vec!["after".to_string()], "the row this binary wrote reads back whole");

    // And it can still write one, leaving the column it does not know about
    // to its default.
    old.execute(
        "INSERT INTO owned_sessions (source, session_id) VALUES ('codex', 'from-the-old-binary')",
        [],
    )
    .expect("the old binary's insert names the columns it knows");
    let null: Option<String> = old
        .query_row(
            "SELECT server_id FROM owned_sessions WHERE session_id = 'from-the-old-binary'",
            [],
            |row| row.get(0),
        )
        .expect("read");
    assert_eq!(null, None);
}

#[test]
fn negative_user_version_is_rejected_instead_of_skipping_migrations() {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    conn.pragma_update(None, "user_version", -1i64).expect("set negative version");
    let err = apply(&mut conn, SCHEMA).expect_err("negative user_version must fail");
    assert!(err.to_string().contains("negative PRAGMA user_version"), "{err}");
    assert_eq!(version(&conn), -1, "version must not be silently stamped as latest");
}

#[test]
fn step_fifteen_enforces_at_most_one_local_account_per_provider() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    let db = Db::open(&path);
    assert_eq!(db.user_version(), SCHEMA.len() as i64);

    // One local account per distinct provider is allowed (plus any number of non-local accounts).
    db.write(|conn| {
        conn.execute(
            "INSERT INTO accounts (id, payload) VALUES ('c1', '{\"kind\":\"local\",\"provider\":\"claude\"}')",
            [],
        )?;
        conn.execute(
            "INSERT INTO accounts (id, payload) VALUES ('x1', '{\"kind\":\"local\",\"provider\":\"codex\"}')",
            [],
        )?;
        conn.execute(
            "INSERT INTO accounts (id, payload) VALUES ('a1', '{\"kind\":\"local\",\"provider\":\"agy\"}')",
            [],
        )?;
        conn.execute(
            "INSERT INTO accounts (id, payload) VALUES ('c2', '{\"kind\":\"oauth_token\",\"provider\":\"claude\"}')",
            [],
        )?;
        conn.execute(
            "INSERT INTO accounts (id, payload) VALUES ('c3', '{\"kind\":\"oauth_token\",\"provider\":\"claude\"}')",
            [],
        )?;
        Ok(())
    })
    .expect("distinct providers and non-local accounts succeed");

    // A second local row for the same provider (explicit or implicit default 'claude') is rejected.
    let dup_explicit = db.write(|conn| {
        conn.execute(
            "INSERT INTO accounts (id, payload) VALUES ('c-dup', '{\"kind\":\"local\",\"provider\":\"claude\"}')",
            [],
        )?;
        Ok(())
    });
    assert!(dup_explicit.is_err(), "second claude local row must violate unique index");

    let dup_implicit = db.write(|conn| {
        conn.execute("INSERT INTO accounts (id, payload) VALUES ('c-dup2', '{\"kind\":\"local\"}')", [])?;
        Ok(())
    });
    assert!(
        dup_implicit.is_err(),
        "second local row omitting provider (coalesced to claude) must violate unique index"
    );
}
