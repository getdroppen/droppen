use super::*;

fn store() -> (tempfile::TempDir, UsersStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = UsersStore::at(dir.path().join("users.json"));
    (dir, store)
}

/// The store an instance's server and its CLI both build, over a home
/// directory the test owns.
fn instance(home: &Path, name: &str) -> UsersStore {
    UsersStore::new(&Paths::for_instance(home.to_path_buf(), name))
}

/// The machine-wide store builds before 0.2.37 kept: the table in
/// `<config>/state.db`, mirrored to `<config>/users.json`.
fn machine_wide(home: &Path) -> UsersStore {
    UsersStore::at(home.join(".config").join("remote-hand").join("users.json"))
}

/// The whole timing-equalization story rests on this string being a real
/// hash at the real cost. A typo in it would turn every unknown-user login
/// into an instant refusal and hand an attacker a user enumeration oracle.
#[test]
fn the_fake_hash_is_a_usable_phc_string_at_current_cost() {
    let parsed = PasswordHash::new(FAKE_PHC).expect("the fake hash parses");
    assert_eq!(parsed.algorithm.as_str(), "argon2id");
    let params = Params::try_from(&parsed).expect("params");
    assert_eq!((params.m_cost(), params.t_cost(), params.p_cost()), (MEMORY_KIB, TIME_COST, PARALLELISM));
    assert!(!needs_rehash(FAKE_PHC), "the fake hash must not look stale to the login path");
}

#[test]
fn a_name_is_refused_rather_than_sanitised() {
    assert!(valid_name("ada"));
    assert!(valid_name("ada.lovelace_1-x"));
    assert!(!valid_name(""));
    assert!(!valid_name("Ada"), "an upper-case name would collide case-insensitively");
    assert!(!valid_name("ada lovelace"));
    assert!(!valid_name("../etc"));
    assert!(!valid_name(&"a".repeat(MAX_USERNAME + 1)));
}

#[test]
fn the_password_rules_each_have_their_own_refusal() {
    assert!(check_password("ada", "correct horse battery").is_ok());
    assert!(check_password("ada", "short").is_err(), "under twelve characters");
    assert!(
        check_password("ada", &"x".repeat(MAX_PASSWORD_BYTES + 1)).is_err(),
        "over the byte ceiling"
    );
    assert!(check_password("ada", " leading space pw").is_err());
    assert!(check_password("ada", "trailing space ").is_err());
    assert!(check_password("averylongusername", "AVeryLongUsername").is_err(), "the name, in any case");
    assert!(check_password("ada", "123456789012").is_err(), "on the worst-password list");
    assert!(check_password("ada", "PASSWORD1234").is_err(), "the list is case-insensitive");
}

/// Twelve *code points*, not twelve bytes: a four-character CJK passphrase is
/// twelve bytes in UTF-8 and would otherwise sail past the rule.
#[test]
fn the_length_rule_counts_characters_not_bytes() {
    assert!(check_password("ada", "密码密码").is_err(), "four characters is four characters");
    assert!(check_password("ada", "密码密码密码密码密码密码").is_ok());
}

#[tokio::test]
async fn a_password_round_trips_and_a_wrong_one_does_not() {
    let (_dir, store) = store();
    assert!(store.is_empty().await);
    store.add("ada", "correct horse battery").await.expect("add");
    assert!(!store.is_empty().await);
    assert_eq!(store.verify("ada", "correct horse battery").await, Verdict::Ok);
    assert_eq!(store.verify("ada", "correct horse batteri").await, Verdict::No);
    assert_eq!(store.verify("grace", "correct horse battery").await, Verdict::No);
}

#[tokio::test]
async fn the_plaintext_is_never_in_the_file() {
    let (dir, store) = store();
    store.add("ada", "correct horse battery").await.expect("add");
    let raw = std::fs::read_to_string(dir.path().join("users.json")).expect("read");
    assert!(!raw.contains("correct horse battery"));
    assert!(raw.contains("$argon2id$"));
}

#[tokio::test]
#[cfg(unix)]
async fn the_file_is_never_world_readable_not_even_for_an_instant() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, store) = store();
    // SAFETY: `umask` is always safe to call; the previous value is restored.
    let previous = unsafe { libc::umask(0o022) };
    let result = store.add("ada", "correct horse battery").await;
    // SAFETY: as above.
    unsafe { libc::umask(previous) };
    result.expect("add");
    let mode = std::fs::metadata(dir.path().join("users.json")).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[tokio::test]
