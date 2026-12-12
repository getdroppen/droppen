//! `GET …/inputs` over the fake reader: numbered as the feed numbers items,
//! answered off the parse of the file as it is now, paged by `before`, and
//! refused for a session that is not there.

use super::*;
use crate::inputs::{InputCounts, InputOrigin, SessionInputs};

/// Another session's message, on one line as the fake reader wants it.
const PEER: &str = r#"<cross-session-message from="acp/peer-1" from-name="Planner">please review</cross-session-message>"#;
/// Droppen's status receipt.
const RECEIPT: &str = r#"<cross-session-message from="droppen" kind="status" event="turn_end">idle</cross-session-message>"#;

fn query(origin: Option<InputOrigin>, before: Option<u32>, limit: Option<u32>) -> InputsQuery {
    InputsQuery { origin, before, limit }
}

async fn inputs(state: &DriveState, id: &str, query: InputsQuery) -> Result<SessionInputs, ApiError> {
    session_inputs(State(state.clone()), ApiPath((fake::SOURCE, id.to_string())), ApiQuery(query))
        .await
        .map(|Json(answer)| answer)
}

fn indices(answer: &SessionInputs) -> Vec<usize> {
    answer.inputs.iter().map(|input| input.index).collect()
}

#[tokio::test]
async fn the_inputs_are_numbered_as_the_feed_numbers_items() {
    let _guard = droppen_sessions::index::exclusive().await;
    let (_dir, state) = state();
    let id = "inputs-numbered";
    let lines = format!(
        "fix the parser\nagent@2026-03-01T09:00:01.000Z on it\n{PEER}\n{RECEIPT}\n[Droppen] The quota is back.\nthanks\nagent@2026-03-01T09:00:09.000Z done\n"
    );
    let file = fake::session(&state.paths, id, &lines);

    let listed = inputs(&state, id, query(None, None, None)).await.expect("listed");
    assert_eq!(listed.sig, file_signature(&file).await.expect("sig"), "the file as it is now");
    assert_eq!(listed.total_items, 7);
    assert_eq!(listed.counts, InputCounts { person: 2, peer: 1 }, "neither the receipt nor the notice");
    assert_eq!(
        (listed.origin, indices(&listed), listed.truncated),
        (InputOrigin::Person, vec![0, 5], false)
    );
    assert!(read_again(&state.drive, &file).await, "the parse the feed caches");

    // The history route's numbering: each index is the item it says.
    let page = history_from(&state, id, 7, None, None, Some(0)).await.expect("the whole transcript");
    assert_eq!(page.start_index, 0);
    for input in &listed.inputs {
        assert_eq!(page.items[input.index].text, input.preview);
        assert_eq!(page.items[input.index].role, droppen_sessions::util::Role::User);
    }

    let peers = inputs(&state, id, query(Some(InputOrigin::Peer), None, None)).await.expect("listed");
    assert_eq!((peers.origin, indices(&peers)), (InputOrigin::Peer, vec![2]));
    let peer = &peers.inputs[0];
    assert_eq!(peer.preview, "please review", "without its envelope");
    assert_eq!(
        (peer.from_name.as_deref(), peer.from_ref.as_deref()),
        (Some("Planner"), Some("acp/peer-1"))
    );
}

#[tokio::test]
async fn a_session_that_is_not_there_is_not_found() {
    let _guard = droppen_sessions::index::exclusive().await;
    let (_dir, state) = state();
    let error = inputs(&state, "inputs-nowhere", query(None, None, None)).await.expect_err("refused");
    assert_eq!(error.status(), gotcha::axum::http::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_limit_is_capped_and_before_pages_back() {
    let _guard = droppen_sessions::index::exclusive().await;
    let (_dir, state) = state();
    let id = "inputs-paged";
    fake::session(&state.paths, id, &lines(0..1200));

    let first = inputs(&state, id, query(None, None, None)).await.expect("listed");
    assert_eq!(first.inputs.len(), crate::inputs::DEFAULT_LIMIT, "the default limit");
    assert_eq!(first.inputs.first().map(|input| input.index), Some(900));

    let capped = inputs(&state, id, query(None, None, Some(5000))).await.expect("listed");
    assert_eq!(capped.inputs.len(), crate::inputs::MAX_LIMIT, "capped");
    assert_eq!((capped.inputs[0].index, capped.truncated), (200, true));
    assert_eq!(capped.counts.person, 1200);

    let rest = inputs(&state, id, query(None, Some(200), Some(5000))).await.expect("listed");
    assert_eq!(indices(&rest), (0..200).collect::<Vec<_>>());
    assert!(!rest.truncated, "nothing before the first");
    assert_eq!(rest.inputs[0].preview, "line 0");
}

#[tokio::test]
async fn what_was_just_written_is_listed() {
    let _guard = droppen_sessions::index::exclusive().await;
    let (_dir, state) = state();
    let id = "inputs-appended";
    let file = fake::session(&state.paths, id, &lines(0..3));
    let before = inputs(&state, id, query(None, None, None)).await.expect("listed");
    append(&file, "one more\n");

    let after = inputs(&state, id, query(None, None, None)).await.expect("listed");
    assert_ne!(after.sig, before.sig, "the file as it is now, not the parse held");
    assert_eq!((after.total_items, after.counts.person), (4, 4));
    assert_eq!(
        after.inputs.last().map(|input| (input.index, input.preview.as_str())),
        Some((3, "one more"))
    );
}
