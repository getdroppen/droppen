//! The per-session websocket feed.
//!
//! Port of the former TypeScript server's `session-feed.ts`. One [`Feed`] per
//! `source/id`, shared by every socket watching that session; each socket gets
//! a `snapshot` on attach and then `delta` / `reset` / `state` / `draft` /
//! `closed` frames.
//!
//! # Resuming
//!
//! A transcript is an append-only file, so a position in it is a natural resume
//! marker. Every transcript frame (`snapshot`, `reset`, `delta`) carries one:
//!
//! * `endIndex` — how many items the client holds through the end of its
//!   window, in the server's numbering.
//! * `prefixFp` — the fingerprint of the server's items `[0, endIndex - K)`,
//!   with `K` = [`RESUME_OVERLAP`]. The last `K` items are left out on purpose:
//!   they are the ones the parser still rewrites after the fact (a tool result
//!   attaching, a compact summary, a command's output), and a resume re-sends
//!   them anyway.
//!
//! `snapshot` and `reset` also carry `startFp`, the fingerprint of
//! `[0, startIndex)`, which is what "load earlier" proves its window against
//! (see [`history_anchor_holds`]).
//!
//! A client that holds a window re-attaches with `?since=<endIndex>&fp=<prefixFp>`
//! ([`ResumeFrom`]). When the fingerprint still matches the server's own over
//! `[0, since - K)` and the client is not too far behind, the opening frame is a
//! `delta` from `since - K` instead of a fresh `snapshot` ([`resume_point`]).
//! Nothing per-socket goes into that decision: the fingerprint is a pure
//! function of the file's path and its parsed items, so a restarted server
//! resumes a client exactly as the one it replaced would have.
//!
//! Every `delta` has *replace-from* semantics: the client drops whatever it
//! holds at `fromIndex` and after, and puts `items` there. That is what lets a
//! live delta deliver an in-place modification of a recent item rather than
//! lose it ([`live_delta`] starts at the first item that changed). A
//! client sent a delta it cannot place — `fromIndex` beyond its window — never
//! drops it silently: it sends `{"type":"resync","since":…,"fp":…}` up the
//! socket and is answered with a delta that fits or a `reset`
//! ([`FeedAttachment::client_frame`]).
//!
//! The fingerprint is a chain: `fp[0]` hashes the file's path, `fp[i + 1]`
//! hashes `fp[i]` and item `i`'s JSON as the transcript wrote it, without the
//! chips of the files it mentions (they say what existed when it was parsed);
//! 128 bits of SHA-256, base64url on the wire. It is computed once per parse
//! and kept with it ([`Transcript`]), so any prefix's fingerprint is a lookup
//! and the first difference between two versions is a binary search
//! ([`common_prefix`]). A chip that came or went still reaches a client that
//! is watching, as a live delta from its item ([`live_delta`]).
//!
//! Two things differ structurally from the TypeScript, both forced by Rust's
//! ownership model rather than by choice:
//!
//! * Fan-out is a `tokio::sync::broadcast` of already-serialized frames instead
//!   of a `Set` of `send` closures. Per-client `delta` tailoring therefore
//!   happens in the client task (which knows what it last sent), not in the
//!   refresh loop.
//! * The watcher and the poll backstop live in one owned task that ends when the
//!   last client detaches, rather than in a mutable `Feed` record.
//!
//! # Drafts
//!
//! A claude session also has a *draft*: the count of the thinking block its
//! resident is generating, which the transcript cannot say (see
//! [`droppen_provider::drafts`]). It goes out as `{"type":"draft","turn","v","blocks"}`,
//! throttled to one frame per [`DRAFT_THROTTLE`], and is a separate thing in
//! every way that matters to the rest of this module: no index, no `sig`, no
//! fingerprint, nothing a resume or a delta is cut against. A client that does
//! not know the frame type ignores it.

pub mod global;
pub mod mux;
pub mod search;
mod frames;
mod paging;
mod registry;
mod state;
mod watch;

#[cfg(test)]
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::{Arc, Mutex};