async fn adding_twice_is_a_refusal_and_removing_twice_is_too() {
    let (_dir, store) = store();
    store.add("ada", "correct horse battery").await.expect("add");
    assert!(matches!(store.add("ada", "another good one").await, Err(UserError::Duplicate(_))));
    store.remove("ada").await.expect("remove");
    assert!(matches!(store.remove("ada").await, Err(UserError::NotFound(_))));
    assert!(store.is_empty().await);
}

#[tokio::test]
async fn changing_a_password_retires_the_old_one_and_moves_updated_at() {
    let (_dir, store) = store();
    store.add("ada", "correct horse battery").await.expect("add");
    let before = store.list().await.first().cloned().expect("one user");
    store.set_password("ada", "a different long one").await.expect("passwd");
    assert_eq!(store.verify("ada", "correct horse battery").await, Verdict::No);
    assert_eq!(store.verify("ada", "a different long one").await, Verdict::Ok);
    let after = store.list().await.first().cloned().expect("one user");
    assert_eq!(after.created_at, before.created_at, "creation is not a password event");
    assert_ne!(after.updated_at, before.updated_at);
}

/// A hash written by a build with cheaper parameters is upgraded the next
/// time the password is typed — the only moment the plaintext exists.
#[tokio::test]
async fn a_weaker_stored_hash_is_re_hashed_on_login() {
    let (_dir, store) = store();
    store.add("ada", "correct horse battery").await.expect("add");

    let weak = Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::new(8, 1, 1, None).expect("params"))
        .hash_password(b"correct horse battery", &SaltString::generate(&mut OsRng))
        .expect("hash")
        .to_string();
    assert!(needs_rehash(&weak));
    // Seeded through the database rather than through the file, because the
    // database is what a login reads: an older build's row is what this is
    // pretending to be, and that build wrote a row too.
    store
        .db
        .write(|tx| {
            tx.execute("UPDATE users SET hash = ?1 WHERE name = 'ada'", (&weak,))?;
            Ok(())
        })
        .expect("seed a cheaper hash");

    assert_eq!(
        store.verify("ada", "correct horse battery").await,
        Verdict::Ok,
        "the old hash still verifies"
    );
    assert!(
        !needs_rehash(&store.hash_of("ada").expect("still there")),
        "and is replaced at the current cost"
    );
    let file: UsersFile = serde_json::from_str(&std::fs::read_to_string(store.path()).expect("read")).expect("parse");
    assert!(!needs_rehash(&file.users[0].password_phc), "in the mirror as well as in the database");
}

#[tokio::test]
async fn an_unparseable_file_reads_as_no_users_rather_than_locking_everyone_out() {
    let (dir, store) = store();
    std::fs::write(dir.path().join("users.json"), "{ not json").expect("write");
    assert!(store.is_empty().await);
}

/// Accounts in `users.json` with no table behind them — what a build
/// without the table wrote — are imported once, and the file is not read
/// again.
#[tokio::test]
async fn an_existing_accounts_file_is_imported_once_and_then_left_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("users.json");
    let existing = UsersFile {
        users: vec![
            StoredUser {
                name: "ada".into(),
                password_phc: hash_password("correct horse battery").expect("hash"),
                created_at: "2024-01-01T00:00:00.000Z".into(),
                updated_at: "2024-02-02T00:00:00.000Z".into(),
                app: false,
            },
            StoredUser {
                name: "grace".into(),
                password_phc: hash_password("a different long one").expect("hash"),
                created_at: "2023-01-01T00:00:00.000Z".into(),
                updated_at: "2023-01-01T00:00:00.000Z".into(),
                app: false,
            },
        ],
    };
    std::fs::write(&path, serde_json::to_string(&existing).expect("encode")).expect("seed");

    let store = UsersStore::at(path.clone());
    assert_eq!(store.verify("ada", "correct horse battery").await, Verdict::Ok, "the hash came across");
    let listed = store.list().await;
    assert_eq!(
        listed.iter().map(|user| user.name.as_str()).collect::<Vec<_>>(),
        vec!["grace", "ada"],
        "creation order, not the alphabetical order the staging table hands them back in"
    );
    assert_eq!(
        listed[1].created_at, "2024-01-01T00:00:00.000Z",
        "the stamps are the file's, to the millisecond"
    );
    assert_eq!(listed[1].updated_at, "2024-02-02T00:00:00.000Z");

    // The file changes after the import (a hand edit, or a build without
    // the table): it is not the source of truth, and re-reading it would
    // import over whatever has happened since.
    let mut behind = existing.clone();
    behind.users[0].name = "someone-else".into();
    std::fs::write(&path, serde_json::to_string(&behind).expect("encode")).expect("rewrite");
    let reopened = UsersStore::at(path.clone());
    assert_eq!(
        reopened.list().await.len(),
        2,
        "the file is drained exactly once, however many stores are built over it"
    );
    assert!(!reopened.exists("someone-else").await);
}

