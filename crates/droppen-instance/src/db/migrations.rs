//! The schema, as an append-only list of steps.
//!
//! # The rule that matters
//!
//! **Every step is additive: new tables, new nullable columns, new indexes.**
//! Nothing is ever dropped, renamed or retyped.
//!
//! That is not tidiness, it is the only thing standing between a bad upgrade and
//! a machine that never runs remote-hand again. The server's `supervisor` steps down
//! after three fast failures: the new binary's replacement is `.prev`, and after
//! that the baked one, and the backoff between attempts is deliberately never
//! reset. So consider a release that migrates the database and then crashes for
//! some reason of its own. The supervisor falls back to `.prev` — a binary that
//! has never heard of the newest step — and if that one *refused to run against
//! a database it does not fully understand*, it would fail three times too, step
//! down to the baked binary, and fail there for ever.
//!
//! An older binary therefore reads a higher [`user_version`] and simply carries
//! on. It can, because additive-only means everything it knows about is still
//! there and still means what it meant. The columns it has never heard of go
//! unread; the rows it writes leave them at their defaults. This is the same
//! doctrine the JSON envelopes already carried — "only ever written, never
//! branched on" (the server's `schedule`) — pointed at a database instead of a file.
//!
//! # What must never migrate
//!
//! A schema step runs when a database is opened, so the question "who opens a
//! database?" is a security question. One caller deserves naming: `preflight`,
//! the subcommand the server's `selfupdate` makes an *uploaded, not-yet-trusted*
//! binary run against this server's real configuration before promoting it. If
//! that binary opened the state database it would migrate it — and a rollback
//! would then hand the old binary a schema written by a build that was never
//! accepted.
//!
//! It does not, and that is checked rather than assumed: `preflight` loads the
//! configuration, prints a version, and exits (`main.rs`). It builds no
//! `Paths`, touches no store. **Anything added to it later must keep that
//! property.**
//!
//! If a change ever genuinely cannot be additive, the answer is not to break
//! this rule. It is to write the new shape *beside* the old one, teach the new
//! binary to prefer it, and let the next release — once no `.prev` in the field
//! predates it — stop writing the old.
//!
//! [`user_version`]: https://sqlite.org/pragma.html#pragma_user_version

use rusqlite::Connection;

/// Identifies the file as remote-hand's, for anyone holding `file(1)` or a hex
/// editor. Arbitrary, fixed for ever: `0x52 0x48 0x44 0x42` — "RHDB".
pub(crate) const APPLICATION_ID: i32 = 0x5248_4442;

