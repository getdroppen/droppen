//! The frames a feed sends, serialized.

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;

use droppen_provider::drafts::Draft;
use droppen_sessions::loader::Transcript;
use droppen_sessions::util::TranscriptItem;

use super::paging::{resume_point, ResumeFrom};
use super::state::SessionState;
use super::{MAX_RESUME_BYTES, SESSION_PAGE_SIZE};

/// The resume delta for a client holding `resume`, or `None` when it needs a
/// fresh window — see [`resume_point`] for the rule, and [`MAX_RESUME_BYTES`]
/// for the one thing it cannot see from the chain.
pub(super) fn resume_frame(sig: &str, transcript: &Transcript, resume: &ResumeFrom) -> Option<String> {
    let from = resume_point(transcript.chain(), resume)?;
    let frame = delta_frame(sig, None, transcript, from);
    (frame.len() <= MAX_RESUME_BYTES).then_some(frame)
}

/// `{"type":"delta", sig, previousSig?, fromIndex, items, endIndex, totalItems, prefixFp}`.
///
/// Replace-from: the client keeps what it holds before `fromIndex` and puts
/// `items` from there, which always run to the end of the transcript.
/// `previousSig` is the signature the client was last sent, for clients that
/// still chain on it; a resume has none to name.
pub(super) fn delta_frame(sig: &str, previous_sig: Option<&str>, transcript: &Transcript, from: usize) -> String {
    let len = transcript.len();
    let from = from.min(len);
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct DeltaFrame<'a> {
        r#type: &'static str,
        sig: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        previous_sig: Option<&'a str>,
        from_index: usize,
        items: &'a [Arc<TranscriptItem>],
        end_index: usize,
        total_items: usize,
        prefix_fp: String,
    }
    serde_json::to_string(&DeltaFrame {
        r#type: "delta",
        sig,
        previous_sig,
        from_index: from,
        items: &transcript.items[from..],
        end_index: len,
        total_items: len,
        prefix_fp: transcript.prefix_fp(),
    })
    .unwrap_or_default()
}

/// Borrowed page window serialized directly into `snapshot` and `reset` frames
/// without cloning items or building an intermediate `serde_json::Value` tree.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PageFields<'a> {
    items: &'a [Arc<TranscriptItem>],
    start_index: usize,
    end_index: usize,
    total_items: usize,
    has_more_before: bool,
    omitted_items: usize,
    prefix_fp: String,
    start_fp: String,
}

fn borrowed_page_fields(transcript: &Transcript, size: usize) -> PageFields<'_> {
    let end_index = transcript.len();
    let start_index = end_index.saturating_sub(size.min(SESSION_PAGE_SIZE));
    let start_fp = transcript.fp_at(start_index).unwrap_or_default();
    PageFields {
        items: &transcript.items[start_index..end_index],
        start_index,
        end_index,
        total_items: end_index,
        has_more_before: start_index > 0,
        omitted_items: start_index,
        prefix_fp: transcript.prefix_fp(),
        start_fp,
    }
}

/// `{"type":"snapshot", sig, ...state, ...page, omittedItems, prefixFp, startFp}`
/// — the flattened shape `useSessionFeed` in
/// `web/src/features/sessions/session-detail.tsx` reads.
pub(super) fn snapshot_frame(sig: &str, state: &SessionState, transcript: &Transcript, page_size: usize) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct SnapshotFrame<'a> {
        r#type: &'static str,
        sig: &'a str,
        #[serde(flatten)]
        state: &'a SessionState,
        #[serde(flatten)]
        page: PageFields<'a>,
    }
    serde_json::to_string(&SnapshotFrame {
        r#type: "snapshot",
        sig,
        state,
        page: borrowed_page_fields(transcript, page_size),
    })
    .unwrap_or_default()
}

/// `{"type":"reset", sig, ...page, omittedItems, prefixFp, startFp}`: the
/// client's window is replaced, whatever it held.
pub(super) fn reset_frame(sig: &str, transcript: &Transcript) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ResetFrame<'a> {
        r#type: &'static str,
        sig: &'a str,
        #[serde(flatten)]
        page: PageFields<'a>,
    }
    serde_json::to_string(&ResetFrame {
        r#type: "reset",
        sig,
        page: borrowed_page_fields(transcript, SESSION_PAGE_SIZE),
    })
    .unwrap_or_default()
}

#[derive(Serialize)]
struct StateFrame<'a> {
    r#type: &'static str,
    #[serde(flatten)]
    state: &'a SessionState,
}

pub(super) fn state_frame(state: &SessionState) -> Value {
    serde_json::to_value(StateFrame { r#type: "state", state }).unwrap_or(Value::Null)
}

pub(super) fn state_frame_string(state: &SessionState) -> String {
    serde_json::to_string(&StateFrame { r#type: "state", state }).unwrap_or_default()
}

/// `{"type":"draft", turn, v, blocks}`. An empty `blocks` is a draft with no
/// think in flight, which is how a page is told the count is over.
pub(super) fn draft_frame(draft: &Draft) -> String {
    #[derive(Serialize)]
    struct DraftFrame<'a> {
        r#type: &'static str,
        #[serde(flatten)]
        draft: &'a Draft,
    }
    serde_json::to_string(&DraftFrame { r#type: "draft", draft }).unwrap_or_default()
}
