//! The live feeds, and a socket's attachment to one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::Drive;
use droppen_sessions::loader::Transcript;
use droppen_sessions::Source;

use super::frames::{delta_frame, draft_frame, reset_frame, resume_frame, snapshot_frame, state_frame_string};
#[cfg(doc)]
use super::paging::resume_point;
use super::paging::{live_delta, ResumeFrom};
use super::state::StateAndTranscript;
use super::watch::{watch_session, WatchTarget};
use super::{BROADCAST_CAPACITY, SESSION_PAGE_SIZE};

/// A frame as it goes out on the wire, before per-client tailoring.
#[derive(Debug, Clone)]
pub(super) enum Broadcast {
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
pub(super) type Latest = Arc<Mutex<(String, Arc<Transcript>)>>;

/// The last `draft` frame the watcher sent, for a client the broadcast lapped:
/// the transcript it catches up from [`Latest`], and the draft from here.
pub(super) type LatestDraft = Arc<Mutex<Option<Arc<str>>>>;

/// The shared per-session watcher, alive while at least one socket is attached.
pub(super) struct Feed {
    pub(super) tx: broadcast::Sender<Broadcast>,
    pub(super) cancel: CancellationToken,
    pub(super) clients: usize,
    pub(super) latest: Latest,
    pub(super) latest_draft: LatestDraft,
    /// Asks the watcher to push the session's state now rather than at the
    /// next poll; see [`FeedRegistry::poke`].
    pub(super) poke: Arc<tokio::sync::Notify>,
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
    pub(super) feeds: Mutex<HashMap<String, Feed>>,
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
    pub(super) fn stop(&self, key: &str, tx: &broadcast::Sender<Broadcast>) {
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
    pub(super) registry: Arc<FeedRegistry>,
    pub(super) key: String,
    pub(super) rx: broadcast::Receiver<Broadcast>,
    /// What the watcher last read, for resyncing after a lag.
    pub(super) latest: Latest,
    /// The signature this client last received a page for.
    pub(super) sent_sig: String,
    /// The version this client holds, through the end of its window: what its
    /// next delta is cut against. The parse and not just its chain, because a
    /// chip can change where the chain does not ([`live_delta`]); it is the
    /// same parse the watcher and every caught-up client share.
    ///
    /// Only for live tailoring. An attach does not need it — the client's own
    /// `since`/`fp` say what it holds — which is why a restart loses nothing.
    pub(super) sent: Arc<Transcript>,
    /// The watcher's last `draft` frame, for after a lag.
    pub(super) latest_draft: LatestDraft,
    /// A frame owed to this client before anything the broadcast has: the
    /// draft a lag skipped, which follows the catch-up that replaced it.
    pub(super) owed: Option<String>,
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