/// Every migration ever written, in order. The database's `user_version` is the
/// count of these that have been applied, so appending to this list is the whole
/// of shipping a schema change.
pub const SCHEMA: &[&str] = &[
    // 1 — the shape every small store folds into.
    //
    // Most of what this module replaces is a map with a handful of keys that is
    // read whole and written whole: the preferences, the archived list, the
    // titles, the seen marks. Those do not each want a bespoke table with a
    // bespoke migration; they want somewhere to put a value and get it back
    // transactionally, next to the other stores, under one `fsync`. `scope`
    // names the store, `key` names the row within it.
    //
    // Where a store has real structure — a run in flight, a scheduled task, an
    // account — it gets a table of its own in a later step, because those are
    // the ones something will eventually want to query rather than fetch.
    "CREATE TABLE IF NOT EXISTS kv (
         scope      TEXT    NOT NULL,
         key        TEXT    NOT NULL,
         value      TEXT    NOT NULL,
         updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
         PRIMARY KEY (scope, key)
     ) STRICT, WITHOUT ROWID",
    // 2 — the stores with enough structure to be asked a question.
    //
    // The column-versus-payload split here is deliberate and worth stating,
    // because the obvious reading of "migrate to SQLite" is to shred every
    // struct into columns and it would be a mistake. **A field becomes a column
    // when something queries, sorts or constrains on it; everything else stays
    // in `payload` as the JSON the store already serialises.**
    //
    // The reason is blast radius. These records are `serde` types with a decade
    // of accumulated `#[serde(default)]` and tolerant-reader behaviour that is
    // load-bearing — `RunRecord`'s fingerprint field cost a P0 the last time its
    // absence was read as a value rather than as silence. Shredding them into
    // columns would rewrite all of that by hand, in a change that cannot be
    // tested on this machine. Keeping the payload opaque means the record's
    // meaning is still decided by exactly one piece of code, the one that has
    // always decided it, and this module only supplies the transaction and the
    // key.
    //
    // It also keeps the promise the module note makes: a column nobody selects
    // is a column an older binary need never have heard of.
    "CREATE TABLE IF NOT EXISTS accounts (
         id      TEXT NOT NULL PRIMARY KEY,
         payload TEXT NOT NULL
     ) STRICT;

     -- Which account each session is bound to: 35 rows today, one more per
     -- session for ever. A row rather than a key in the accounts document,
     -- because binding a session must not rewrite every account's secrets.
     CREATE TABLE IF NOT EXISTS session_accounts (
         session_id TEXT NOT NULL PRIMARY KEY,
         account_id TEXT NOT NULL
     ) STRICT;

     -- Local login. The one store with a genuinely unguarded cross-process
     -- writer today: `remote-hand-server user add` runs while a server holds
     -- the instance lock, by design, and neither takes anything the other
     -- respects.
     CREATE TABLE IF NOT EXISTS users (
         name       TEXT    NOT NULL PRIMARY KEY,
         hash       TEXT    NOT NULL,
         created_at INTEGER NOT NULL DEFAULT (unixepoch())
     ) STRICT;

     -- Issued bearer tokens, by digest. `expires_at` is a column and not part
     -- of the payload because expiry is the one thing this table is asked in
     -- bulk: `DELETE FROM auth_sessions WHERE expires_at < ?` replaces reading
     -- every session on every request to prune the dead ones.
     CREATE TABLE IF NOT EXISTS auth_sessions (
         digest     TEXT    NOT NULL PRIMARY KEY,
         expires_at INTEGER NOT NULL,
         payload    TEXT    NOT NULL
     ) STRICT;
     CREATE INDEX IF NOT EXISTS auth_sessions_by_expiry ON auth_sessions (expires_at);

     -- Runs in flight. `session_id` is a column because adoption asks for a
     -- session's runs by name; `ordinal` preserves the file's order, which
     -- `RunsFile` made meaningful when it moved a re-added record to the end.
     CREATE TABLE IF NOT EXISTS runs (
         run_id     TEXT    NOT NULL PRIMARY KEY,
         session_id TEXT    NOT NULL,
         ordinal    INTEGER NOT NULL,
         payload    TEXT    NOT NULL
     ) STRICT;
     CREATE INDEX IF NOT EXISTS runs_by_session ON runs (session_id);
     CREATE INDEX IF NOT EXISTS runs_by_ordinal ON runs (ordinal);

     CREATE TABLE IF NOT EXISTS apps (
         id      TEXT    NOT NULL PRIMARY KEY,
         ordinal INTEGER NOT NULL,
         payload TEXT    NOT NULL
     ) STRICT;

     -- The sessions this instance made whose transcripts live somewhere it does
     -- not own. A composite key, so 'the same id under two sources' is not a
     -- thing that can be written.
     CREATE TABLE IF NOT EXISTS owned_sessions (
         source     TEXT NOT NULL,
         session_id TEXT NOT NULL,
         PRIMARY KEY (source, session_id)
     ) STRICT, WITHOUT ROWID;

     -- Pane layouts. These were machine-wide once and two instances erased each
     -- other's; the file is per-instance now and so is this table, which is the
     -- same fix twice over.
     CREATE TABLE IF NOT EXISTS screens (
         id      TEXT    NOT NULL PRIMARY KEY,
         ordinal INTEGER NOT NULL,
         payload TEXT    NOT NULL
     ) STRICT;

     CREATE TABLE IF NOT EXISTS push_subscriptions (
         endpoint TEXT NOT NULL PRIMARY KEY,
         payload  TEXT NOT NULL
     ) STRICT;

     CREATE TABLE IF NOT EXISTS scheduled_tasks (
         id      TEXT NOT NULL PRIMARY KEY,
         payload TEXT NOT NULL
     ) STRICT",
    // 3 — which server a session was made on, and who this server is.
    //
    // `server_id` is nullable with no default, which is the additive shape this
    // module insists on: the column is unread by every binary that predates it,
    // and the rows those binaries write leave it `NULL`. A `NULL` is not a gap —
    // the server's `sessions::owned_sessions` resolves it as *this* instance's name,
    // and says there why that is a fact rather than a guess.
    //
    // `ADD COLUMN` on a `STRICT, WITHOUT ROWID` table is legal because the
    // column is nullable and no part of the primary key; SQLite only refuses
    // one that is `NOT NULL` without a default, `UNIQUE`, or `PRIMARY KEY`.
    //
    // Both statements are harmless in the database they do not concern. The
    // ladder is applied to the config database as well as the instance one, and
    // step 2 created `owned_sessions` in both — the config copy has simply never
    // held a row, so the column lands on an empty table. `server_identity` is
    // minted into the instance database alone ([`crate::identity`]); the config
    // copy of the table stays empty for the same reason.
    "ALTER TABLE owned_sessions ADD COLUMN server_id TEXT;

     -- This server's durable name for itself. One row, minted at the first boot
     -- that finds the table empty: a uuid that outlives a rename, plus the name
     -- the instance currently answers to. Nothing reads the uuid yet — it exists
     -- so a later slice can prove which server a session came from instead of
     -- trusting a name two machines could both choose.
     CREATE TABLE IF NOT EXISTS server_identity (
         uuid       TEXT    NOT NULL PRIMARY KEY,
         name       TEXT    NOT NULL,
         created_at INTEGER NOT NULL DEFAULT (unixepoch())
     ) STRICT",
    // 4 — the limit log, and which accounts are resting.
    //
    // Phase 1 of automatic account rotation: recorded, never acted on (see
    // the server's `accounts::rest`). Instance tables, deliberately — the accounts
    // are machine-wide, but what one instance has seen them do is its own. Like
    // step 3's tables, the config database gets empty copies it never writes.
    //
    // `account_id` is an account uuid or `local:claude` / `local:codex`, the
    // machine's own login, which has no `accounts` row to hang a rest on. Epoch
    // milliseconds throughout, with a `NULL` `until_ms` meaning "until cleared".
    "CREATE TABLE IF NOT EXISTS account_rest (
         account_id  TEXT    NOT NULL,
         scope       TEXT    NOT NULL,
         class       TEXT    NOT NULL,
         until_ms    INTEGER,
         reason      TEXT    NOT NULL,
         session_id  TEXT,
         source      TEXT    NOT NULL,
         observed_ms INTEGER NOT NULL,
         PRIMARY KEY (account_id, scope)
     ) STRICT;

     -- Capped at 500 rows by the writer, oldest first. `raw` is what the CLI
     -- said, redacted before it gets here and cut to 500 characters.
     CREATE TABLE IF NOT EXISTS account_limit_events (
         id          INTEGER PRIMARY KEY,
         observed_ms INTEGER NOT NULL,
         account_id  TEXT,
         session_id  TEXT,
         source      TEXT    NOT NULL,
         model       TEXT,
         class       TEXT    NOT NULL,
         scope       TEXT    NOT NULL,
         until_ms    INTEGER,
         raw         TEXT    NOT NULL
     ) STRICT;
     CREATE INDEX IF NOT EXISTS account_limit_events_by_account ON account_limit_events (account_id, id)",
    // 5 — take back the rests step 4's first release wrote from a misreading.
    //
    // Not a schema change, and the one kind of data change this ladder allows:
    // a repair, idempotent, of rows only a known bug wrote. v0.2.69 read a
    // `rate_limit_event` for the window `seven_day_overage_included` as the
    // whole account's weekly limit, when that window does not say which models
    // it covers — the first real one was a Fable limit with the general weekly
    // window at 82 % and Opus still usable, and it rested the account for
    // three days. Those rests are exactly the `weekly` / `all` rows whose
    // reason names that window; the events they came from stay, because they
    // are still true. An older binary reading this database finds fewer rows
    // in a table it knows, which is a state it already handles.
    "DELETE FROM account_rest
      WHERE class = 'weekly' AND scope = 'all' AND reason LIKE '%seven_day_overage_included%'",
    // 6 — the rotation log.
    //
    // Phase 2 of account rotation: every time a session's own turn ends in a
    // limit and the driver decides where it goes — another account, or nowhere
    // (see the server's `accounts::rotation`). An instance table like the rests,
    // capped at twenty rows per session by the writer. The labels are copied
    // in, so a decision still names the accounts it was between after one of
    // them is renamed or deleted. `to_account` is the account the session was
    // left on, which is `from_account` again when it went nowhere.
    "CREATE TABLE IF NOT EXISTS session_rotations (
         id                INTEGER PRIMARY KEY,
         session_id        TEXT    NOT NULL,
         at_ms             INTEGER NOT NULL,
         from_account      TEXT    NOT NULL,
         from_label        TEXT    NOT NULL,
         to_account        TEXT    NOT NULL,
         to_label          TEXT    NOT NULL,
         class             TEXT    NOT NULL,
         scope             TEXT    NOT NULL,
         until_ms          INTEGER,
         interrupted_tasks INTEGER NOT NULL,
         outcome           TEXT    NOT NULL
     ) STRICT;
     CREATE INDEX IF NOT EXISTS session_rotations_by_session ON session_rotations (session_id, id)",
    // 7 — idempotent sends: one row per message a client named.
    //
    // A client mints a `clientMessageId` when a message is created and sends it
    // with every attempt, so a POST whose answer was lost on a flaky network
    // can be retried without the message running twice. The row is inserted
    // *before* the message is enqueued, under the primary key, which is what
    // makes two concurrent attempts unable to both enqueue; see
    // the server's `provider::receipts`.
    //
    // `response_json` is `NULL` while the first attempt is still running and
    // holds exactly what it answered once it has; a retry answers the same.
    // `status` is the receipt the client is shown: `pending` (in flight),
    // `queued`, `sent` (taken into a turn) or `failed` (dropped unsent), and
    // the drivers move it by `qid`, the queue id the message travels under.
    // `kind` is `message` or `new`; a `new` row learns its `session_id` when
    // the session it started does. Pruned after seven days by the writer.
    // Instance tables, like the rests; the config database gets empty copies.
    "CREATE TABLE IF NOT EXISTS client_messages (
         client_message_id TEXT    NOT NULL PRIMARY KEY,
         kind              TEXT    NOT NULL,
         session_source    TEXT    NOT NULL,
         session_id        TEXT,
         qid               TEXT,
         status            TEXT    NOT NULL,
         response_json     TEXT,
         created_ms        INTEGER NOT NULL,
         updated_ms        INTEGER NOT NULL
     ) STRICT;
     CREATE INDEX IF NOT EXISTS client_messages_by_qid ON client_messages (qid);
     CREATE INDEX IF NOT EXISTS client_messages_by_session ON client_messages (session_source, session_id, updated_ms);
     CREATE INDEX IF NOT EXISTS client_messages_by_created ON client_messages (created_ms)",
    // 8 — a revision per screen, so two devices cannot overwrite each other.
    //
    // A layout save names the revision it was based on and is refused when the
    // row has moved on since (see the server's `screens`). Every row already here
    // starts at 1, which is what a client that read it before this step would
    // have been told had it been asked. `NOT NULL DEFAULT 1` is an `ADD COLUMN`
    // SQLite accepts, and it is what keeps the `.prev` binary's inserts — which
    // name only `id, ordinal, payload` — valid. The list's own revision is a
    // `kv` row under [`crate::db::scope::SCREENS`], so it needs no step.
    "ALTER TABLE screens ADD COLUMN revision INTEGER NOT NULL DEFAULT 1",
    // 9 — what set a rotation off.
    //
    // A session can now be moved *ahead* of a limit, at a quiet point, when a
    // window of its account is about to run out (see
    // the server's `accounts::rotation::plan_ahead`). `trigger_kind` says which —
    // `limit` or `ahead` — and is `NULL` on every row written before it, which
    // reads as `limit`, the only kind there was. `used_percent` is the near
    // window's, for an `ahead` row. Not `trigger`: that is an SQL keyword.
    "ALTER TABLE session_rotations ADD COLUMN trigger_kind TEXT;
     ALTER TABLE session_rotations ADD COLUMN used_percent REAL",
    // 10 — the questions an agent stopped to ask.
    //
    // A resident claude now offers `AskUserQuestion` and blocks its turn on the
    // answer (see the server's `provider::questions`). One row per question, keyed by
    // the CLI's own `request_id`, so a second device answering finds the row the
    // first already moved: an answer is a compare-and-set out of `pending`,
    // taken before anything is written to the CLI. `state` is `pending`,
    // `answered`, `dismissed`, `cancelled` or `expired`. `questions` is the tool
    // input's array verbatim, because the answer has to echo it unchanged;
    // `answer` is what the user chose and `delivery` the permission response
    // written for it, kept so a server that died between the two can write it
    // again. Settled rows are pruned after a week by the writer. An instance
    // table like the rest; the config database gets an empty copy.
    "CREATE TABLE IF NOT EXISTS session_questions (
         request_id  TEXT    NOT NULL PRIMARY KEY,
         session_id  TEXT    NOT NULL,
         tool_use_id TEXT,
         questions   TEXT    NOT NULL,
         state       TEXT    NOT NULL,
         answer      TEXT,
         delivery    TEXT,
         answered_by TEXT,
         answered_ms INTEGER,
         created_ms  INTEGER NOT NULL,
         updated_ms  INTEGER NOT NULL
     ) STRICT;
     CREATE INDEX IF NOT EXISTS session_questions_by_session ON session_questions (session_id, created_ms);
     CREATE INDEX IF NOT EXISTS session_questions_by_state ON session_questions (state)",
    // 11 — what one chat message attached, so its transcript entry can show a
    // thumbnail and strip the inlined file bodies back into chips.
    //
    // A row is identified by the delivery's own queue id: a message retried
    // under the same id replaces its row rather than adding one, which is what
    // keeps the rows in step with the transcript. `text_hash` is of the exact
    // text block written to the CLI; `at_ms` is when it was written, and the
    // parser accepts a row only for an entry stamped at or after it. The index
    // answers that per-entry lookup; the primary key answers the retry. Rows
    // are pruned when their uploads are swept and when their chat is archived
    // (the server's `chat_delivery`), so the table follows the transcripts it
    // describes rather than growing for ever.
    "CREATE TABLE IF NOT EXISTS chat_deliveries (
         source      TEXT    NOT NULL,
         session_id  TEXT    NOT NULL,
         delivery_id TEXT    NOT NULL,
         text_hash   TEXT    NOT NULL,
         at_ms       INTEGER NOT NULL,
         images      TEXT    NOT NULL,
         files       TEXT    NOT NULL,
         PRIMARY KEY (source, session_id, delivery_id)
     ) STRICT, WITHOUT ROWID;
     CREATE INDEX IF NOT EXISTS chat_deliveries_by_turn ON chat_deliveries (source, session_id, text_hash, at_ms)",
    // 12 — interactive tool permission prompts the agent stopped to ask the
    // user to approve or reject (ACP `session/request_permission` and Claude
    // Code `can_use_tool`). Keyed by `request_id` for atomic compare-and-set
    // across devices, with `delivery` stored so a surviving Claude resident can
    // replay a settled control response across a server restart.
    "CREATE TABLE IF NOT EXISTS session_permissions (
         request_id         TEXT    NOT NULL PRIMARY KEY,
         session_id         TEXT    NOT NULL,
         tool_call_id       TEXT,
         title              TEXT    NOT NULL,
         tool_name          TEXT,
         reason             TEXT,
         input              TEXT,
         options            TEXT    NOT NULL,
         state              TEXT    NOT NULL,
         selected_option_id TEXT,
         delivery           TEXT,
         answered_by        TEXT,
         answered_ms        INTEGER,
         created_ms         INTEGER NOT NULL,
         updated_ms         INTEGER NOT NULL
     ) STRICT;
     CREATE INDEX IF NOT EXISTS session_permissions_by_session ON session_permissions (session_id, created_ms);
     CREATE INDEX IF NOT EXISTS session_permissions_by_state ON session_permissions (state)",
    // 13 — structured audit log for local agent-bus write operations
    // (`droppen-agents`: start_session, send_message, answer_permission,
    // answer_question). Instance table; pruned by age and row cap.
    "CREATE TABLE IF NOT EXISTS agent_audit_log (
         id             INTEGER PRIMARY KEY AUTOINCREMENT,
         created_ms     INTEGER NOT NULL,
         caller_ref     TEXT    NOT NULL,
         action         TEXT    NOT NULL,
         target_ref     TEXT,
         request_id     TEXT,
         summary        TEXT    NOT NULL,
         reason         TEXT,
         content_sha256 TEXT    NOT NULL
     ) STRICT;
     CREATE INDEX IF NOT EXISTS idx_agent_audit_created ON agent_audit_log (created_ms DESC);
     CREATE INDEX IF NOT EXISTS idx_agent_audit_target ON agent_audit_log (target_ref, created_ms DESC)",
    // 14 — instance-scoped extra MCP server configurations for ACP sessions.
    //
    // Stored in `instance_db` so sibling instances stay isolated and inherit
    // `0600` permissions, WAL durability, and the single-copy secret rule.
    // The config database gets an empty table it never writes.
    "CREATE TABLE IF NOT EXISTS mcp_servers (
         id         TEXT    NOT NULL PRIMARY KEY,
         payload    TEXT    NOT NULL,
         updated_at INTEGER NOT NULL DEFAULT (unixepoch())
     ) STRICT",
    // 15 — at most one local-login account per provider.
    //
    // Strictly additive: a partial unique index on the JSON payload's provider
    // and kind fields. Existing rows without `provider` default to `claude`,
    // matching `AccountProvider::default()`. Older binaries (`.prev`) never
    // write `kind = 'local'` rows and skip unknown kinds when reading, so
    // rollback stays safe.
    "CREATE UNIQUE INDEX IF NOT EXISTS accounts_one_local_per_provider
       ON accounts (COALESCE(json_extract(payload, '$.provider'), 'claude'))
       WHERE json_extract(payload, '$.kind') = 'local'",
    // 16 — instance-scoped speech-to-text providers for voice input.
    //
    // One row per provider, its API key inside the payload: the database is
    // `0600` and the key has no other copy. Which one is the default is a
    // `kv` row (`scope::VOICE`), written in the same transaction as the rows
    // it names. The config database gets an empty table it never writes.
    "CREATE TABLE IF NOT EXISTS voice_providers (
         id         TEXT    NOT NULL PRIMARY KEY,
         payload    TEXT    NOT NULL,
         updated_at INTEGER NOT NULL DEFAULT (unixepoch())
     ) STRICT",
    // 17 — schedules, and what each of their runs did.
    //
    // Beside `scheduled_tasks` rather than in it. That table is the one an
    // older binary reads and rewrites whole, field by field, so anything new
    // stored there would be erased by the first save after a demotion; it is
    // kept as that binary's view of the tasks it can still run
    // (`droppen-drive`'s `schedule::legacy`).
    //
    // The columns are what the runner and the routes ask about: what is due
    // (`next_run_ms`), what a schedule acts on (`action_kind`, `target_ref`),
    // which finished long ago (`finished_ms`). The definition itself stays in
    // `payload`, by step 2's rule. A run's `session_ref` is indexed because a
    // turn's end is matched to the run that started the session.
    "CREATE TABLE IF NOT EXISTS schedules (
         id          TEXT    NOT NULL PRIMARY KEY,
         state       TEXT    NOT NULL,
         next_run_ms INTEGER,
         action_kind TEXT    NOT NULL,
         target_ref  TEXT,
         created_ms  INTEGER NOT NULL,
         updated_ms  INTEGER NOT NULL,
         finished_ms INTEGER,
         payload     TEXT    NOT NULL
     ) STRICT;
     CREATE INDEX IF NOT EXISTS schedules_by_next_run ON schedules (next_run_ms) WHERE next_run_ms IS NOT NULL;
     CREATE INDEX IF NOT EXISTS schedules_by_target ON schedules (target_ref) WHERE target_ref IS NOT NULL;

     CREATE TABLE IF NOT EXISTS schedule_runs (
         id           TEXT    NOT NULL PRIMARY KEY,
         schedule_id  TEXT    NOT NULL,
         scheduled_ms INTEGER NOT NULL,
         fired_ms     INTEGER NOT NULL,
         status       TEXT    NOT NULL,
         session_ref  TEXT,
         finished_ms  INTEGER,
         outcome      TEXT,
         payload      TEXT    NOT NULL
     ) STRICT;
     CREATE INDEX IF NOT EXISTS schedule_runs_by_schedule ON schedule_runs (schedule_id, fired_ms DESC);
     CREATE INDEX IF NOT EXISTS schedule_runs_by_fired ON schedule_runs (fired_ms);
     CREATE INDEX IF NOT EXISTS schedule_runs_by_session ON schedule_runs (session_ref) WHERE session_ref IS NOT NULL",
];