/// The hash outlives the process that made it, in the database and not
/// only in the mirror.
#[tokio::test]
async fn a_hash_survives_a_reopen_of_the_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = UsersStore::at(dir.path().join("users.json"));
    store.add("ada", "correct horse battery").await.expect("add");
    let stored = store.hash_of("ada").expect("hashed");

    // A second connection to the same file, as the CLI in its own process
    // would open it.
    let reopened = droppen_instance::db::Db::open(dir.path().join("state.db"));
    let (hash, created): (String, i64) = reopened
        .read(|conn| {
            conn.query_row("SELECT hash, created_at FROM users WHERE name = 'ada'", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
        })
        .expect("the row is on disk");
    assert_eq!(hash, stored);
    assert!(created > 1_700_000_000, "the column is epoch seconds, not a formatted stamp");
    assert!(verify_sync(&hash, "correct horse battery"), "and it is still the password's hash");
}

/// Every change reaches the mirror, the one that empties it included: it is
/// the second opinion [`UsersStore::is_empty`] asks before "no accounts"
/// switches authentication off.
#[tokio::test]
async fn every_change_reaches_the_mirror_including_the_one_that_empties_it() {
    let (_dir, store) = store();
    store.add("ada", "correct horse battery").await.expect("add");
    let mirrored =
        |store: &UsersStore| -> UsersFile { serde_json::from_str(&std::fs::read_to_string(store.path()).expect("read")).expect("parse") };
    assert_eq!(mirrored(&store).users[0].name, "ada");

    store.set_password("ada", "a different long one").await.expect("passwd");
    assert!(
        verify_sync(&mirrored(&store).users[0].password_phc, "a different long one"),
        "the new hash, not the old one"
    );

    store.remove("ada").await.expect("remove");
    assert!(store.path().exists(), "the file stays, empty; a missing one would read as 'no accounts'");
    assert!(mirrored(&store).users.is_empty());
}

/// A file that still lists accounts the database has never heard of is the
/// one shape of damage that must not be read as "this machine is open".
#[tokio::test]
async fn accounts_in_the_file_but_not_the_database_keep_the_door_shut() {
    let (_dir, store) = store();
    store.add("ada", "correct horse battery").await.expect("add");
    store
        .db
        .write(|tx| {
            tx.execute("DELETE FROM users", ())?;
            Ok(())
        })
        .expect("lose the row");
    assert!(!store.is_empty().await, "the mirror still names an account, so authentication stays on");
    assert!(
        store.list().await.is_empty(),
        "which is not the same as pretending the account still works"
    );
}

/// Two instances, two account sets, no crosstalk in either direction: a
/// `user add` for the instance somebody else was given leaves the owner's
/// server as it was.
#[tokio::test]
async fn two_instances_on_one_machine_keep_their_own_accounts() {
    let home = tempfile::tempdir().expect("tempdir");
    let owner = instance(home.path(), "alice");
    let guest = instance(home.path(), "bob");

    guest.add("bob", "correct horse battery").await.expect("add");
    assert!(!guest.is_empty().await, "the instance that was given a password requires one");
    assert!(
        owner.is_empty().await,
        "and the one that was not is left exactly as it was, which is the whole bug"
    );

    owner.add("ada", "a different long one").await.expect("add");
    assert!(!owner.exists("bob").await);
    assert!(!guest.exists("ada").await);
    assert_eq!(owner.verify("bob", "correct horse battery").await, Verdict::No);
    assert_eq!(guest.verify("bob", "correct horse battery").await, Verdict::Ok);
    assert_ne!(owner.path(), guest.path(), "two files, not one");
}

