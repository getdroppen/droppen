use super::*;
use crate::context::ContextUsage;
use crate::sources::test_reader::TestReader;
use crate::util::TranscriptItem;
use crate::{CliChoice, SessionStatus, SessionSummary};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

fn paths(dir: &tempfile::TempDir) -> Paths {
    Paths::new(dir.path().to_path_buf())
}

#[tokio::test]
async fn an_absent_registry_owns_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(read(&paths(&dir)).await.is_empty());
}

#[tokio::test]
async fn each_cli_is_recorded_separately_and_recording_twice_is_a_no_op() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    insert(&paths, Source::Codex, "thread-a").await.expect("record");
    insert(&paths, Source::Claude, "session-a").await.expect("record");
    insert(&paths, Source::Codex, "thread-a").await.expect("recording twice is fine");

    let owned = read(&paths).await;
    assert!(owned.contains(Source::Codex, "thread-a"));
    assert!(owned.contains(Source::Claude, "session-a"));
    assert!(!owned.contains(Source::Claude, "thread-a"), "one CLI's id is not the other's");
}

/// A change writes the table and nothing else: `owned-sessions.json` is no
/// longer read, so a registry left beside the database is inert.
#[tokio::test]
async fn no_change_writes_the_file_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    insert(&paths, Source::Codex, "thread-a").await.expect("record");
    assert!(
        !paths.instance_dir().join("owned-sessions.json").exists(),
        "recording writes the table and nothing else"
    );
    assert!(!paths.instance_dir().join("owned-sessions.json").with_extension("json.tmp").exists());

    // A registry that appears afterwards is left exactly as found: nothing
    // reads it, and there is no writer left to overwrite it.
    let file = paths.instance_dir().join("owned-sessions.json");
    std::fs::create_dir_all(file.parent().expect("parent")).expect("instance dir");
    let planted = r#"{"claude":["planted"],"codex":[]}"#;
    std::fs::write(&file, planted).expect("plant");
    insert(&paths, Source::Claude, "session-b").await.expect("record");
    forget(&paths, Source::Codex, "thread-a").await.expect("forget");
    assert!(!read(&paths).await.contains(Source::Claude, "planted"), "and it is not adopted");
    assert_eq!(std::fs::read_to_string(&file).expect("read"), planted);
}

/// Only the sources the registry is written for are read back: a row naming
/// `acp`, whose sessions are owned by where their transcript is kept, or a
/// CLI this build has never heard of, owns nothing.
#[tokio::test]
async fn a_row_for_a_source_the_registry_is_not_written_for_owns_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    store(&paths)
        .write(|tx| {
            tx.execute("INSERT INTO owned_sessions (source, session_id) VALUES ('acp', 'x')", [])?;
            tx.execute("INSERT INTO owned_sessions (source, session_id) VALUES ('gemini', 'y')", [])
        })
        .expect("rows written by hand");

    let owned = read(&paths).await;
    assert!(owned.is_empty(), "{owned:?}");
    assert!(!owned.contains(Source::Acp, "x"));
}

/// The registry is the one piece of ownership state that cannot be rebuilt
/// from the filesystem, so surviving a restart is the whole of its job.
#[tokio::test]
async fn an_entry_survives_the_database_being_reopened() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    insert(&paths, Source::Codex, "thread-a").await.expect("record");

    let reopened = droppen_instance::db::Db::open(paths.instance_db());
    let source: String = reopened
        .read(|conn| conn.query_row("SELECT source FROM owned_sessions WHERE session_id = 'thread-a'", [], |row| row.get(0)))
        .expect("the row is there for anyone who opens the file");
    assert_eq!(source, "codex");
}

