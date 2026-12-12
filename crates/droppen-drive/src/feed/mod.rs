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

use std::borrow::Borrow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::Drive;
use droppen_provider::drafts::Draft;
use droppen_instance::paths::{ClaudeRoot, Paths};
use droppen_sessions::account::AccountRef;
use droppen_sessions::loader::{encode_fp, Fp, Transcript, RESUME_OVERLAP};
use droppen_sessions::util::TranscriptItem;
use droppen_sessions::{file_signature, CliChoice, Injection, SessionDetail, SessionSummary, Source, TranscriptSources};
use droppen_base::watch;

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
    Some((reach..from).find(|&i| served_differently(&sent.items[i], &next.items[i])).unwrap_or(from))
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

/// The newest parse of `file_path` there is, and the signature it was taken
/// at, for a route that proves its answer against its client's fingerprint
/// (`holds`): served from instead of a load at `sig`, so that a transcript that
/// has only been appended to since is not parsed again, whole, per request.
///
/// What `holds` checks is that the parse is the client's own over a prefix
/// of it: the fingerprint the client sent, of items its window was cut from, is
/// the parse's fingerprint of those items. An answer that depends on nothing
/// past that prefix is then the one any parse holding the fingerprint gives,
/// a fresh one included; a fresh one that no longer holds it is a client whose
/// window the live feed is already replacing. `holds` is handed how far the
/// file has moved on from the parse too, for a caller that bounds it.
///
/// `None` — and the caller loads at `sig` as it always did — when nothing is
/// cached, when `holds` refuses, or when the signatures show the file was
/// rewritten rather than appended to ([`droppen_sessions::growth`]), which the
/// fingerprint of a parse taken before the rewrite could not.
///
/// A `sig` behind the parse's own is the one case two signatures cannot
/// settle. The file may have grown after the caller read `sig`, and the parse
/// is of the grown file: refusing it would parse a signature already gone and
/// push the newer parse out of the cache. Or the file may have been replaced
/// by a shorter copy whose mtime is no later — a `cp -p` restore, a rewrite
/// within one tick of a coarse clock. So the file is looked at once more, and
/// the parse is used only when the file now is that parse's file grown.
pub async fn newest_parse_holding(
    transcripts: &TranscriptSources,
    file_path: &Path,
    sig: &str,
    holds: impl FnOnce(droppen_sessions::Growth, &Transcript) -> bool,
) -> Option<(String, Arc<Transcript>)> {
    let (cached_sig, transcript) = transcripts.newest_cached(file_path)?;
    let lag = match droppen_sessions::growth(&cached_sig, sig) {
        Some(lag) => lag,
        None => droppen_sessions::growth(&cached_sig, &file_signature(file_path).await?)?,
    };
    holds(lag, &transcript).then_some((cached_sig, transcript))
}

/// The state half of a session, without any transcript.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    /// The list row.
    pub summary: SessionSummary,
    /// A remote-hand-injected run, when one exists.
    ///
    /// This is the seam onto `provider`: the feed reads it through the
    /// [`droppen_provider::InjectionRegistry`] handle inside [`Drive`] and knows
    /// nothing else about the injection subsystem.
    pub injection: Option<Injection>,
    /// Whether the composer may send.
    pub can_send: bool,
    /// Why it may not.
    pub send_block_reason: Option<String>,
    /// Model/effort the session last actually ran with.
    pub cli_choice: Option<CliChoice>,
    /// How much of the context window the last request occupied.
    ///
    /// Carried on the state, not just the REST detail, so the ring follows a
    /// live session instead of only moving when the page is reloaded.
    pub context_tokens: Option<u64>,
    /// The window `context_tokens` is measured against.
    pub context_window: u64,
    /// Which Claude config root the session runs out of; null for codex.
    pub claude_root: Option<ClaudeRoot>,
    /// Account a managed claude session runs under.
    pub account: Option<AccountRef>,
    /// The latest automatic account rotation of a claude session, or `null`.
    ///
    /// Always present on a frame, so a client can treat an absent field as
    /// "unchanged" and `null` as "none" — the frame is the whole state.
    /// Written by the session's driver the moment a rotation is decided, and
    /// the driver pokes this feed right after, so it arrives without waiting
    /// for the next poll.
    pub rotation: Option<droppen_sessions::account::SessionRotation>,
    /// The receipts of the messages clients named for this session, from the
    /// last two hours; see [`droppen_provider::receipts`]. Always present, like
    /// `rotation`, so an absent field means a server too old to send it.
    pub receipts: Vec<droppen_sessions::delivery::MessageReceipt>,
    /// The questions the agent stopped to ask, oldest first: the one it is
    /// blocked on (`pending`), and the recent ones with what became of them —
    /// who answered, and when. See [`droppen_provider::questions`]. Always
    /// present; empty for codex, which never asks.
    pub questions: Vec<droppen_sessions::delivery::SessionQuestion>,
    /// The tool permission prompts the agent asked, oldest first: the ones it
    /// is blocked on (`pending`), and the recent settled ones. Always present.
    pub permissions: Vec<droppen_sessions::delivery::SessionPermission>,
    /// User-visible notices recorded by the provider (e.g. skipped cold-resume settings).
    /// Always present, like `permissions`, so an empty list clears stale notices.
    pub notices: Vec<String>,
}

