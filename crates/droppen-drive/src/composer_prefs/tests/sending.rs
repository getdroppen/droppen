//! What a message ran under is kept once it is taken only where nothing came
//! after it was handed over: a pick made meanwhile stays, field by field,
//! and so does what a message handed over later ran under, whichever of the
//! two is taken first — on this server, or on the other one sharing the
//! machine's state database.

use super::*;

/// The paths of instance `name`'s server on `home`, a temporary directory of
/// the test's own, returned only once both databases they name, the
/// instance's and the machine's state one, are under `home` and neither
/// `DROPPEN_CONFIG_DIR` nor `DROPPEN_DATA_DIR` is set in this process.
/// [`Paths`] follows either, and a server booting here would then make an
/// identity and forget messages on their way in another install's files;
/// this fails before anything is opened or written instead.
fn paths_on(home: &tempfile::TempDir, name: &str) -> Arc<Paths> {
    let paths = Paths::for_instance(home.path().to_path_buf(), name);
    for db in [paths.instance_db(), paths.config_db()] {
        assert!(
            db.starts_with(home.path()),
            "{} is outside the test's home {}: unset DROPPEN_CONFIG_DIR and DROPPEN_DATA_DIR to run these tests",
            db.display(),
            home.path().display()
        );
    }
    for variable in ["DROPPEN_CONFIG_DIR", "DROPPEN_DATA_DIR"] {
        assert!(
            std::env::var_os(variable).is_none(),
            "{variable} is set in this test process, so these tests would use another install's files: unset it to run them"
        );
    }
    Arc::new(paths)
}

/// This server, on a home of its own ([`paths_on`]).
fn this_server() -> (tempfile::TempDir, ComposerPrefsStore) {
    let home = tempfile::tempdir().expect("tempdir");
    let store = ComposerPrefsStore::new(paths_on(&home, droppen_instance::instance::DEFAULT_INSTANCE));
    (home, store)
}

/// What a message carried, as the route settles it.
fn sent(model: Option<&str>, effort: Option<&str>) -> ComposerChoice {
    choice(model, effort)
}

/// The model and effort stored for session `s1`.
fn stored(store: &ComposerPrefsStore) -> (Option<String>, Option<String>) {
    let choice = store.session(Source::Acp, "s1").expect("stored");
    (choice.model.0, choice.effort.0)
}

async fn settle(store: &ComposerPrefsStore, sending: &Sending, carried: ComposerChoice) {
    store.settle_sent_choice(sending, ModelRule::NAMED, &carried).await.expect("settled");
}

/// Two messages on their way at once, handed over as `x` then `y`: once
/// both are taken the session runs under `y`'s, in whichever order they
/// were.
#[tokio::test]
async fn of_two_messages_on_their_way_the_later_ones_settings_stay() {
    for later_first in [false, true] {
        let (_dir, store) = this_server();
        store
            .update(Source::Acp, ModelRule::NAMED, Some("s1"), &choice(Some("model-0"), Some("low")))
            .await
            .expect("picked");
        let x = store.sending(Source::Acp, "s1");
        let y = store.sending(Source::Acp, "s1");
        if later_first {
            settle(&store, &y, sent(Some("model-y"), Some("high"))).await;
            settle(&store, &x, sent(Some("model-x"), Some("medium"))).await;
        } else {
            settle(&store, &x, sent(Some("model-x"), Some("medium"))).await;
            settle(&store, &y, sent(Some("model-y"), Some("high"))).await;
        }
        assert_eq!(
            stored(&store),
            (Some("model-y".to_string()), Some("high".to_string())),
            "y taken first: {later_first}"
        );
    }
}

/// A pick made while a message is on its way stays, and only in the field
/// it was made in: the message's other settings go in.
#[tokio::test]
async fn a_pick_made_while_a_message_is_on_its_way_stays_in_its_own_field() {
    let (_dir, store) = this_server();
    store
        .update(Source::Acp, ModelRule::NAMED, Some("s1"), &choice(Some("model-0"), Some("low")))
        .await
        .expect("picked");
    let on_its_way = store.sending(Source::Acp, "s1");
    store
        .update(Source::Acp, ModelRule::NAMED, Some("s1"), &choice(None, Some("medium")))
        .await
        .expect("picked meanwhile");
    settle(&store, &on_its_way, sent(Some("model-x"), Some("high"))).await;
    assert_eq!(stored(&store), (Some("model-x".to_string()), Some("medium".to_string())));
}