/// An account the machine-wide set still names is not this instance's
/// account, so the instance starts in its setup state, not open.
#[tokio::test]
async fn an_instance_does_not_inherit_the_machine_wide_accounts() {
    let home = tempfile::tempdir().expect("tempdir");
    let machine = machine_wide(home.path());
    machine.add("ada", "correct horse battery").await.expect("seed the machine-wide set");

    let fresh = instance(home.path(), "alice");
    assert!(fresh.is_empty().await);
    assert!(!fresh.has_users().await, "so its server is in its setup state");
    assert_eq!(fresh.verify("ada", "correct horse battery").await, Verdict::No);

    // And the machine-wide account is still there: a rollback, or a person
    // adding the same login by hand, still finds it.
    assert_eq!(
        machine.verify("ada", "correct horse battery").await,
        Verdict::Ok,
        "the machine-wide set is left exactly as it was"
    );
    let file = std::fs::read_to_string(home.path().join(".config/remote-hand/users.json")).expect("still there");
    assert!(file.contains("ada"), "and the file an older build reads still names it");
}

/// Nothing is seeded, but the seed's marker is written — once, with no rows
/// — so a fallback to a binary that still seeds does not copy the
/// machine-wide accounts into an instance created here.
#[tokio::test]
async fn a_fresh_instance_records_the_seed_marker_without_importing() {
    let home = tempfile::tempdir().expect("tempdir");
    let machine = machine_wide(home.path());
    machine.add("ada", "correct horse battery").await.expect("seed the machine-wide set");

    let fresh = instance(home.path(), "alice");
    assert!(fresh.is_empty().await, "reading the store is what writes the marker");
    assert_eq!(
        fresh.db.kv_get(db::scope::IMPORTED, SEED_MARKER).as_deref(),
        Some("0"),
        "considered, with nothing to copy"
    );
    assert!(!fresh.exists("ada").await, "and no machine-wide account came with it");
}

/// A mirror somebody deleted — tidying, a restore, a `rm` that meant
/// something else — is written again the next time the store is opened.
/// The condition is "accounts, and no file naming them", so the damage is
/// repaired whatever produced it.
#[tokio::test]
async fn a_mirror_that_goes_missing_is_written_again_on_the_next_open() {
    let home = tempfile::tempdir().expect("tempdir");
    let store = instance(home.path(), "alice");
    store.add("ada", "correct horse battery").await.expect("add");
    std::fs::remove_file(store.path()).expect("delete the mirror");

    let reopened = instance(home.path(), "alice");
    assert!(!reopened.is_empty().await);
    let mirrored: UsersFile = serde_json::from_str(&std::fs::read_to_string(reopened.path()).expect("written again")).expect("parse");
    assert_eq!(mirrored.users.first().map(|user| user.name.as_str()), Some("ada"));
}

/// A machine that never had an account keeps the documented fail-open, one
/// server at a time: an instance with no account of its own is open until
/// its first `user add`, and looking at it creates no configuration
/// database on the machine.
#[tokio::test]
async fn an_instance_on_a_machine_with_no_accounts_is_open_until_its_first_user_add() {
    let home = tempfile::tempdir().expect("tempdir");
    let fresh = instance(home.path(), "alice");
    assert!(fresh.is_empty().await);
    assert!(
        !home.path().join(".config/remote-hand/state.db").exists(),
        "and no configuration database is created just by looking for one"
    );
    fresh.add("ada", "correct horse battery").await.expect("add");
    assert!(!fresh.is_empty().await);
}

/// Burning a verification must never panic, whatever it is handed: it runs
/// on the refusal path, where a panic would be a 500 that says which names
/// exist.
#[tokio::test]
async fn burning_a_verification_is_infallible() {
    let (_dir, store) = store();
    store.burn_a_verification().await;
    assert!(!verify_sync("not a phc string at all", "x"));
    assert!(!verify_sync("", ""));
}