/// The model a session's CLI is asked for, and the model and effort its
/// transcript says it last ran with (`cliChoice`), named that way.
///
/// The transcript names the model without the `[1m]` a long-context ask
/// carries. What was asked is the process this server runs for the session
/// (`running_model`) or, with none, what the next message will ask for
/// (`Drive::asked_model`): both readings of the model are named as that.
/// Shared by a session's state and its peek ([`crate::peek`]), so the two
/// never name one session's model differently.
pub(crate) async fn cli_choice_of(
    drive: &Drive,
    source: Source,
    id: &str,
    file_path: &Path,
    running_model: Option<String>,
    account_id: Option<&str>,
) -> (Option<String>, Option<CliChoice>) {
    let asked_model = match running_model {
        Some(model) => Some(model),
        None => drive.asked_model(source, id, account_id).await,
    };
    let cli_choice = drive
        .transcripts
        .cli_choice(source, file_path)
        .await
        .map(|choice| choice.run_by(asked_model.as_deref()));
    (asked_model, cli_choice)
}

/// Read one session's live state, or `None` when it no longer exists.
pub async fn load_session_state(drive: &Arc<Drive>, source: Source, id: &str) -> Option<SessionState> {
    let paths = drive.paths.as_ref();
    let mut summary = drive.transcripts.find_summary(paths, source, id).await?;
    let injection = drive.providers.injection_for(source, id);
    let running = injection
        .as_ref()
        .map(|i| i.state == droppen_sessions::InjectionRunState::Running)
        .unwrap_or(false);
    let finished_at = injection
        .as_ref()
        .and_then(|i| {
            (i.state != droppen_sessions::InjectionRunState::Running)
                .then(|| i.finished_at.as_ref().map(String::as_str))
                .flatten()
        })
        .filter(|_| drive.transcripts.settles_reaped_runs(source));
    // The mirror whole, once: the API's half of it, and the model its process
    // runs, which the API does not carry.
    let resident_state = drive.providers.resident_state(source, id);
    let running_model = resident_state.as_ref().and_then(|state| state.model.clone());
    let resident: Option<droppen_sessions::ResidentInfo> = resident_state.map(Into::into);
    // Before `sendability`, and before `attention::apply` further down, for the
    // same reason the list applies it before both: `status` is what they read,
    // and the driver's answer is the one that is not a guess. Sendability is
    // unaffected in practice — a session with a resident is sendable whatever
    // its status says — but a rule that only holds because of a short-circuit
    // three functions away is a rule waiting to be broken.
    droppen_sessions::apply_driver(&mut summary, resident.as_ref(), running, finished_at);
    droppen_sessions::pins::apply(paths, std::slice::from_mut(&mut summary));
    // An ACP session whose agent was removed cannot be continued, whatever is
    // still running for it.
    let (can_send, send_block_reason) = match drive.providers.send_block(&summary) {
        Some(reason) => (false, Some(reason)),
        None => drive.transcripts.sendability(source, summary.scope, summary.status, running, resident.is_some()),
    };
    // One binding table, both CLIs: a codex thread started under a stored key
    // is pinned exactly as a claude session is, and the payload says so in the
    // same field.
    let account = drive.accounts.session_account_ref(id).await;
    let (asked_model, cli_choice) = cli_choice_of(
        drive,
        source,
        id,
        Path::new(&summary.file_path),
        running_model.clone(),
        account.as_ref().map(|a| a.id.as_str()),
    )
    .await;
    let context = drive
        .transcripts
        .context(source, Path::new(&summary.file_path))
        .await
        .map(|usage| usage.run_by(asked_model.as_deref()));
    // The CLI's own figure wins, then the model on the entry the reading came
    // from, then the reading itself; see `context::resolve_window`. With no
    // reading, or one that names no model, the process' model is the
    // session's choice.
    let context_window = droppen_sessions::context::resolve_window(
        context.as_ref(),
        running_model.as_deref().or(cli_choice.as_ref().and_then(|c| c.model.as_ref()).map(String::as_str)),
    );
    let context_tokens = context.as_ref().map(|usage| usage.tokens);
    // The list route reports the binding on the summary too; keep both payloads
    // shaped the same so a client can read it from either.
    summary.account_id = account.as_ref().map(|a| a.id.clone());
    let claude_root = drive.transcripts.detail_root(source, &summary);
    // A row is a row wherever it is served from: the list route, the detail
    // route and this feed's `state` frames must not disagree about whether a
    // session is unread, or which repository it groups under.
    // `TranscriptSources::list_and_filter` says the same for the list; this is the
    // single-session path.
    droppen_sessions::children::apply(&drive.paths, &drive.transcripts, std::slice::from_mut(&mut summary)).await;
    droppen_sessions::attention::apply(&drive.paths, &drive.transcripts, std::slice::from_mut(&mut summary)).await;
    droppen_sessions::repo::apply(std::slice::from_mut(&mut summary)).await;
    // Only providers with rotations keep a rotation log for their sessions.
    let rotation = if drive.providers.capabilities(source).rotations {
        drive.accounts.rotation_log().latest(id)
    } else {
        None
    };
    let receipts = drive.injections.host.receipts().for_session(source, id, droppen_provider::receipts::now_ms());
    let questions = if drive.providers.capabilities(source).questions {
        drive.injections.host.questions().for_session(id, droppen_provider::questions::now_ms())
    } else {
        Vec::new()
    };
    let permissions = if drive.providers.capabilities(source).permissions {
        drive.injections.host.permissions().for_session(id, droppen_provider::permissions::now_ms())
    } else {
        Vec::new()
    };
    let notices = drive.injections.host.session_notices(source, id);
    Some(SessionState {
        summary,
        injection,
        can_send,
        send_block_reason,
        cli_choice,
        context_tokens,
        context_window,
        claude_root,
        account,
        rotation,
        receipts,
        questions,
        permissions,
        notices,
    })
}