/// What a message settled is not a pick: a message handed over before it
/// and taken after it, which ran under older settings, does not go over it,
/// and one handed over after it does.
#[tokio::test]
async fn what_one_message_settled_holds_off_only_messages_handed_over_before_it() {
    let (_dir, store) = this_server();
    let first = store.sending(Source::Acp, "s1");
    let second = store.sending(Source::Acp, "s1");
    settle(&store, &second, sent(Some("model-2"), None)).await;
    drop(second);
    let third = store.sending(Source::Acp, "s1");
    settle(&store, &first, sent(Some("model-1"), None)).await;
    assert_eq!(
        stored(&store).0.as_deref(),
        Some("model-2"),
        "the first was handed over before the second"
    );
    settle(&store, &third, sent(Some("model-3"), None)).await;
    assert_eq!(stored(&store).0.as_deref(), Some("model-3"), "the third after it");
}

/// The other server sharing the machine's state database, with a store of
/// its own over it.
fn the_other_server(dir: &tempfile::TempDir) -> ComposerPrefsStore {
    ComposerPrefsStore::new(paths_on(dir, droppen_instance::instance::DEFAULT_INSTANCE))
}

/// A pick made on the other server while a message is on its way here
/// stays, in its own field, once the message is taken.
#[tokio::test]
async fn a_pick_made_on_the_other_server_while_a_message_is_on_its_way_stays() {
    let (dir, here) = this_server();
    let there = the_other_server(&dir);
    here.update(Source::Acp, ModelRule::NAMED, Some("s1"), &choice(Some("model-0"), Some("low")))
        .await
        .expect("picked");
    let on_its_way = here.sending(Source::Acp, "s1");
    there
        .update(Source::Acp, ModelRule::NAMED, Some("s1"), &choice(Some("model-there"), None))
        .await
        .expect("picked there meanwhile");
    settle(&here, &on_its_way, sent(Some("model-x"), Some("high"))).await;
    assert_eq!(stored(&here), (Some("model-there".to_string()), Some("high".to_string())));
}

/// Of two messages on their way, one handed over on each server, the later
/// one's settings stay, whichever is taken first.
#[tokio::test]
async fn of_two_messages_on_their_way_on_two_servers_the_later_ones_settings_stay() {
    for later_first in [false, true] {
        let (dir, here) = this_server();
        let there = the_other_server(&dir);
        let x = here.sending(Source::Acp, "s1");
        let y = there.sending(Source::Acp, "s1");
        if later_first {
            settle(&there, &y, sent(Some("model-y"), Some("high"))).await;
            settle(&here, &x, sent(Some("model-x"), Some("medium"))).await;
        } else {
            settle(&here, &x, sent(Some("model-x"), Some("medium"))).await;
            settle(&there, &y, sent(Some("model-y"), Some("high"))).await;
        }
        assert_eq!(
            stored(&here),
            (Some("model-y".to_string()), Some("high".to_string())),
            "y taken first: {later_first}"
        );
    }
}

/// The marks of messages on their way go once none is: none is left behind.
#[tokio::test]
async fn no_mark_is_left_once_no_message_is_on_its_way() {
    let (dir, here) = this_server();
    let there = the_other_server(&dir);
    let x = here.sending(Source::Acp, "s1");
    let y = there.sending(Source::Acp, "s1");
    settle(&here, &x, sent(Some("model-x"), None)).await;
    drop(x);
    let marks = || droppen_instance::db::at(here.paths.config_db()).kv_get(scope::COMPOSER_SENDING, "acp/s1");
    assert!(marks().is_some(), "one is still on its way");
    drop(y);
    assert_eq!(marks(), None);
}

/// The server of instance `name` on the machine, over its state database;
/// a restart of [`this_server`], when `name` is its.
fn server_of(dir: &tempfile::TempDir, name: &str) -> ComposerPrefsStore {
    ComposerPrefsStore::new(paths_on(dir, name))
}

/// Boot `store` as its server does once it holds its instance's lock: it
/// learns who it is and forgets what its earlier runs left on their way.
/// How many sessions' marks that changed.
fn boot(store: &ComposerPrefsStore) -> usize {
    let identity = droppen_instance::identity::ensure(&store.paths).expect("its identity");
    store.reclaim_exited_runs(&identity.uuid)
}

