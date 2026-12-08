//! Which sessions are waiting on you.
//!
//! A phone that shows twenty sessions is useless unless it can say which of them
//! wants something. That is one comparison of two clocks:
//!
//! * **`attentionAt`** — when the assistant last actually spoke on the main
//!   chain, derived from the transcript itself ([`unread`], over the per-line
//!   rule in [`derive`](mod@derive)). The transcript *is* the record, and a derived clock
//!   cannot fall out of step with the file the way a mirrored one would after a
//!   crash, a restore, or a session driven from the terminal instead of from
//!   here. What is kept is only a cache of that derivation.
//! * **`readAt`** — when the user last looked, recorded by the client through
//!   `POST /api/sessions/{source}/{id}/seen` and kept in a small sidecar
//!   ([`seen`]). This half cannot be derived from anything: only the browser
//!   knows whether the tab was in front.
//!
//! `unread` is `attentionAt > readAt`, suppressed while the session is
//! `running`. The suppression is what keeps the badge honest — a session mid-turn
//! is not waiting for you even if its last sentence is unread, and it would
//! otherwise light up the moment it started working and stay lit.
//!
//! `unreadCount` is how many messages arrived after `readAt` (capped at 99),
//! and is deliberately *not* suppressed: it is a quantity, not a call to act,
//! and a session that is working can be holding answers you have not read.
//!
//! # Where the work happens
//!
//! [`apply`] is called from [`crate::TranscriptSources::list_and_filter`], which is the
//! single place the session list is assembled — so `GET /api/sessions` and the
//! websocket's `sessions:snapshot`/`sessions:delta` rows agree by construction
//! rather than by two implementations happening to match.
//!
//! That path runs every five seconds for every attached client, so the
//! derivation — an [`unread::Ledger`] of the newest message timestamps — is
//! memoised against the row's own `(updatedAt, sizeBytes)` pair, in memory and
//! in `index.db`: a transcript is append-only, so a session that has not been
//! written to since the last pass costs nothing but a map lookup, one that has
//! costs the bytes it grew by, and a restart costs an indexed read rather than
//! a scan. No `stat` is needed — both halves of the key are already in the row.

pub mod derive;
pub mod routes;
pub mod seen;
pub mod unread;

use std::borrow::Borrow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_http::openapi_ext::Nullable;
use droppen_instance::paths::Paths;
use crate::index::Index;
use crate::util::{ItemKind, Role, TranscriptItem};
use crate::{SessionStatus, SessionSummary, TranscriptSources};
use unread::Ledger;

/// Whether a session is waiting on the user.
///
/// The rule the badge, the sort and the push trigger all read, spelled once.
///
/// Timestamps are compared as strings. Every clock involved is ISO-8601 UTC with
/// milliseconds — the CLIs write theirs that way and [`droppen_base::time::iso8601`]
/// writes ours that way — and for one fixed format that is a plain lexicographic
/// compare, which is what the session list already sorts by.
pub fn is_unread(attention_at: Option<&str>, read_at: Option<&str>, status: SessionStatus) -> bool {
    // Mid-turn is not "waiting on you", whatever the clocks say.
    if status == SessionStatus::Running {
        return false;
    }
    let Some(attention_at) = attention_at else {
        // The assistant has never spoken: there is nothing to have missed.
        return false;
    };
    match read_at {
        Some(read_at) => attention_at > read_at,
        // Never opened, and the assistant has said something.
        None => true,
    }
}

/// Where the messages a visit has not read yet begin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct FirstUnread {
    /// Absolute index of the first agent message newer than `after`, in the
    /// feed's own item numbering — the one the history route pages by and a
    /// transcript row's `data-ti` carries — or `null` when there is none.
    pub index: Nullable<usize>,
    /// How many agent messages are newer than `after`, which is what the
    /// client's button says. Not capped at 99 like `unreadCount`: this walks the
    /// whole of the parse it is read off — the transcript as it is now or, when
    /// the client sent its resume marker, a parse the file was last written at
    /// most a few seconds after, which may not hold the messages of those
    /// seconds yet. Zero exactly when `index` is `null`.
    pub count: usize,
}

