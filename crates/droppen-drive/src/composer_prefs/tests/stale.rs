//! The stored picks a cold resume found stale are cleared only while they
//! are still stored as the resume read them: a reopen can take minutes, and
//! a pick the user saved meanwhile is theirs.

use super::*;

/// Picks `model` and `effort` for session `s1`, as a user would.
async fn picked(store: &ComposerPrefsStore, model: Option<&str>, effort: Option<&str>) {
    store
        .update(Source::Acp, ModelRule::NAMED, Some("s1"), &choice(model, effort))
        .await
        .expect("picked");
}

/// What a resume that found the model and the effort stale read of them.
fn read_stale(store: &ComposerPrefsStore) -> droppen_provider::StalePicks {
    let read = store.session(Source::Acp, "s1").expect("stored picks");
    droppen_provider::StalePicks {
        model: read.model.0,
        effort: read.effort.0,
        permission: None,
    }
}

/// A model picked while the session reopened stays; the effort, still
/// stored as the resume read it, goes.
#[tokio::test]
async fn a_pick_saved_while_a_session_reopens_is_not_cleared_as_stale() {
    let (_dir, store) = store();
    picked(&store, Some("gone-model"), Some("high")).await;
    let stale = read_stale(&store);
    picked(&store, Some("fresh-model"), None).await;

    store.clear_stale_picks_sync(Source::Acp, "s1", &stale);
    let kept = store.session(Source::Acp, "s1").expect("a pick is left");
    assert_eq!(kept.model.0.as_deref(), Some("fresh-model"), "the pick made meanwhile stays");
    assert_eq!(kept.effort.0, None, "the stale one still stored as read goes");
}

/// Picks still stored as the resume read them go, and the row with them once
/// nothing is left in it.
#[tokio::test]
async fn stale_picks_still_stored_as_read_are_cleared() {
    let (_dir, store) = store();
    picked(&store, Some("gone-model"), Some("high")).await;
    let stale = read_stale(&store);

    store.clear_stale_picks_sync(Source::Acp, "s1", &stale);
    assert_eq!(store.session(Source::Acp, "s1"), None, "nothing is left of the row");
}