/// How many times [`StateAndTranscript::read`] reads a session whose
/// transcript keeps moving before it serves the last read as it is.
const STATE_READS: usize = 3;

/// A session's state and transcript, of one transcript signature.
struct StateAndTranscript {
    state: SessionState,
    file_path: PathBuf,
    /// The signature `transcript` is the parse at; empty when the read failed
    /// and it is the last good parse, or no items
    /// ([`TranscriptSources::load_checked`]). Empty names no version of the
    /// file: a watcher started from it reads the one on disk at its next poll,
    /// a client joining a watcher that has read one opens with that instead
    /// ([`attach_session_feed_with`]), and a client polling the REST detail is
    /// not told that the one on disk is the one it holds.
    sig: String,
    transcript: Arc<Transcript>,
}

impl StateAndTranscript {
    /// Read a session's state and its transcript while the transcript
    /// stands still, or `None` when the session no longer exists.
    ///
    /// The state is read off the transcript too (the row, `cliChoice`, the
    /// context), so a turn written between the two reads would pair its items
    /// with the state of the turn before. The signature is taken before the
    /// state and again after the transcript; while it moved, both are read
    /// again, [`STATE_READS`] times at most. A state that names another file
    /// than the one signed (the session moved in between) has the file
    /// looked up and read again too; the last read takes the file its state
    /// names. A transcript gone by the second signature is served as read.
    async fn read(drive: &Arc<Drive>, source: Source, id: &str) -> Option<Self> {
        let mut file_path = drive.transcripts.find_file(&drive.paths, source, id).await?;
        let mut sig = file_signature(&file_path).await?;
        let mut reads = 0;
        loop {
            reads += 1;
            let last = reads == STATE_READS;
            let state = load_session_state(drive, source, id).await?;
            if Path::new(&state.summary.file_path) != file_path {
                file_path = if last {
                    PathBuf::from(&state.summary.file_path)
                } else {
                    drive.transcripts.find_file(&drive.paths, source, id).await?
                };
                sig = file_signature(&file_path).await?;
                if !last {
                    continue;
                }
            }
            let (transcript, current) = drive.transcripts.load_checked(&drive.paths, source, &file_path, &sig).await;
            match file_signature(&file_path).await {
                Some(now) if now != sig && !last => sig = now,
                _ => {
                    return Some(Self {
                        state,
                        file_path,
                        sig: if current { sig } else { String::new() },
                        transcript,
                    })
                }
            }
        }
    }
}

/// Load a session's state plus a full first page of its transcript.
pub async fn load_session_detail(drive: &Arc<Drive>, source: Source, id: &str) -> Option<SessionDetail> {
    load_session_detail_if_changed(drive, source, id, None, None).await
}

/// [`load_session_detail`], skipping transcript parsing and page cloning when
/// the client already holds the current file signature (`after` + `sig`).
pub async fn load_session_detail_if_changed(
    drive: &Arc<Drive>,
    source: Source,
    id: &str,
    after: Option<u32>,
    client_sig: Option<&str>,
) -> Option<SessionDetail> {
    if let (Some(after), Some(client_sig)) = (after, client_sig) {
        if !client_sig.is_empty() {
            let file_path = drive.transcripts.find_file(&drive.paths, source, id).await?;
            let sig = file_signature(&file_path).await?;
            if sig == client_sig {
                let state = load_session_state(drive, source, id).await?;
                if Path::new(&state.summary.file_path) == file_path
                    && file_signature(&file_path).await.as_deref() == Some(client_sig)
                {
                    let after = after as usize;
                    return Some(SessionDetail {
                        summary: state.summary,
                        injection: droppen_http::openapi_ext::Nullable(state.injection),
                        can_send: state.can_send,
                        send_block_reason: droppen_http::openapi_ext::Nullable(state.send_block_reason),
                        cli_choice: droppen_http::openapi_ext::Nullable(state.cli_choice),
                        context_tokens: state.context_tokens,
                        context_window: state.context_window,
                        claude_root: state.claude_root,
                        account: state.account,
                        rotation: state.rotation,
                        receipts: state.receipts,
                        questions: state.questions,
                        permissions: state.permissions,
                        notices: state.notices,
                        sig,
                        items_changed: false,
                        reset: false,
                        items: vec![],
                        start_index: after,
                        end_index: after,
                        total_items: after,
                        has_more_before: after > 0,
                        omitted_items: 0,
                    });
                }
            }
        }
    }

    let StateAndTranscript { state, sig, transcript, .. } = StateAndTranscript::read(drive, source, id).await?;
    let items = &transcript.items;
    // A changed signature may have rewritten an existing normalized item, so
    // only a snapshot is safe.
    let page = transcript_page(items, items.len());
    Some(SessionDetail {
        summary: state.summary,
        injection: droppen_http::openapi_ext::Nullable(state.injection),
        can_send: state.can_send,
        send_block_reason: droppen_http::openapi_ext::Nullable(state.send_block_reason),
        cli_choice: droppen_http::openapi_ext::Nullable(state.cli_choice),
        context_tokens: state.context_tokens,
        context_window: state.context_window,
        claude_root: state.claude_root,
        account: state.account,
        rotation: state.rotation,
        receipts: state.receipts,
        questions: state.questions,
        permissions: state.permissions,
        notices: state.notices,
        sig,
        items_changed: true,
        reset: true,
        items: page.items,
        start_index: page.start_index,
        end_index: page.end_index,
        total_items: page.total_items,
        has_more_before: page.has_more_before,
        omitted_items: page.start_index,
    })
}