/// [`FirstUnread`] over one transcript's items.
///
/// The messages are the ones `unreadCount` counts: an agent text item is
/// exactly one of [`crate::Transcripts::spoken_texts`]' texts — a non-empty text block of a
/// main-chain claude `assistant` entry, a non-wrapper text part of a codex
/// assistant `message` — stamped with its entry's timestamp. They are read off
/// the feed's parse rather than the [`unread::Ledger`] for two reasons: the
/// answer has to be an index a client can page to, which only that parse
/// numbers; and the ledger stops at [`unread::CAP`], while a reader coming back
/// to `99+` wants the first message they missed, not the 99th newest. The parse
/// is the one search already caches, so walking all of it is cheap.
///
/// `after` is the read marker the visit began with, compared as a string like
/// every clock in this module; `None` counts from the start, as the count does
/// for a session never looked at. A message with no timestamp of its own stands
/// at `fallback_at`, the transcript's mtime — the stand-in the ledger gives it
/// too ([`unread::refresh`]), so the two count it alike.
pub fn first_unread(items: &[impl Borrow<TranscriptItem>], after: Option<&str>, fallback_at: &str) -> FirstUnread {
    let mut first = None;
    let mut count = 0;
    for (index, item) in items.iter().enumerate() {
        let item = item.borrow();
        if item.role != Role::Assistant || item.kind != ItemKind::Text {
            continue;
        }
        let at = item.timestamp.0.as_deref().unwrap_or(fallback_at);
        if after.is_none_or(|after| at > after) {
            first.get_or_insert(index);
            count += 1;
        }
    }
    FirstUnread {
        index: Nullable(first),
        count,
    }
}

/// One ledger, and the row state it was brought up to date against.
///
/// `updated_at` and `size_bytes` are a change *detector*, not an identity: a
/// transcript only ever grows, so a pair that still matches means nothing has
/// been appended and the previous answer still stands. Both are already on the
/// row, which is why nothing here has to `stat`.
struct Cached {
    updated_at: String,
    size_bytes: u64,
    /// An empty ledger is remembered too — a session whose assistant has not
    /// spoken is exactly the case that would otherwise re-read the same file
    /// every five seconds forever.
    ledger: Ledger,
}

/// Ledgers already brought up to date, keyed by transcript path.
static CACHE: LazyLock<Mutex<HashMap<String, Cached>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// How many ledgers are memoised at once.
///
/// One entry is added per distinct transcript ever listed, and the seed from
/// `recent_cwds` means a long-lived server touches far more than any one list
/// shows. Well past a working set, and bounded so the map cannot grow for the
/// life of the install. The same rows are kept durably in `index.db`, so an
/// eviction costs one indexed read rather than a scan.
const MAX_CACHE_ENTRIES: usize = 1000;

/// Drop the coldest entries until at most [`MAX_CACHE_ENTRIES`] remain.
///
/// Cold by the row's own `updated_at`: a transcript that has not been written to
/// in the longest is the one least likely to be asked about again, the same
/// eviction shape [`seen`]'s `evict` uses. Ties broken by key so it is deterministic.
fn evict(cache: &mut HashMap<String, Cached>) {
    if cache.len() <= MAX_CACHE_ENTRIES {
        return;
    }
    let mut by_age: Vec<(&String, &String)> = cache.iter().map(|(key, entry)| (key, &entry.updated_at)).collect();
    by_age.sort_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)));
    let doomed: Vec<String> = by_age
        .iter()
        .take(cache.len() - MAX_CACHE_ENTRIES)
        .map(|(key, _)| (*key).clone())
        .collect();
    for key in doomed {
        cache.remove(&key);
    }
}

/// The unread ledger for one row: from the memo, from `index.db`, or from the
/// file — in that order, and reading only what the first two cannot answer.
///
/// A ledger whose watermark still matches the row is the answer as it stands,
/// provided it can count against this read marker (see [`Ledger::floor`]).
/// One that is merely *behind* the row is resumed from where it stopped. The
/// result goes back into both tiers whenever it changed.
async fn ledger_for(index: Option<&Index>, transcripts: &TranscriptSources, summary: &SessionSummary, read_at: Option<&str>) -> Option<Ledger> {
    let current = |updated_at: &str, size_bytes: u64, ledger: &Ledger| {
        updated_at == summary.updated_at && size_bytes == summary.size_bytes && ledger.count(read_at).is_some()
    };
    let memo = || {
        CACHE
            .lock()
            .expect("attention cache poisoned")
            .get(&summary.file_path)
            .map(|cached| (cached.updated_at.clone(), cached.size_bytes, cached.ledger.clone()))
    };
    if let Some((updated_at, size_bytes, ledger)) = memo() {
        if current(&updated_at, size_bytes, &ledger) {
            return Some(ledger);
        }
    }
    // One derivation per transcript at a time. The global feed's re-list and an
    // HTTP `GET /api/sessions` routinely land together — on the first list
    // after an upgrade that is two cold scans of every transcript — so the
    // second caller waits for the first and then finds its answer in the memo.
    let _turn = single_flight(&summary.file_path).await;
    let memo = memo();
    if let Some((updated_at, size_bytes, ledger)) = &memo {
        if current(updated_at, *size_bytes, ledger) {
            return Some(ledger.clone());
        }
    }
    // The durable tier, for a restart or an eviction. Only consulted when the
    // memo has nothing to say: a memo entry is never older than the index row
    // it was written alongside.
    let known = match memo {
        Some((_, _, ledger)) => Some(ledger),
        None => match index.and_then(|index| index.unread_ledger::<Ledger>(&summary.file_path)) {
            Some((updated_at, size_bytes, ledger)) if current(&updated_at, size_bytes, &ledger) => {
                remember(None, summary, &ledger);
                return Some(ledger);
            }
            Some((_, _, ledger)) => Some(ledger),
            None => None,
        },
    };
    let reader = transcripts.get(summary.source)?;
    let ledger = unread::refresh(
        reader,
        Path::new(&summary.file_path),
        known,
        summary.size_bytes,
        read_at,
        &summary.updated_at,
    )
    .await?;
    remember(index, summary, &ledger);
    Some(ledger)
}