/// The composite key is what makes "the same id under two sources" a row
/// that cannot exist, rather than two lists that happen not to overlap.
#[tokio::test]
async fn one_id_under_two_sources_is_two_rows_and_not_a_collision() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    insert(&paths, Source::Claude, "shared-id").await.expect("record");
    insert(&paths, Source::Codex, "shared-id").await.expect("record");

    let owned = read(&paths).await;
    assert!(owned.contains(Source::Claude, "shared-id"));
    assert!(owned.contains(Source::Codex, "shared-id"));

    forget(&paths, Source::Claude, "shared-id").await.expect("forget");
    let owned = read(&paths).await;
    assert!(!owned.contains(Source::Claude, "shared-id"));
    assert!(owned.contains(Source::Codex, "shared-id"), "one CLI's row is not the other's");
}

/// The rows the previous release wrote have no server in them, and reading
/// them as this one's is a fact rather than a guess — see [`stored`].
///
/// The database is built at step 2 by hand, which is what that release left
/// on disk: `SCHEMA` is append-only, so its first two entries are its ladder.
#[tokio::test]
async fn a_row_with_no_server_is_this_one_and_a_new_row_carries_its_own() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "alice");
    let file = paths.instance_db();
    std::fs::create_dir_all(file.parent().expect("parent")).expect("instance dir");
    {
        let conn = rusqlite::Connection::open(&file).expect("open");
        for step in &droppen_instance::db::SCHEMA[..2] {
            conn.execute_batch(step).expect("the previous release's ladder");
        }
        conn.pragma_update(None, "user_version", 2).expect("version");
        conn.execute("INSERT INTO owned_sessions (source, session_id) VALUES ('claude', 'made-before')", [])
            .expect("a session that release started");
        conn.execute("INSERT INTO owned_sessions (source, session_id) VALUES ('codex', 'thread-before')", [])
            .expect("and a thread");
    }

    // Opening migrates; recording is what this release does differently.
    insert(&paths, Source::Claude, "made-after").await.expect("record");

    let owned = read(&paths).await;
    assert_eq!(
        owned.server_of(Source::Claude, "made-before").map(ServerId::as_str),
        Some("alice"),
        "a row with no server is this server's"
    );
    assert_eq!(owned.server_of(Source::Codex, "thread-before").map(ServerId::as_str), Some("alice"));
    assert_eq!(
        owned.server_of(Source::Claude, "made-after").map(ServerId::as_str),
        Some("alice"),
        "and so is one that says so"
    );
    assert!(owned.contains(Source::Claude, "made-before"), "ownership is unchanged by any of this");

    let db = droppen_instance::db::at(paths.instance_db());
    assert_eq!(db.user_version(), droppen_instance::db::SCHEMA.len() as i64, "the ladder ran");
    let stamped: Option<String> = db
        .read(|conn| {
            conn.query_row("SELECT server_id FROM owned_sessions WHERE session_id = 'made-after'", [], |row| {
                row.get(0)
            })
        })
        .expect("read");
    assert_eq!(stamped.as_deref(), Some("alice"), "the new row carries its server in the table");
    let untouched: Option<String> = db
        .read(|conn| {
            conn.query_row("SELECT server_id FROM owned_sessions WHERE session_id = 'made-before'", [], |row| {
                row.get(0)
            })
        })
        .expect("read");
    assert_eq!(untouched, None, "and the old one is still exactly as it was written");
}

/// Two instances are two servers, and each stamps its own name.
#[tokio::test]
async fn each_instance_stamps_itself() {
    let dir = tempfile::tempdir().expect("tempdir");
    let a = Paths::for_instance(dir.path().to_path_buf(), "alice");
    let b = Paths::for_instance(dir.path().to_path_buf(), "bob");
    insert(&a, Source::Codex, "thread-a").await.expect("record");
    insert(&b, Source::Codex, "thread-b").await.expect("record");

    assert_eq!(read(&a).await.server_of(Source::Codex, "thread-a").map(ServerId::as_str), Some("alice"));
    assert_eq!(read(&b).await.server_of(Source::Codex, "thread-b").map(ServerId::as_str), Some("bob"));
    assert_eq!(
        read(&b).await.server_of(Source::Codex, "thread-a"),
        None,
        "and neither is in the other's registry"
    );
}