/// A frame as it goes out on the wire, before per-client tailoring.
#[derive(Debug, Clone)]
enum Broadcast {
    /// The transcript changed: everyone re-derives their own delta or reset
    /// against the version they hold.
    Transcript { sig: String, transcript: Arc<Transcript> },
    /// The session's state changed.
    State(Arc<str>),
    /// The session's draft changed: a whole `draft` frame, the same for
    /// everyone, since nothing in it depends on what a client holds.
    Draft(Arc<str>),
    /// The session is gone; every socket closes.
    Closed,
}

/// The newest transcript the watcher has read, shared with every client.
///
/// The broadcast alone cannot serve a client that the buffer lapped: by
/// definition it no longer knows what it missed. This is what it resyncs from,
/// and what a client's own `resync` request is answered from.
type Latest = Arc<Mutex<(String, Arc<Transcript>)>>;

/// The last `draft` frame the watcher sent, for a client the broadcast lapped:
/// the transcript it catches up from [`Latest`], and the draft from here.
type LatestDraft = Arc<Mutex<Option<Arc<str>>>>;

/// The shared per-session watcher, alive while at least one socket is attached.
struct Feed {
    tx: broadcast::Sender<Broadcast>,
    cancel: CancellationToken,
    clients: usize,
    latest: Latest,
    latest_draft: LatestDraft,
    /// Asks the watcher to push the session's state now rather than at the
    /// next poll; see [`FeedRegistry::poke`].
    poke: Arc<tokio::sync::Notify>,
}

/// Every live feed, keyed by `source/id`.
///
/// This lives in the application state rather than in a `static`, unlike the
/// module-level `feeds` map in the former TypeScript server's
/// `session-feed.ts`. A `static` would be keyed only by session id, so two
/// servers in one process — which is exactly what the integration tests run,
/// each pointed at its own synthetic home — would share and tear down each
/// other's watchers.
#[derive(Default)]
pub struct FeedRegistry {
    feeds: Mutex<HashMap<String, Feed>>,
}

impl FeedRegistry {
    /// An empty registry, ready to be shared by every handler.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// How many feeds are currently watching. Zero once every socket detaches.
    pub fn len(&self) -> usize {
        self.feeds.lock().expect("feed registry poisoned").len()
    }

    /// Whether no feed is watching.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Cancel every live watcher and tell every socket the feed is closing.
    /// Called by the shutdown supervisor; returns how many were stopped.
    pub fn shutdown_all(&self) -> usize {
        let mut feeds = self.feeds.lock().expect("feed registry poisoned");
        let count = feeds.len();
        for feed in feeds.values() {
            feed.cancel.cancel();
            let _ = feed.tx.send(Broadcast::Closed);
        }
        feeds.clear();
        count
    }

    /// Push one session's state to its sockets now, if anybody is watching.
    ///
    /// For a change no file shows and the watcher therefore cannot see — an
    /// automatic account rotation, decided in a session's driver — which would
    /// otherwise wait for the next poll. `key` is the session's
    /// [`droppen_sessions::SessionRef::scoped_key`]. A permit is stored when the
    /// watcher is busy, so a poke is never lost, only merged with the next.
    pub fn poke(&self, key: &str) {
        let feeds = self.feeds.lock().expect("feed registry poisoned");
        if let Some(feed) = feeds.get(key) {
            feed.poke.notify_one();
        }
    }

    fn detach(&self, key: &str) {
        let mut feeds = self.feeds.lock().expect("feed registry poisoned");
        let Some(feed) = feeds.get_mut(key) else { return };
        feed.clients = feed.clients.saturating_sub(1);
        if feed.clients == 0 {
            feed.cancel.cancel();
            feeds.remove(key);
        }
    }

    /// Forget a feed whose watcher has stopped.
    ///
    /// Without this a watcher that ends on its own — the session file went away
    /// under it, so `refresh_items` gave up — would leave its entry behind, and
    /// every later attach would join a feed that can never speak again.
    ///
    /// The sender identity is what makes it safe to call late: by the time a
    /// cancelled watcher notices, the key may already have been re-taken by a
    /// fresh feed, which must not be torn down in its place.
    fn stop(&self, key: &str, tx: &broadcast::Sender<Broadcast>) {
        let mut feeds = self.feeds.lock().expect("feed registry poisoned");
        if feeds.get(key).is_some_and(|feed| feed.tx.same_channel(tx)) {
            feeds.remove(key);
        }
    }
}

/// The drivers wake a session's open views through this
/// ([`droppen_provider::SessionFeeds`]): the same call, at the same moment.
impl droppen_provider::SessionFeeds for FeedRegistry {
    fn poke(&self, key: &str) {
        FeedRegistry::poke(self, key);
    }
}