/// The marks of session `s1`, as `store`'s state database has them.
fn marks_of_s1(store: &ComposerPrefsStore) -> Option<String> {
    droppen_instance::db::at(store.paths.config_db()).kv_get(scope::COMPOSER_SENDING, "acp/s1")
}

/// A server that stopped with a message on its way, never settled, left it
/// counted. Back, it forgets that one, and not the message another
/// instance's server still has on its way: that one keeps what it ran
/// under, as it would have, and once it is taken no mark is left.
#[tokio::test]
async fn a_restarted_server_forgets_what_it_left_on_its_way_and_not_what_another_instance_has() {
    let (dir, before) = this_server();
    let other = server_of(&dir, "other");
    assert_eq!((boot(&before), boot(&other)), (0, 0));
    // Its server stopped with it on its way: it is never dropped.
    std::mem::forget(before.sending(Source::Acp, "s1"));
    let on_its_way = other.sending(Source::Acp, "s1");
    drop(before);

    let restarted = server_of(&dir, droppen_instance::instance::DEFAULT_INSTANCE);
    assert_eq!(boot(&restarted), 1, "the one session's marks");
    assert!(marks_of_s1(&restarted).is_some(), "the other instance's message is still on its way");
    assert_eq!(boot(&restarted), 0, "nothing more to forget");

    settle(&other, &on_its_way, sent(Some("model-other"), Some("high"))).await;
    assert_eq!(stored(&restarted), (Some("model-other".to_string()), Some("high".to_string())));
    drop(on_its_way);
    assert_eq!(marks_of_s1(&restarted), None, "no mark is left");
}

/// A server of the same name as `dir`'s, with a data directory of its own,
/// as `DROPPEN_DATA_DIR` gives one: its own lock and identity, over the one
/// state database, whose directory it shares.
#[cfg(unix)]
fn of_the_same_name_elsewhere(dir: &tempfile::TempDir) -> (tempfile::TempDir, ComposerPrefsStore) {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = paths_on(&home, droppen_instance::instance::DEFAULT_INSTANCE);
    let config = paths_on(dir, droppen_instance::instance::DEFAULT_INSTANCE).config_dir();
    let linked = paths.config_dir();
    std::fs::create_dir_all(&config).expect("the config directory");
    std::fs::create_dir_all(linked.parent().expect("its parent")).expect("the other's");
    std::os::unix::fs::symlink(&config, &linked).expect("the one config directory");
    (home, ComposerPrefsStore::new(paths))
}

/// A server of the same name with a data directory of its own boots while
/// a message is on its way here: none of this server's runs is its own, so
/// it forgets nothing of them. The message keeps what it ran under, and
/// once it is taken no mark is left.
#[cfg(unix)]
#[tokio::test]
async fn a_server_of_the_same_name_booting_with_its_own_data_leaves_a_message_on_its_way_here() {
    let (dir, here) = this_server();
    assert_eq!(boot(&here), 0);
    let on_its_way = here.sending(Source::Acp, "s1");

    let (_home, elsewhere) = of_the_same_name_elsewhere(&dir);
    assert_eq!(elsewhere.paths.instance(), here.paths.instance());
    assert_ne!(elsewhere.paths.instance_db(), here.paths.instance_db());
    assert!(marks_of_s1(&elsewhere).is_some(), "the one state database");
    assert_eq!(boot(&elsewhere), 0, "nothing of its own to forget");
    assert!(marks_of_s1(&here).is_some(), "the message here is still on its way");

    settle(&here, &on_its_way, sent(Some("model-here"), Some("high"))).await;
    assert_eq!(stored(&here), (Some("model-here".to_string()), Some("high".to_string())));
    drop(on_its_way);
    assert_eq!(marks_of_s1(&here), None, "no mark is left");
}

/// The marks a server left of a session with no row of its own are listed
/// with the rows, so they go with the sweep of the sessions that are gone.
#[tokio::test]
async fn marks_left_of_a_session_with_no_row_are_swept_with_the_rows() {
    let (_dir, store) = this_server();
    std::mem::forget(store.sending(Source::Acp, "gone"));
    assert_eq!(store.session_keys(), ["acp/gone"]);
    store.prune_orphans(&HashSet::new(), &HashSet::from([Source::Acp]));
    let marks = droppen_instance::db::at(store.paths.config_db()).kv_get(scope::COMPOSER_SENDING, "acp/gone");
    assert_eq!(marks, None);
}
