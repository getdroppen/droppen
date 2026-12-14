//! Pages of a transcript, and where a resume or a live delta starts.

use std::borrow::Borrow;

use serde::Serialize;

use droppen_sessions::loader::{encode_fp, Fp, Transcript, RESUME_OVERLAP};
use droppen_sessions::util::TranscriptItem;

use super::{HEAD_KEEP, MAX_DELTA_ITEMS, MAX_HISTORY_BYTES, MAX_HISTORY_ITEMS, MAX_RESUME_ITEMS, SESSION_PAGE_SIZE, TAIL_KEEP};

/// A window onto a transcript.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptPage {
    /// The items in the window.
    pub items: Vec<TranscriptItem>,
    /// Absolute index of the first item.
    pub start_index: usize,
    /// Absolute index one past the last item.
    pub end_index: usize,
    /// Total item count of the transcript.
    pub total_items: usize,
    /// Whether older items exist before `start_index`.
    pub has_more_before: bool,
}

/// The last `SESSION_PAGE_SIZE` items ending at `before`.
pub fn transcript_page(items: &[impl Borrow<TranscriptItem>], before: usize) -> TranscriptPage {
    let end_index = before.min(items.len());
    let start_index = end_index.saturating_sub(SESSION_PAGE_SIZE);
    TranscriptPage {
        items: items[start_index..end_index].iter().map(|item| item.borrow().clone()).collect(),
        start_index,
        end_index,
        total_items: items.len(),
        has_more_before: start_index > 0,
    }
}

/// The items `[from, before)` as one page, for a client that knows how far
/// back the item it wants is: as far towards `from` as [`MAX_HISTORY_ITEMS`]
/// and [`MAX_HISTORY_BYTES`] allow, and never less than the page
/// [`transcript_page`] cuts at `before` — so `from` only ever widens a page,
/// and a `from` inside that page changes nothing.
///
/// Past either cap the page is the newest part of the range: it still ends at
/// `before`, so it meets the client's window, and its `start_index` — later
/// than `from`, with `has_more_before` — is where the next request picks up.
pub fn transcript_range(items: &[impl Borrow<TranscriptItem>], from: usize, before: usize) -> TranscriptPage {
    let end_index = before.min(items.len());
    let page_start = end_index.saturating_sub(SESSION_PAGE_SIZE);
    let reach = from.max(end_index.saturating_sub(MAX_HISTORY_ITEMS)).min(page_start);
    if reach == page_start {
        return transcript_page(items, before);
    }
    // Newest first, as the JSON array they are sent as: the brackets, each
    // item, and a comma between two. The page `transcript_page` cuts is
    // counted but never refused, as it never was.
    let mut start_index = end_index;
    let mut bytes = 2;
    while start_index > reach {
        let next = json_len(items[start_index - 1].borrow()) + usize::from(start_index < end_index);
        if start_index <= page_start && bytes + next > MAX_HISTORY_BYTES {
            break;
        }
        bytes += next;
        start_index -= 1;
    }
    TranscriptPage {
        items: items[start_index..end_index].iter().map(|item| item.borrow().clone()).collect(),
        start_index,
        end_index,
        total_items: items.len(),
        has_more_before: start_index > 0,
    }
}

/// How long `value` is as JSON, without writing it anywhere.
pub(crate) fn json_len(value: &impl Serialize) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Writing to a counter cannot fail, and an item that cannot be serialized
    // would fail the whole answer anyway: either way it weighs nothing here.
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

/// Keep the head and tail of an over-long transcript, dropping the middle.
pub fn truncate_items(items: &[TranscriptItem]) -> (Vec<TranscriptItem>, usize) {
    if items.len() <= HEAD_KEEP + TAIL_KEEP {
        return (items.to_vec(), 0);
    }
    let mut kept = items[..HEAD_KEEP].to_vec();
    kept.extend_from_slice(&items[items.len() - TAIL_KEEP..]);
    let omitted = items.len() - kept.len();
    (kept, omitted)
}

/// What a client says it holds: `?since=&fp=` on attach, or the same two in a
/// `resync` message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeFrom {
    /// The `endIndex` of the client's window.
    pub since: usize,
    /// The `prefixFp` it was last sent: its fingerprint of `[0, since - K)`.
    pub fp: String,
}

impl ResumeFrom {
    /// Read leniently: a malformed marker is no marker, and the client gets a
    /// fresh window rather than a refused socket it would retry forever.
    pub fn parse(since: Option<&str>, fp: Option<&str>) -> Option<Self> {
        let since = since?.trim().parse::<usize>().ok()?;
        let fp = fp?.trim();
        (!fp.is_empty() && fp.len() <= 64).then(|| Self { since, fp: fp.to_string() })
    }
}