/// A socket's handle on a feed; dropping it detaches and may stop the watcher.
pub struct FeedAttachment {
    registry: Arc<FeedRegistry>,
    key: String,
    rx: broadcast::Receiver<Broadcast>,
    /// What the watcher last read, for resyncing after a lag.
    latest: Latest,
    /// The signature this client last received a page for.
    sent_sig: String,
    /// The version this client holds, through the end of its window: what its
    /// next delta is cut against. The parse and not just its chain, because a
    /// chip can change where the chain does not ([`live_delta`]); it is the
    /// same parse the watcher and every caught-up client share.
    ///
    /// Only for live tailoring. An attach does not need it — the client's own
    /// `since`/`fp` say what it holds — which is why a restart loses nothing.
    sent: Arc<Transcript>,
    /// The watcher's last `draft` frame, for after a lag.
    latest_draft: LatestDraft,
    /// A frame owed to this client before anything the broadcast has: the
    /// draft a lag skipped, which follows the catch-up that replaced it.
    owed: Option<String>,
}

impl Drop for FeedAttachment {
    fn drop(&mut self) {
        self.registry.detach(&self.key);
    }
}

/// The opening frames plus the handle that yields every later one.
pub struct Attached {
    /// Frames to send before the socket starts following the feed: the
    /// `snapshot` — or, for a client that resumed, a `delta` — then a `state`
    /// replay, then the session's `draft` when it has one.
    pub opening: Vec<String>,
    /// The live handle.
    pub attachment: FeedAttachment,
}

/// Attach a socket to a session's feed, starting the watcher if this is the first.
///
/// `resume` is what the client says it already holds; see [`resume_point`] for
/// when that earns it a `delta` instead of a `snapshot`.
pub async fn attach_session_feed(
    registry: &Arc<FeedRegistry>,
    drive: &Arc<Drive>,
    source: Source,
    id: &str,
    resume: Option<&ResumeFrom>,
) -> Option<Attached> {
    attach_session_feed_with(registry, drive, source, id, resume, SESSION_PAGE_SIZE).await
}

/// [`attach_session_feed`] whose opening `snapshot`, when it has to send one,
/// holds the last `page_size` items rather than a full page.
///
/// For a client that knows how much it is about to draw: a screen of
/// transcript is a fraction of a page, and on a weak link the rest of the page
/// is the wait. Earlier items are still one `history` request away, and the
/// window is proved by the same `startFp` whatever its size. Clamped to a page.
pub async fn attach_session_feed_with(
    registry: &Arc<FeedRegistry>,
    drive: &Arc<Drive>,
    source: Source,
    id: &str,
    resume: Option<&ResumeFrom>,
    page_size: usize,
) -> Option<Attached> {
    let page_size = page_size.clamp(1, SESSION_PAGE_SIZE);
    let StateAndTranscript {
        state,
        file_path,
        sig,
        transcript,
    } = StateAndTranscript::read(drive, source, id).await?;

    // The registry is this process' own memory, so the key carries the server:
    // see `droppen_sessions::SessionRef::scoped_key`. Nothing here is written
    // down or sent anywhere — the frames a socket receives never contain it.
    let key = droppen_sessions::SessionRef::new(droppen_instance::identity::ServerId::local(&drive.paths), source, id).scoped_key();

    let (rx, latest, latest_draft) = {
        let mut feeds = registry.feeds.lock().expect("feed registry poisoned");
        match feeds.get_mut(&key) {
            Some(feed) => {
                feed.clients += 1;
                (feed.tx.subscribe(), feed.latest.clone(), feed.latest_draft.clone())
            }
            None => {
                // The draft is subscribed here rather than in the task, so that
                // a change made the moment this returns is one the watcher
                // sees: a receiver only hears of changes after it was made.
                // And the watcher starts out believing it sent what that
                // receiver has seen — which is what a client attaching now is
                // opened with, or older — so that nothing newer is ever held
                // back.
                let drafts = drive.providers.draft_watch(source, id);
                let sent_draft = drafts.as_ref().map(|rx| draft_frame(&rx.borrow())).unwrap_or_default();
                let (tx, rx) = broadcast::channel(BROADCAST_CAPACITY);
                let cancel = CancellationToken::new();
                let latest: Latest = Arc::new(Mutex::new((sig.clone(), transcript.clone())));
                let latest_draft: LatestDraft = Arc::default();
                let poke = Arc::new(tokio::sync::Notify::new());
                feeds.insert(
                    key.clone(),
                    Feed {
                        tx: tx.clone(),
                        cancel: cancel.clone(),
                        clients: 1,
                        latest: latest.clone(),
                        latest_draft: latest_draft.clone(),
                        poke: poke.clone(),
                    },
                );
                tokio::spawn(watch_session(
                    WatchTarget {
                        drive: drive.clone(),
                        registry: Arc::downgrade(registry),
                        key: key.clone(),
                        source,
                        id: id.to_string(),
                        file_path,
                        latest: latest.clone(),
                        latest_draft: latest_draft.clone(),
                        drafts,
                        sent_draft,
                        poke,
                    },
                    sig.clone(),
                    tx,
                    cancel,
                ));
                (rx, latest, latest_draft)
            }
        }
    };
    // At the version the watcher holds, the client holds the watcher's parse:
    // its own may be a second copy, read after the first left the cache, and
    // kept alive for as long as the session stays idle. A read that failed
    // (`sig` is empty) is no version at all: opened with it, the client would
    // wait for the watcher to send the version on disk, which a watcher that
    // has read it already never sends again. It opens with what the watcher
    // holds instead, which for a feed this attach started is that same read.
    let (sig, transcript) = {
        let latest = latest.lock().expect("feed latest poisoned");
        if sig.is_empty() || latest.0 == sig {
            latest.clone()
        } else {
            (sig, transcript)
        }
    };
    // A resumed client is sent what it is missing and nothing else; its state
    // arrives in the replay below, as it would on any `state` frame.
    let opening = resume
        .and_then(|resume| resume_frame(&sig, &transcript, resume))
        .unwrap_or_else(|| snapshot_frame(&sig, &state, &transcript, page_size));

    // The handle exists from here on, before anything else is awaited: the
    // client is counted on the feed now, and a caller that gives up on this
    // attach part-way — a subscription dropped while it was still opening —
    // must take that count back with it, which is what dropping the handle does.
    let attachment = FeedAttachment {
        registry: registry.clone(),
        key,
        rx,
        latest,
        sent_sig: sig,
        sent: transcript,
        latest_draft,
        owed: None,
    };

    // Reuse `state` from `StateAndTranscript::read` rather than calling
    // `load_session_state` a second time; any state change right after lands
    // via `watch_session`'s broadcast/poke.
    let replay = Some(state_frame_string(&state));
    // Read after subscribing, for the same reason: a draft that changes from
    // here on is on the broadcast, and one that changed before is in this.
    // Sent only when there is something in it — a client starts with none.
    let draft = drive.providers.draft_watch(source, id).and_then(|draft| {
        let draft = draft.borrow();
        (!draft.is_empty()).then(|| draft_frame(&draft))
    });

    Some(Attached {
        opening: std::iter::once(opening).chain(replay).chain(draft).collect(),
        attachment,
    })
}