/// Bring `conn` up to the newest step, and say nothing if it is already there.
pub(crate) fn apply(conn: &mut Connection, schema: &[&str]) -> rusqlite::Result<()> {
    // Set at every open rather than at creation: a database made by a build that
    // predates this constant should acquire it rather than stay anonymous, and
    // writing the value it already has costs nothing.
    conn.pragma_update(None, "application_id", APPLICATION_ID)?;

    let at: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let newest = schema.len() as i64;

    if at < 0 {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Integer,
            format!("corrupt negative PRAGMA user_version ({at})").into(),
        ));
    }
    if at > newest {
        // The downgrade case the module note exists for. Not an error, not a
        // refusal — a line in the log and then business as usual.
        tracing::warn!(
            database_at = at,
            this_binary_knows = newest,
            "the state database was made by a newer Droppen; carrying on with the part of it this build understands"
        );
        return Ok(());
    }
    if at == newest {
        return Ok(());
    }

    // One transaction for the whole ladder: a migration interrupted half way
    // through is a database at a version that describes neither shape, and
    // recovering from that by hand is exactly the situation this replaces.
    let tx = conn.transaction()?;
    for (index, step) in schema.iter().enumerate().skip(at as usize) {
        tracing::info!(step = index + 1, "applying a schema step");
        tx.execute_batch(step)?;
    }
    // `user_version` takes no parameter binding — it is a pragma, not a
    // statement — so the value is formatted in. It is an integer from a `len()`,
    // which is the only reason that is safe.
    tx.pragma_update(None, "user_version", newest)?;
    tx.commit()
}

impl super::Db {
    /// Apply everything outstanding, or carry on having failed to.
    ///
    /// A migration that cannot be applied leaves a database at the version it
    /// was, which the stores above then find missing the table they wanted. That
    /// is survivable in exactly the way a missing JSON file was — the store
    /// reads as empty — and it is far better than a server that will not start.
    pub(super) fn migrate(&self) {
        let mut conn = self.lock();
        let schema = self.schema;
        if let Err(error) = apply(&mut conn, schema) {
            tracing::error!(path = %self.path.display(), %error, "cannot bring the state database's schema up to date");
        }
    }

    /// The schema step this database has reached. Tests, and the log line that
    /// reports what a boot found.
    pub fn user_version(&self) -> i64 {
        self.read(|conn| conn.query_row("PRAGMA user_version", [], |row| row.get(0)))
            .unwrap_or(-1)
    }
}

#[cfg(test)]
mod tests;