/// Per-transcript turns at deriving a ledger; see [`ledger_for`].
static IN_FLIGHT: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Wait for this transcript's turn; the turn ends when the guard drops.
async fn single_flight(path: &str) -> FlightGuard {
    let lock = IN_FLIGHT
        .lock()
        .expect("attention in-flight map poisoned")
        .entry(path.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    FlightGuard {
        path: path.to_string(),
        guard: Some(lock.lock_owned().await),
    }
}

/// A transcript's turn, which also tidies its entry away when nobody else is
/// waiting — so the map holds only what is in flight, not every path ever seen.
struct FlightGuard {
    path: String,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        drop(self.guard.take());
        let mut map = IN_FLIGHT.lock().expect("attention in-flight map poisoned");
        // The map's own reference is the only one left: no holder, no waiter.
        if map.get(&self.path).is_some_and(|lock| Arc::strong_count(lock) == 1) {
            map.remove(&self.path);
        }
    }
}

/// Keep a ledger in the memo, and in the index when one is given.
fn remember(index: Option<&Index>, summary: &SessionSummary, ledger: &Ledger) {
    if let Some(index) = index {
        index.remember_unread_ledger(&summary.file_path, &summary.updated_at, summary.size_bytes, ledger);
    }
    let mut cache = CACHE.lock().expect("attention cache poisoned");
    cache.insert(
        summary.file_path.clone(),
        Cached {
            updated_at: summary.updated_at.clone(),
            size_bytes: summary.size_bytes,
            ledger: ledger.clone(),
        },
    );
    evict(&mut cache);
}

/// Fill in `attentionAt`, `unread` and `unreadCount` on a page of session rows.
///
/// The seen store is read once for the whole page rather than per row: it is
/// one small scope and every row asks it the same question.
///
/// `attentionAt` is the newest message in the same ledger the count comes
/// from, so the three can never disagree: `unread` implies a non-zero count,
/// and a count of zero means `unread` is false. The count is *not* suppressed
/// while a turn runs — a working session can be holding three answers you
/// have not read — but `unread` still is, exactly as before.
pub async fn apply(paths: &Paths, transcripts: &TranscriptSources, sessions: &mut [SessionSummary]) {
    if sessions.is_empty() {
        return;
    }
    let seen = seen::read(paths).await;
    let index = crate::index::current();
    for summary in sessions.iter_mut() {
        let read_at = seen.get(&seen::key_of(summary.source, &summary.id)).map(String::as_str);
        let ledger = ledger_for(index.as_ref(), transcripts, summary, read_at).await;
        fill(summary, ledger.as_ref(), read_at);
    }
}

/// When the assistant last spoke in one session, read from the same ledger
/// [`apply`] fills the list row from — for a caller outside the list that must
/// agree with the row's badge (the push gate in `push`).
pub async fn clock_of(summary: &SessionSummary, read_at: Option<&str>, transcripts: &TranscriptSources) -> Option<String> {
    let index = crate::index::current();
    let ledger = ledger_for(index.as_ref(), transcripts, summary, read_at).await?;
    ledger.newest().map(str::to_owned)
}

/// Write one row's three attention fields from its ledger and read marker.
fn fill(summary: &mut SessionSummary, ledger: Option<&Ledger>, read_at: Option<&str>) {
    let at = ledger.and_then(Ledger::newest).map(str::to_owned);
    summary.unread_count = ledger.and_then(|ledger| ledger.count(read_at)).unwrap_or(0);
    summary.unread = summary.unread_count > 0 && is_unread(at.as_deref(), read_at, summary.status);
    summary.attention_at = Nullable(at);
}

#[cfg(test)]
mod tests;