impl FeedAttachment {
    /// Wait for the next frame this client should receive.
    ///
    /// Returns `None` once the feed is finished (the session went away, or the
    /// server is shutting down).
    pub async fn next_frame(&mut self) -> Option<String> {
        // Before any await, so a `select!` that drops this future between two
        // frames never loses the second.
        if let Some(frame) = self.owed.take() {
            return Some(frame);
        }
        loop {
            match self.rx.recv().await {
                Ok(Broadcast::Closed) | Err(broadcast::error::RecvError::Closed) => return None,
                // Lagged past the buffer: this client missed transcript frames,
                // and must be caught up from the watcher's latest read *now* —
                // the alternative was leaving a stale window on screen until the
                // transcript happened to change again, which for a finished
                // session is never. What it holds is still known exactly
                // (`sent`), so that is a delta wherever one is small enough.
                //
                // It may have missed a draft as well, and a draft is not caught
                // up by the next one if there is no next one — a closed turn's
                // last frame empties it. So the latest is owed, after the
                // catch-up, in the order the watcher sent the two.
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    let (sig, transcript) = self.latest.lock().expect("feed latest poisoned").clone();
                    tracing::debug!(missed, key = %self.key, "session feed client lagged; catching it up");
                    self.owed = self
                        .latest_draft
                        .lock()
                        .expect("feed latest draft poisoned")
                        .as_deref()
                        .map(str::to_owned);
                    return Some(self.catch_up(&sig, &transcript));
                }
                Ok(Broadcast::State(json)) | Ok(Broadcast::Draft(json)) => return Some(json.to_string()),
                Ok(Broadcast::Transcript { sig, transcript }) => {
                    if sig == self.sent_sig {
                        continue;
                    }
                    return Some(self.catch_up(&sig, &transcript));
                }
            }
        }
    }

    /// The frame that takes this client from the version it holds to
    /// `transcript`: a delta from the first item that differs, or a reset.
    fn catch_up(&mut self, sig: &str, transcript: &Arc<Transcript>) -> String {
        let frame = match live_delta(&self.sent, transcript) {
            Some(from) => delta_frame(sig, Some(&self.sent_sig), transcript, from),
            None => reset_frame(sig, transcript),
        };
        self.sent_sig = sig.to_string();
        self.sent = transcript.clone();
        frame
    }

    /// Answer something the client sent up the socket, if it is anything this
    /// feed understands.
    ///
    /// One message: `{"type":"resync","since":…,"fp":…}`, sent by a client that
    /// was handed a delta it could not place. It is answered exactly as an
    /// attach would be — a delta from `since - K` when the marker still holds,
    /// otherwise a `reset` — from the watcher's latest read, and what the
    /// client holds is re-based on the answer. A `resync` with no marker asks
    /// for the `reset` outright.
    pub fn client_frame(&mut self, text: &str) -> Option<String> {
        let message: Value = serde_json::from_str(text).ok()?;
        if message.get("type").and_then(Value::as_str) != Some("resync") {
            return None;
        }
        let since = message.get("since").map(|since| match since {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        });
        let resume = ResumeFrom::parse(since.as_deref(), message.get("fp").and_then(Value::as_str));
        let (sig, transcript) = self.latest.lock().expect("feed latest poisoned").clone();
        let frame = resume
            .as_ref()
            .and_then(|resume| resume_frame(&sig, &transcript, resume))
            .unwrap_or_else(|| reset_frame(&sig, &transcript));
        self.sent_sig = sig;
        self.sent = transcript;
        Some(frame)
    }
}

