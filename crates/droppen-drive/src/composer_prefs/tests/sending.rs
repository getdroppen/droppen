//! What a message ran under is kept once it is taken only where nothing came
//! after it was handed over: a pick made meanwhile stays, field by field,
//! and so does what a message handed over later ran under, whichever of the
//! two is taken first — on this server, or on the other one sharing the
//! machine's state database.

use super::*;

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
        let (_dir, store) = store();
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
    let (_dir, store) = store();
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
    let (_dir, store) = store();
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
    ComposerPrefsStore::new(Arc::new(Paths::new(dir.path().to_path_buf())))
}

/// A pick made on the other server while a message is on its way here
/// stays, in its own field, once the message is taken.
#[tokio::test]
async fn a_pick_made_on_the_other_server_while_a_message_is_on_its_way_stays() {
    let (dir, here) = store();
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
        let (dir, here) = store();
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
    let (dir, here) = store();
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