#[cfg(test)]
use serde_json::Value;
#[cfg(test)]
use tokio::sync::broadcast;
#[cfg(test)]
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use crate::Drive;
#[cfg(test)]
use droppen_provider::drafts::Draft;
#[cfg(test)]
use droppen_sessions::loader::encode_fp;
#[cfg(any(test, doc))]
use droppen_sessions::loader::{Transcript, RESUME_OVERLAP};
#[cfg(test)]
use droppen_sessions::util::TranscriptItem;
#[cfg(test)]
use droppen_sessions::file_signature;

#[cfg(test)]
use frames::{delta_frame, draft_frame, reset_frame, resume_frame};
pub(crate) use paging::json_len;
pub use paging::{
    common_prefix, history_anchor_holds, live_delta, live_delta_from, resume_point, transcript_page, transcript_range, truncate_items, ResumeFrom,
    TranscriptPage,
};
#[cfg(any(test, doc))]
use registry::Feed;
#[cfg(test)]
use registry::{Broadcast, Latest};
pub use registry::{attach_session_feed, attach_session_feed_with, Attached, FeedAttachment, FeedRegistry};
pub(crate) use state::cli_choice_of;
pub use state::{load_session_detail, load_session_detail_if_changed, load_session_state, newest_parse_holding, SessionState};
#[cfg(test)]
use watch::{refresh_items, Seen, FAILED_READ_MAX_DELAY, FAILED_READ_SLACK};

/// How many items one page of transcript holds.
pub const SESSION_PAGE_SIZE: usize = 200;
/// How many items survive from the front of an over-long transcript.
pub const HEAD_KEEP: usize = 200;
/// How many items survive from the end of an over-long transcript.
pub const TAIL_KEEP: usize = 1200;
/// Past this many re-sent items a live `delta` gives way to a `reset`.
const MAX_DELTA_ITEMS: usize = 500;
/// Past this many items a resume gives way to a `snapshot`.
///
/// Ten pages. Further behind than that, the client's old window is a long way
/// from anything it will look at next, and a page is the cheaper answer.
pub const MAX_RESUME_ITEMS: usize = 2000;
/// Past this many bytes a resume gives way to a `snapshot`, whatever its item
/// count: a phone on a bad network should not be handed megabytes of tool
/// output to keep a scroll position.
pub const MAX_RESUME_BYTES: usize = 4 * 1024 * 1024;
/// How many items one history request that names where it reaches back to
/// (`from`) is sent at most: ten pages, as many as a resume
/// ([`MAX_RESUME_ITEMS`]). A jump to an item further back than that takes a
/// request per this many items instead of one per page.
pub const MAX_HISTORY_ITEMS: usize = 2000;
/// How many bytes of items (their JSON array) such a request is sent at most,
/// whatever its item count. A quarter of what a resume may send
/// ([`MAX_RESUME_BYTES`]): a jump shows nothing but a spinner while one answer
/// is on its way, and at 64 KiB/s a megabyte is a quarter of a minute where
/// four were a whole one. A heavier range takes a few requests instead, and
/// its progress is counted between them; on a fast link that is a round trip
/// per megabyte, against one per page before. The page a request without
/// `from` would have been sent is sent whatever it weighs, as it always was.
pub const MAX_HISTORY_BYTES: usize = 1024 * 1024;
/// How many frames the fan-out buffers before it starts lapping slow clients.
const BROADCAST_CAPACITY: usize = 64;
/// The poll backstop, for filesystem events the watcher misses.
const STATE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(2000);
/// How long to coalesce filesystem events before re-reading.
const WATCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);
/// The least time between two `draft` frames.
///
/// A draft changes with every thinking chunk's token count, which during a
/// long think is several times a second.
/// A frame per change would be a render per change on every open page for a
/// number nobody reads that closely; one per 80 ms still looks live, and the
/// latest value is all a frame ever needs to carry.
pub const DRAFT_THROTTLE: std::time::Duration = std::time::Duration::from_millis(80);

#[cfg(test)]
mod tests;
