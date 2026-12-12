use super::*;

/// The default as a snapshot reads it.
fn default_of_db(db: &Db) -> Option<String> {
    db.try_voice_provider_rows().expect("snapshot").default
}

fn db() -> (tempfile::TempDir, std::path::PathBuf, Db) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    let db = Db::open(&path);
    (dir, path, db)
}

#[test]
fn provider_rows_round_trip_in_id_order_in_a_0600_file() {
    let (_dir, path, db) = db();
    assert!(db.try_list_voice_provider_rows().expect("list").is_empty());
    assert_eq!(default_of_db(&db), None);

    db.put_voice_provider_row("zeta", r#"{"label":"Zeta"}"#, false).expect("put zeta");
    db.put_voice_provider_row("alpha", r#"{"label":"Alpha"}"#, false).expect("put alpha");
    let rows = db.try_list_voice_provider_rows().expect("list");
    assert_eq!(rows.keys().collect::<Vec<_>>(), ["alpha", "zeta"]);
    assert_eq!(rows["alpha"], r#"{"label":"Alpha"}"#);

    db.put_voice_provider_row("alpha", r#"{"label":"Alpha 2"}"#, false).expect("update alpha");
    assert_eq!(db.try_list_voice_provider_rows().expect("list")["alpha"], r#"{"label":"Alpha 2"}"#);
    assert_eq!(default_of_db(&db), None, "a put without make_default sets none");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["", "-wal"] {
            let file = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            if file.exists() {
                let mode = std::fs::metadata(&file).expect("stat").permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{} keeps 0600 permissions", file.display());
            }
        }
    }
}

#[test]
fn a_put_can_make_its_row_the_default_in_the_same_write() {
    let (_dir, _path, db) = db();
    db.put_voice_provider_row("first", "{}", true).expect("put first");
    assert_eq!(default_of_db(&db).as_deref(), Some("first"));
    db.put_voice_provider_row("second", "{}", false).expect("put second");
    assert_eq!(default_of_db(&db).as_deref(), Some("first"));
}

#[test]
fn setting_the_default_needs_an_existing_row() {
    let (_dir, _path, db) = db();
    assert!(!db.set_voice_default("ghost").expect("set"), "no row, no default");
    assert_eq!(default_of_db(&db), None);

    db.put_voice_provider_row("one", "{}", false).expect("put");
    assert!(db.set_voice_default("one").expect("set"));
    assert_eq!(default_of_db(&db).as_deref(), Some("one"));
}

#[test]
fn deleting_the_default_hands_it_to_the_successor_or_clears_it() {
    let (_dir, _path, db) = db();
    db.put_voice_provider_row("a", "{}", true).expect("put a");
    db.put_voice_provider_row("b", "{}", false).expect("put b");
    db.put_voice_provider_row("c", "{}", false).expect("put c");

    // A row that is not the default leaves the default alone.
    assert!(db.delete_voice_provider_row("c", Some("b")).expect("delete c"));
    assert_eq!(default_of_db(&db).as_deref(), Some("a"));

    // The default goes, and the successor takes over.
    assert!(db.delete_voice_provider_row("a", Some("b")).expect("delete a"));
    assert_eq!(default_of_db(&db).as_deref(), Some("b"));

    // A successor that does not exist (or is the row itself) clears it.
    assert!(db.delete_voice_provider_row("b", Some("ghost")).expect("delete b"));
    assert_eq!(default_of_db(&db), None);

    db.put_voice_provider_row("d", "{}", true).expect("put d");
    assert!(db.delete_voice_provider_row("d", Some("d")).expect("delete d"));
    assert_eq!(default_of_db(&db), None);

    assert!(!db.delete_voice_provider_row("d", None).expect("delete again"), "nothing left to remove");
    assert!(db.try_list_voice_provider_rows().expect("list").is_empty());
}

#[test]
fn a_snapshot_reads_the_rows_and_the_default_together() {
    let (_dir, _path, db) = db();
    assert_eq!(db.try_voice_provider_rows().expect("empty"), VoiceProviderRows::default());
    db.put_voice_provider_row("b", r#"{"n":2}"#, false).expect("put b");
    db.put_voice_provider_row("a", r#"{"n":1}"#, true).expect("put a");
    let snapshot = db.try_voice_provider_rows().expect("snapshot");
    assert_eq!(snapshot.rows.keys().collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(snapshot.default.as_deref(), Some("a"));
}