/// The resume delta for a client holding `resume`, or `None` when it needs a
/// fresh window — see [`resume_point`] for the rule, and [`MAX_RESUME_BYTES`]
/// for the one thing it cannot see from the chain.
fn resume_frame(sig: &str, transcript: &Transcript, resume: &ResumeFrom) -> Option<String> {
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
fn delta_frame(sig: &str, previous_sig: Option<&str>, transcript: &Transcript, from: usize) -> String {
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
fn snapshot_frame(sig: &str, state: &SessionState, transcript: &Transcript, page_size: usize) -> String {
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
fn reset_frame(sig: &str, transcript: &Transcript) -> String {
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

fn state_frame(state: &SessionState) -> Value {
    serde_json::to_value(StateFrame { r#type: "state", state }).unwrap_or(Value::Null)
}

fn state_frame_string(state: &SessionState) -> String {
    serde_json::to_string(&StateFrame { r#type: "state", state }).unwrap_or_default()
}

/// `{"type":"draft", turn, v, blocks}`. An empty `blocks` is a draft with no
/// think in flight, which is how a page is told the count is over.
fn draft_frame(draft: &Draft) -> String {
    #[derive(Serialize)]
    struct DraftFrame<'a> {
        r#type: &'static str,
        #[serde(flatten)]
        draft: &'a Draft,
    }
    serde_json::to_string(&DraftFrame { r#type: "draft", draft }).unwrap_or_default()
}

/// Everything the watcher task needs to identify and serve one session.
struct WatchTarget {
    drive: Arc<Drive>,
    /// Weak so a watcher never keeps the registry (and therefore the whole
    /// application state) alive past shutdown.
    registry: std::sync::Weak<FeedRegistry>,
    key: String,
    source: Source,
    id: String,
    file_path: PathBuf,
    latest: Latest,
    latest_draft: LatestDraft,
    /// The session's draft, or `None` for a session that cannot have one.
    drafts: Option<tokio::sync::watch::Receiver<Draft>>,
    /// The `draft` frame the watcher starts out believing it has sent.
    sent_draft: String,
    /// See [`FeedRegistry::poke`].
    poke: Arc<tokio::sync::Notify>,
}

/// The one task per session that watches the file and pushes frames.
async fn watch_session(target: WatchTarget, last_sig: String, tx: broadcast::Sender<Broadcast>, cancel: CancellationToken) {
    let WatchTarget {
        drive,
        registry,
        key,
        source,
        id,
        file_path,
        latest,
        latest_draft,
        mut drafts,
        mut sent_draft,
        poke,
    } = target;
    let mut events = watch::watch_file(&file_path, WATCH_DEBOUNCE);
    let mut poll = tokio::time::interval(STATE_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    poll.tick().await; // the first tick is immediate
    let mut last_state = Value::Null;
    let mut seen = Seen { sig: last_sig, failed: None };
    // The session's draft, for a claude session. A change arms a send at most
    // [`DRAFT_THROTTLE`] after the last one, and the send reads whatever the
    // draft is by then: the `watch` keeps only the latest value, so a burst of
    // changes is one frame without anything here having to merge them.
    let mut draft_due: Option<tokio::time::Instant> = None;
    let mut draft_sent_at: Option<tokio::time::Instant> = None;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = poll.tick() => {
                if !push_state(&drive, source, &id, &tx, &mut last_state).await {
                    break;
                }
            }
            _ = poke.notified() => {
                if !push_state(&drive, source, &id, &tx, &mut last_state).await {
                    break;
                }
                continue;
            }
            changed = draft_changed(&mut drafts), if draft_due.is_none() => {
                if !changed {
                    // The store let the channel go, which it does not while a
                    // receiver is held; stop listening rather than spin on it.
                    drafts = None;
                    continue;
                }
                let now = tokio::time::Instant::now();
                draft_due = Some(draft_sent_at.map_or(now, |at| (at + DRAFT_THROTTLE).max(now)));
                continue;
            }
            () = until(draft_due) => {
                draft_due = None;
                draft_sent_at = Some(tokio::time::Instant::now());
                let draft = drafts.as_mut().map(|rx| rx.borrow_and_update().clone()).unwrap_or_default();
                push_draft(&draft, &tx, &latest_draft, &mut sent_draft);
                continue;
            }
            event = events.recv() => {
                if event.is_none() {
                    // The watcher died; the poll backstop still refreshes.
                    events = watch::never();
                    continue;
                }
            }
        }

        match refresh_items(&drive.paths, &drive.transcripts, source, &file_path, &tx, &latest, &mut seen).await {
            None => break,
            Some(true) => {
                // What landed may be a steered message claude folded into its
                // running turn. Its resident takes it off the queue and pokes
                // this feed, so the state frame saying so follows the transcript
                // frame that shows it rather than a poll later.
                drive.providers.transcript_grew(source, &id);
            }
            Some(false) => {}
        }
    }

    // Whatever ended the loop, this feed can no longer produce a frame. Drop it
    // from the registry before the sockets are told, so an attach racing the
    // teardown starts a fresh watcher instead of joining this dead one.
    if let Some(registry) = registry.upgrade() {
        registry.stop(&key, &tx);
    }
    let _ = tx.send(Broadcast::Closed);
    tracing::debug!(%source, %id, "session feed watcher stopped");
}

/// Returns `false` once the session is gone and the feed should close.
///
/// The state is polled every [`STATE_INTERVAL`] and sent only when it changed.
/// It is compared as JSON values, which ignore the order of an object's keys,
/// so a map whose order varies from read to read cannot resend an unchanged
/// state every poll.
async fn push_state(drive: &Arc<Drive>, source: Source, id: &str, tx: &broadcast::Sender<Broadcast>, last_state: &mut Value) -> bool {
    let Some(state) = load_session_state(drive, source, id).await else {
        return false;
    };
    let frame = state_frame(&state);
    if frame == *last_state {
        return true;
    }
    let json = frame.to_string();
    *last_state = frame;
    let _ = tx.send(Broadcast::State(Arc::from(json.as_str())));
    true
}

/// Wait for the session's draft to change: `false` once its channel is gone,
/// never for a session that has none.
async fn draft_changed(drafts: &mut Option<tokio::sync::watch::Receiver<Draft>>) -> bool {
    match drafts {
        Some(rx) => rx.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}

/// Sleep until `at`, or for ever when there is nothing to wait for.
async fn until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Send `draft`, unless it is exactly what was sent last.
///
/// The version is part of what is compared, so a frame is only ever
/// suppressed when it is the very same draft — and never when a socket that
/// attached in between was handed something else.
fn push_draft(draft: &Draft, tx: &broadcast::Sender<Broadcast>, latest_draft: &LatestDraft, sent: &mut String) {
    let next = draft_frame(draft);
    if next == *sent {
        return;
    }
    *sent = next;
    let frame: Arc<str> = Arc::from(sent.as_str());
    *latest_draft.lock().expect("feed latest draft poisoned") = Some(frame.clone());
    let _ = tx.send(Broadcast::Draft(frame));
}

/// The longest the watcher waits before reading again a version of the
/// transcript it could not read ([`FailedRead`]).
const FAILED_READ_MAX_DELAY: std::time::Duration = std::time::Duration::from_secs(30);

/// How early a poll may come and still end the wait of a [`FailedRead`]:
/// half a poll.
const FAILED_READ_SLACK: std::time::Duration = std::time::Duration::from_millis(STATE_INTERVAL.as_millis() as u64 / 2);

/// What the watcher has made of the transcript.
#[derive(Debug, Default)]
struct Seen {
    /// The signature of the version it last sent.
    sig: String,
    /// A newer version it could not read, while it waits to read it again.
    failed: Option<FailedRead>,
}

/// A version of the transcript the watcher could not read, and when it reads
/// it again.
///
/// The first retry waits a poll ([`STATE_INTERVAL`]), and each one after that
/// waits twice as long, up to [`FAILED_READ_MAX_DELAY`]. A transcript that
/// stays unreadable is not worth a parse every poll: a 500 MiB one damaged at
/// its end costs over a second of CPU per try, and the watcher sends no state
/// or draft frame meanwhile. The retry is on a clock, not on a file event: a
/// disk error that cleared or a permission put back changes neither the
/// length nor the mtime. A new version is read at once.
///
/// The wait is counted from the end of the failed read, and a poll within
/// [`FAILED_READ_SLACK`] of its end counts as at it: the poll that falls
/// there is otherwise lost to the time the read took, and the retry waits a
/// poll more. A version some other reader has parsed meanwhile (a REST
/// detail, say) ends the wait at once: it is taken from the cache, no read.
#[derive(Debug)]
struct FailedRead {
    sig: String,
    delay: std::time::Duration,
    retry_at: tokio::time::Instant,
}

/// Read the transcript again if it changed: `Some(true)` when it did and
/// everyone has been told, `Some(false)` when it had not or could not be read,
/// and `None` once it is gone and the feed should close.
async fn refresh_items(
    paths: &Paths,
    transcripts: &TranscriptSources,
    source: Source,
    file_path: &Path,
    tx: &broadcast::Sender<Broadcast>,
    latest: &Latest,
    seen: &mut Seen,
) -> Option<bool> {
    let sig = file_signature(file_path).await?;
    if sig == seen.sig {
        return Some(false);
    }
    let waiting = |failed: &FailedRead| failed.sig == sig && tokio::time::Instant::now() + FAILED_READ_SLACK < failed.retry_at;
    let (transcript, current) = if seen.failed.as_ref().is_some_and(waiting) {
        let Some(transcript) = transcripts.cached(file_path, &sig) else {
            return Some(false);
        };
        (transcript, true)
    } else {
        transcripts.load_checked(paths, source, file_path, &sig).await
    };
    if !current {
        // The read failed, and what came back is the last good parse (or no
        // items), not the version at `sig`. Nothing is sent and `sig` is not
        // taken as seen, so it is read again once the wait is over, rather
        // than leave every client on the old items until the file next
        // changes.
        let delay = match seen.failed.take() {
            Some(failed) if failed.sig == sig => (failed.delay * 2).min(FAILED_READ_MAX_DELAY),
            _ => STATE_INTERVAL,
        };
        let retry_at = tokio::time::Instant::now() + delay;
        seen.failed = Some(FailedRead { sig, delay, retry_at });
        return Some(false);
    }
    // Fingerprinted here, once, rather than by whichever client gets to it
    // first while the others wait on the lock. Each client then cuts its own
    // delta against the version it holds (`FeedAttachment::catch_up`): a file
    // that shrank or was rewritten shows up there as an early first
    // difference, and a different file as no common prefix at all.
    transcript.chain();
    seen.sig = sig.clone();
    seen.failed = None;
    *latest.lock().expect("feed latest poisoned") = (sig.clone(), transcript.clone());
    let _ = tx.send(Broadcast::Transcript { sig, transcript });
    Some(true)
}

#[cfg(test)]
mod tests;