/// Where a client holding `resume` can be resumed from, or `None` when it needs
/// a fresh window.
///
/// The decision table:
///
/// * `since - K` past the end of the transcript (the file shrank under the
///   client, or was replaced by a shorter one) — fresh.
/// * the fingerprint of `[0, since - K)` differs (an item the client holds was
///   rewritten, the file was replaced, it is another file) — fresh.
/// * more than [`MAX_RESUME_ITEMS`] items to send — fresh.
/// * otherwise — a delta from `since - K`. That includes a file that shrank by
///   no more than the overlap: the delta then ends before the client's window
///   did, and replace-from semantics truncate it.
///
/// A pure function of the chain, which is a pure function of the file: there is
/// nothing here a restart could lose.
pub fn resume_point(chain: &[Fp], resume: &ResumeFrom) -> Option<usize> {
    let len = chain.len().checked_sub(1)?;
    let at = resume.since.saturating_sub(RESUME_OVERLAP);
    let link = chain.get(at)?;
    (encode_fp(link) == resume.fp && len - at <= MAX_RESUME_ITEMS).then_some(at)
}

/// The largest `i` at which two chains agree — the two versions share items
/// `[0, i)` — or `None` when they are fingerprints of different files.
///
/// A binary search, which is sound because a link covers everything before it:
/// once two chains disagree they disagree from there on.
pub fn common_prefix(a: &[Fp], b: &[Fp]) -> Option<usize> {
    if a.is_empty() || b.is_empty() || a[0] != b[0] {
        return None;
    }
    let (mut agree, mut upper) = (0, a.len().min(b.len()) - 1);
    while agree < upper {
        let mid = agree + (upper - agree).div_ceil(2);
        if a[mid] == b[mid] {
            agree = mid;
        } else {
            upper = mid - 1;
        }
    }
    Some(agree)
}

/// Where a live `delta` from the version a client holds (`sent`) to `next`
/// starts, or `None` when a `reset` is the answer.
///
/// The first item that differs, not the old end: an item the parser rewrote in
/// place — a tool result attaching to its call — is re-sent rather than lost.
/// A reset when the versions are of different files, or when the change reaches
/// so far back that the delta would be bigger than a page several times over.
pub fn live_delta_from(sent: &[Fp], next: &[Fp]) -> Option<usize> {
    let from = common_prefix(sent, next)?;
    let len = next.len() - 1;
    (len - from <= MAX_DELTA_ITEMS).then_some(from)
}

/// [`live_delta_from`] for the two versions themselves, so that a chip that
/// came or went reaches a client that is watching.
///
/// The chains leave out the chips of the files a message mentions, which say
/// what existed at parse time. A file written after the message that names it
/// ("let me write `notes.md`", then the write) gives that message a chip on
/// the next parse without moving the chain, and a deleted one takes it away.
/// So the delta starts earlier, at the first item served differently, when
/// that is within [`MAX_DELTA_ITEMS`] of the end; further back, the client
/// keeps the chips it was sent until it reads the item again.
pub fn live_delta(sent: &Transcript, next: &Transcript) -> Option<usize> {
    let from = live_delta_from(sent.chain(), next.chain())?;
    let reach = next.len().saturating_sub(MAX_DELTA_ITEMS);
    Some(
        (reach..from)
            .find(|&i| served_differently(&sent.items[i], &next.items[i]))
            .unwrap_or(from),
    )
}

/// Whether two items whose fingerprints agree are sent differently. Only the
/// annotation can make them, so only an item it changed is compared, and only
/// in what it changes: the files, and the text a citation's label replaced.
fn served_differently(sent: &TranscriptItem, next: &TranscriptItem) -> bool {
    (sent.is_annotated() || next.is_annotated()) && (sent.files != next.files || sent.text != next.text)
}

/// Whether a client may be served the history page that ends at `before`.
///
/// `fp` is the client's fingerprint of a prefix it holds: of `[0, before)` when
/// `since` is absent (its window's `startFp`), or of `[0, since - K)` when it is
/// there (the resume marker, for a window whose start fingerprint the client no
/// longer knows because it trimmed). Either way it has to cover `[0, before)`,
/// which is all a page before `before` depends on — so a session that grew, or
/// rewrote its tail, no longer fails a page that is still exactly right.
pub fn history_anchor_holds(transcript: &Transcript, before: usize, fp: &str, since: Option<usize>) -> bool {
    let at = since.map_or(before, |since| since.saturating_sub(RESUME_OVERLAP));
    at >= before && transcript.fp_at(at).is_some_and(|ours| ours == fp)
}