/// Two instances keep two registries, which is what stops one from claiming
/// the other's local-login sessions in the `~/.claude` they share.
#[tokio::test]
async fn two_instances_record_separately() {
    let dir = tempfile::tempdir().expect("tempdir");
    let a = Paths::for_instance(dir.path().to_path_buf(), "a");
    let b = Paths::for_instance(dir.path().to_path_buf(), "b");
    insert(&a, Source::Claude, "session-a").await.expect("record");
    assert!(read(&a).await.contains(Source::Claude, "session-a"));
    assert!(read(&b).await.is_empty(), "a sibling's registry is not this one's");
}

/// The core's stand-in reader, whose step after a row notes whether the
/// row was already there.
struct Witness {
    reader: TestReader,
    saw_row: std::sync::Mutex<Vec<bool>>,
}

impl Witness {
    fn of(source: Source) -> Self {
        Self {
            reader: TestReader(source),
            saw_row: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn saw_row(&self) -> Vec<bool> {
        self.saw_row.lock().expect("witness").clone()
    }
}

impl Transcripts for Witness {
    fn source(&self) -> Source {
        self.reader.source()
    }

    fn list<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        self.reader.list(paths, bindings)
    }

    fn find<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<SessionSummary>> {
        self.reader.find(paths, id)
    }

    fn find_root<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<droppen_instance::paths::ClaudeRoot>> {
        self.reader.find_root(paths, id)
    }

    fn has_own_sessions<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, bool> {
        self.reader.has_own_sessions(paths)
    }

    fn parse<'a>(&'a self, paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, std::io::Result<Vec<TranscriptItem>>> {
        self.reader.parse(paths, file_path)
    }

    fn cli_choice<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<CliChoice>> {
        self.reader.cli_choice(file_path)
    }

    fn context<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<ContextUsage>> {
        self.reader.context(file_path)
    }

    fn spoken_texts(&self, entry: &Map<String, Value>) -> Vec<String> {
        self.reader.spoken_texts(entry)
    }

    fn external_reason(&self) -> String {
        self.reader.external_reason()
    }

    fn live_block(&self, status: SessionStatus) -> Option<String> {
        self.reader.live_block(status)
    }

    fn foreign_sessions(&self) -> bool {
        self.reader.foreign_sessions()
    }

    fn on_owned<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let row = read(paths).await.contains(self.source(), id);
            self.saw_row.lock().expect("witness").push(row);
        })
    }

    fn watch_dirs<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, Vec<PathBuf>> {
        self.reader.watch_dirs(paths)
    }
}

/// The row first, then its CLI's step, every time. Claim first, and a row
/// that then fails leaves a claim with no row: a thread every sibling hides
/// and this instance does not own, which nothing heals. A row whose claim
/// failed is healed at boot (`droppen_provider_codex::sessions::codex_claims::migrate`).
#[tokio::test]
async fn a_row_is_written_before_its_cli_s_step_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    let codex = Witness::of(Source::Codex);
    OwnedSessions::record(&paths, &codex, "thread-a").await.expect("record");
    OwnedSessions::record(&paths, &codex, "thread-a").await.expect("recording twice is fine");
    assert_eq!(codex.saw_row(), [true, true], "the step ran once per record, each time after the row");
    assert!(read(&paths).await.contains(Source::Codex, "thread-a"));
}

/// No row for a source the registry is not written for: reading would drop
/// it, so it would sit in the table owning nothing. The CLI's step still runs.
#[tokio::test]
async fn a_source_the_registry_is_not_written_for_gets_no_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    let acp = Witness::of(Source::Acp);
    OwnedSessions::record(&paths, &acp, "acp-a").await.expect("nothing to fail");
    assert_eq!(acp.saw_row(), [false], "its step ran, with no row before it");
    let rows: i64 = store(&paths)
        .read(|conn| conn.query_row("SELECT COUNT(*) FROM owned_sessions", [], |row| row.get(0)))
        .expect("count");
    assert_eq!(rows, 0, "and the table holds nothing");
}
